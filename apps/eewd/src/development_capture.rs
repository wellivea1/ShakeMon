//! Bounded development capture with an independent HTTPS refresh worker.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result};
use eew_capture::{CaptureStorage, CaptureStorageMonitor, FilesystemCaptureStorage};
use eew_core::{
    Clock, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, DevelopmentCaptureResult, DevelopmentCaptureRun,
    FilesystemStationXmlStore, LiveStationXmlAttemptTransport, LiveStationXmlRefreshController,
    LiveStationXmlRegistry, LiveStationXmlRetrievalAttemptEvidence, SeedLinkCaptureEvent,
    StationXmlStoreVerificationSummary, ValidatedConfig, ValidatedDevelopmentStationXml,
    ValidatedLiveStationXmlActivation, WaveformObservation,
};
use eew_domain::TransportSessionId;
use eew_ingest::BoundedHttpsClient;
use serde::Serialize;
use serde_json::json;
use tokio::{sync::watch, task::JoinHandle};

use crate::live_stationxml::{
    LiveStationXmlDaemonOwner, LiveStationXmlDaemonSummary,
    MAX_DEVELOPMENT_NORMALIZATION_RECORD_BYTES,
};

#[derive(Debug, Serialize)]
pub struct DevelopmentDaemonResult {
    pub schema_version: &'static str,
    pub capture: DevelopmentCaptureResult,
    pub metadata: Option<DevelopmentMetadataResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub station_processing: Option<crate::development_station::Summary>,
}

#[derive(Debug, Serialize)]
pub struct DevelopmentMetadataResult {
    pub schema_version: &'static str,
    pub status: &'static str,
    pub receipt_clock_quality: &'static str,
    pub waveform_data_age_qualified: bool,
    pub failure_category: Option<&'static str>,
    pub refresh: Option<DevelopmentRefreshSummary>,
    pub normalization: Option<LiveStationXmlDaemonSummary>,
    pub final_state: Option<eew_core::LiveStationXmlStateSummary>,
    pub admission_rejections: u64,
    pub dispatch_errors: u64,
    pub warning_capability: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct DevelopmentRefreshSummary {
    pub attempts: usize,
    pub failed_attempts: usize,
    pub last_attempt: Option<LiveStationXmlRetrievalAttemptEvidence>,
    pub store_verification: Option<StationXmlStoreVerificationSummary>,
    pub failure_category: Option<&'static str>,
}

struct MetadataRun {
    owner: LiveStationXmlDaemonOwner,
    worker: JoinHandle<DevelopmentRefreshSummary>,
    stop: watch::Sender<bool>,
}

/// Actual provider path; fixture transports are only supplied by module tests.
pub async fn run(
    config: &ValidatedConfig,
    clock: Arc<eew_core::SystemClock>,
    shutdown: watch::Receiver<bool>,
) -> Result<DevelopmentDaemonResult> {
    run_with_transport(
        config,
        clock,
        shutdown,
        BoundedHttpsClient::new().map_err(|_| "https_client_initialization"),
        None,
        None,
    )
    .await
}

/// Explicit optional scientific consumer; capture/provider authorization is
/// still entirely controlled by the validated finite development profile.
pub async fn run_with_station_processing(
    config: &ValidatedConfig,
    clock: Arc<eew_core::SystemClock>,
    shutdown: watch::Receiver<bool>,
    producer: Option<eew_protocol::ProducerIdentity>,
) -> Result<DevelopmentDaemonResult> {
    run_with_transport(
        config,
        clock,
        shutdown,
        BoundedHttpsClient::new().map_err(|_| "https_client_initialization"),
        producer,
        None,
    )
    .await
}

/// Run finite capture with the station owner connected to the background service.
pub async fn run_with_live_station(
    config: &ValidatedConfig,
    clock: Arc<eew_core::SystemClock>,
    shutdown: watch::Receiver<bool>,
    station: Arc<Mutex<crate::development_station::Owner>>,
) -> Result<DevelopmentDaemonResult> {
    run_with_transport(
        config,
        clock,
        shutdown,
        BoundedHttpsClient::new().map_err(|_| "https_client_initialization"),
        None,
        Some(station),
    )
    .await
}

async fn run_with_transport<
    C: Clock + 'static,
    T: LiveStationXmlAttemptTransport + Send + 'static,
>(
    config: &ValidatedConfig,
    clock: Arc<C>,
    shutdown: watch::Receiver<bool>,
    transport: Result<T, &'static str>,
    station_producer: Option<eew_protocol::ProducerIdentity>,
    prepared_station: Option<Arc<Mutex<crate::development_station::Owner>>>,
) -> Result<DevelopmentDaemonResult> {
    anyhow::ensure!(
        station_producer.is_none() || prepared_station.is_none(),
        "two station owners supplied"
    );
    anyhow::ensure!(
        (station_producer.is_none() && prepared_station.is_none())
            || config.live_stationxml().is_enabled(),
        "development station processing requires enabled development StationXML"
    );
    let station = prepared_station.or(station_producer
        .map(|producer| {
            let dynamic_clock: Arc<dyn Clock> = clock.clone();
            crate::development_station::Owner::new(producer, dynamic_clock)
                .map(|owner| Arc::new(Mutex::new(owner)))
        })
        .transpose()?);
    let mut raw = DevelopmentCaptureRun::prepare(config, clock.as_ref())?;
    let mut metadata = None;
    let mut metadata_failure = None;
    let selected = match config.live_stationxml() {
        ValidatedLiveStationXmlActivation::Disabled => None,
        ValidatedLiveStationXmlActivation::Development(profile) => Some(profile.as_ref()),
    };
    if let Some(profile) = selected {
        match transport {
            Ok(transport) => match start_metadata(
                config,
                profile,
                &raw,
                Arc::clone(&clock),
                shutdown.clone(),
                transport,
                station.clone(),
            ) {
                Ok(started) => metadata = Some(started),
                Err(_) => metadata_failure = Some("metadata_initialization"),
            },
            Err(category) => metadata_failure = Some(category),
        }
    }
    let mut admission_rejections = 0;
    let mut dispatch_errors = 0;
    let loss = station
        .as_ref()
        .map(|station| {
            station
                .lock()
                .map(|station| (station.loss_signal(), station.link_signal()))
                .map_err(|_| anyhow::anyhow!("station state poisoned"))
        })
        .transpose()?;
    let capture = raw
        .run(clock.as_ref(), shutdown, |event| {
            if let Some((_, link)) = &loss {
                let value = match event {
                    SeedLinkCaptureEvent::ConnectionAttempted { .. }
                    | SeedLinkCaptureEvent::ReconnectScheduled { .. } => Some(0),
                    SeedLinkCaptureEvent::Connected { .. } => Some(1),
                    SeedLinkCaptureEvent::TransportFailure { .. }
                    | SeedLinkCaptureEvent::StorageProbeFailure { .. } => Some(2),
                    _ => None,
                };
                if let Some(value) = value {
                    link.store(value, std::sync::atomic::Ordering::Release);
                }
            }
            if matches!(
                event,
                SeedLinkCaptureEvent::TransportFailure { .. }
                    | SeedLinkCaptureEvent::ExposureExcluded { .. }
                    | SeedLinkCaptureEvent::StorageProbeFailure { .. }
            ) && let Some((loss, _)) = &loss
            {
                loss.fetch_add(1, std::sync::atomic::Ordering::Release);
            }
            if let (
                Some(metadata),
                SeedLinkCaptureEvent::Captured {
                    capture, waveform, ..
                },
            ) = (&mut metadata, event)
            {
                if matches!(waveform, WaveformObservation::Unavailable { .. }) {
                    admission_rejections += 1;
                    if let Some((loss, _)) = &loss {
                        loss.fetch_add(1, std::sync::atomic::Ordering::Release);
                    }
                } else {
                    let dispatch = metadata
                        .owner
                        .observe_durable_capture(capture, clock.as_ref());
                    if !matches!(
                        dispatch,
                        Ok(crate::live_stationxml::LiveStationXmlRecordDispatch::Queued { .. })
                    ) {
                        if let Some((loss, _)) = &loss {
                            loss.fetch_add(1, std::sync::atomic::Ordering::Release);
                        }
                        if dispatch.is_err() {
                            dispatch_errors += 1;
                        }
                    }
                }
            }
        })
        .await;
    let mut refresh = None;
    let mut normalization = None;
    let mut final_state = None;
    if let Some(metadata) = metadata {
        let _stop = metadata.stop.send(true);
        let mut worker = metadata.worker;
        let wait = selected.map_or(DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, |p| {
            p.request_timeout() + DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT
        });
        match tokio::time::timeout(wait, &mut worker).await {
            Ok(Ok(result)) => {
                if result.failure_category.is_some() {
                    metadata_failure = result.failure_category;
                }
                refresh = Some(result);
            }
            _ => {
                worker.abort();
                metadata_failure = Some("metadata_worker_outcome_unknown");
            }
        }
        match metadata.owner.metadata_state(clock.as_ref()) {
            Ok(state) => final_state = Some(state),
            Err(_) => metadata_failure = Some("metadata_final_state"),
        }
        match tokio::time::timeout(DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, metadata.owner.shutdown())
            .await
        {
            Ok(Ok(summary)) => normalization = Some(summary),
            _ => metadata_failure = Some("normalization_shutdown_outcome_unknown"),
        }
    }
    let metadata = selected.map(|_| DevelopmentMetadataResult {
        schema_version: "eew.development-stationxml.result/1",
        status: if metadata_failure.is_some() {
            "failed"
        } else {
            match final_state.as_ref().map(|state| state.freshness) {
                Some(eew_core::LiveStationXmlFreshness::Fresh) => "fresh",
                Some(eew_core::LiveStationXmlFreshness::RefreshDue) => "refresh_due",
                Some(eew_core::LiveStationXmlFreshness::Stale) => "stale",
                _ => "unavailable",
            }
        },
        receipt_clock_quality: "unqualified_host_utc",
        waveform_data_age_qualified: false,
        failure_category: metadata_failure,
        refresh,
        normalization,
        final_state,
        admission_rejections,
        dispatch_errors,
        warning_capability: false,
    });
    if let Some(metadata) = &metadata {
        raw.persist_diagnostic("metadata-result.json", metadata)?;
    }
    let station_processing = if let Some(station) = station {
        anyhow::ensure!(
            metadata_failure != Some("normalization_shutdown_outcome_unknown"),
            "station processing worker outcome unknown; native output withheld"
        );
        let mut station = station
            .lock()
            .map_err(|_| anyhow::anyhow!("station state poisoned"))?;
        let bytes = serde_json::to_vec(station.products())?;
        let output = FilesystemCaptureStorage::new(
            config
                .development_capture()
                .context("development profile")?
                .run_directory()
                .join("station-processing"),
        )?;
        let stop_free = config
            .capture_run_policy()
            .context("development capture policy")?
            .stop_free_bytes();
        let available = output.snapshot()?.available_bytes();
        let persisted = (available > stop_free.saturating_add((2 * bytes.len() + 65536) as u64))
            .then(|| {
                output
                    .write_immutable("products.json", &bytes)
                    .and_then(|()| output.read("products.json"))
            });
        if !matches!(persisted, Some(Ok(ref read)) if read == &bytes) {
            station.output_failed();
        }
        station.publish_live_view(true);
        let summary = station.summary();
        raw.persist_diagnostic("station-processing-result.json", &summary)?;
        Some(summary)
    } else {
        None
    };
    Ok(DevelopmentDaemonResult {
        schema_version: "eew.development-daemon.result/1",
        capture: capture?,
        metadata,
        station_processing,
    })
}

#[allow(clippy::too_many_arguments)]
fn start_metadata<C: Clock + 'static, T: LiveStationXmlAttemptTransport + Send + 'static>(
    config: &ValidatedConfig,
    profile: &ValidatedDevelopmentStationXml,
    raw: &DevelopmentCaptureRun,
    clock: Arc<C>,
    shutdown: watch::Receiver<bool>,
    transport: T,
    station: Option<Arc<Mutex<crate::development_station::Owner>>>,
) -> Result<MetadataRun> {
    let policy = *config
        .capture_run_policy()
        .context("development run policy")?;
    let preflight = eew_core::preflight_capture_run(policy, raw.storage().as_ref())?;
    // Reserve every bounded metadata object and normalization receipt, including
    // temporary writes, before either provider can be contacted by this owner.
    let metadata_budget = profile.maximum_attempts() as u64
        * (profile.registry().maximum_snapshot_bytes() as u64 + 2 * 65536);
    let diagnostic_budget =
        (policy.max_records() + 1) * MAX_DEVELOPMENT_NORMALIZATION_RECORD_BYTES as u64;
    anyhow::ensure!(
        preflight.storage.available_bytes
            >= policy.required_start_available_bytes()
                + metadata_budget
                + diagnostic_budget
                + 131072
                + if station.is_some() {
                    2 * station
                        .as_ref()
                        .ok_or_else(|| anyhow::anyhow!("station owner missing"))?
                        .lock()
                        .map_err(|_| anyhow::anyhow!("station lock"))?
                        .maximum_product_bytes() as u64
                        + 5 * 65536
                } else {
                    0
                },
        "insufficient capacity for development metadata and normalization receipts"
    );
    let root = config
        .development_capture()
        .context("development profile")?
        .run_directory();
    raw.persist_diagnostic("metadata-start.json", &json!({
        "schema_version": "eew.development-stationxml.start/1", "execution_mode": "development_provider",
        "source_url": profile.profile().source_url(), "provider_id": profile.profile().provider(),
        "required_sources": profile.registry().required_sources(), "rights_reference": profile.rights_reference(),
        "maximum_attempts": profile.maximum_attempts(), "maximum_document_bytes": profile.registry().maximum_snapshot_bytes(),
        "refresh_interval_nanos": profile.registry().refresh_interval().nanos(), "stale_after_nanos": profile.registry().stale_after().nanos(),
            "request_timeout_millis": profile.request_timeout().as_millis(), "retrieval_limits": profile.profile().limits(),
            "response_media_policy": "application/xml; repeated identical UTF-8 charset declarations accepted; other parameters/encodings rejected",
        "metadata_finalized_budget_bytes": metadata_budget, "normalization_budget_bytes": diagnostic_budget,
        "station_processing_enabled": station.is_some(),
        "receipt_clock_quality": "unqualified_host_utc", "waveform_data_age_qualified": false,
        "retention": "inherits containing development run; operator managed; no automatic deletion",
        "restart": "fresh retrieval required; retained snapshots never restore freshness", "warning_capability": false,
    }))?;
    let store = FilesystemStationXmlStore::new(root.join("stationxml"), profile.store_limits())?;
    if let Some(station) = &station {
        let bytes = station
            .lock()
            .map_err(|_| anyhow::anyhow!("station lock"))?
            .source_configuration()
            .map(<[u8]>::to_vec);
        if let Some(bytes) = bytes {
            let output = FilesystemCaptureStorage::new(root.join("station-processing"))?;
            output.write_immutable("source-config.json", &bytes)?;
            anyhow::ensure!(
                output.read("source-config.json")? == bytes,
                "source original configuration read-back mismatch"
            );
        }
        let bytes = station
            .lock()
            .map_err(|_| anyhow::anyhow!("station lock"))?
            .nowcast_configuration()
            .map(<[u8]>::to_vec);
        if let Some(bytes) = bytes {
            let output = FilesystemCaptureStorage::new(root.join("station-processing"))?;
            output.write_immutable("direct-nowcast-config.json", &bytes)?;
            anyhow::ensure!(
                output.read("direct-nowcast-config.json")? == bytes,
                "direct nowcast original configuration read-back mismatch"
            );
        }
    }
    let controller = LiveStationXmlRefreshController::new(
        profile.registry().clone(),
        profile.profile().clone(),
        TransportSessionId::new("development-metadata-registry")?,
        store,
    )?;
    let (views, receiver) = watch::channel(controller.pinning_view());
    let diagnostics = Arc::new(FilesystemCaptureStorage::new(root.join("normalization"))?);
    let owner = LiveStationXmlDaemonOwner::start_development_with_station_processing(
        config,
        receiver,
        raw.storage(),
        diagnostics,
        station,
    )?;
    let (stop, stopped) = watch::channel(false);
    let profile = profile.clone();
    let storage = raw.storage();
    let worker = tokio::spawn(refresh_worker(
        profile,
        controller,
        transport,
        clock,
        views,
        shutdown,
        stopped,
        storage,
        policy.stop_free_bytes(),
    ));
    Ok(MetadataRun {
        owner,
        worker,
        stop,
    })
}

#[allow(clippy::too_many_arguments)]
async fn refresh_worker<C: Clock + 'static, T: LiveStationXmlAttemptTransport + Send + 'static>(
    profile: ValidatedDevelopmentStationXml,
    mut controller: LiveStationXmlRefreshController,
    mut transport: T,
    clock: Arc<C>,
    views: watch::Sender<LiveStationXmlRegistry>,
    mut shutdown: watch::Receiver<bool>,
    mut stopped: watch::Receiver<bool>,
    storage: Arc<FilesystemCaptureStorage>,
    stop_free_bytes: u64,
) -> DevelopmentRefreshSummary {
    let mut summary = DevelopmentRefreshSummary::default();
    for index in 0..profile.maximum_attempts() {
        if *shutdown.borrow() || *stopped.borrow() {
            break;
        }
        if index != 0 {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = stopped.changed() => break,
                () = tokio::time::sleep(Duration::from_nanos(profile.registry().refresh_interval().nanos())) => {},
            }
        }
        if *shutdown.borrow() || *stopped.borrow() {
            break;
        }
        let clock = Arc::clone(&clock);
        let storage = Arc::clone(&storage);
        let reserve = stop_free_bytes + profile.registry().maximum_snapshot_bytes() as u64 + 131072;
        let attempt = tokio::task::spawn_blocking(move || {
            let available = storage
                .snapshot()
                .map_err(|_| "metadata_capacity_probe")?
                .available_bytes();
            if available <= reserve {
                return Err("metadata_capacity_threshold");
            }
            let session = TransportSessionId::new(format!("development-metadata-{}", index + 1))
                .map_err(|_| "metadata_session")?;
            let result = controller.refresh(&mut transport, clock.as_ref(), session);
            Ok((controller, transport, result))
        })
        .await;
        match attempt {
            Ok(Ok((updated, returned_transport, result))) => {
                controller = updated;
                transport = returned_transport;
                summary.attempts += 1;
                match result {
                    Ok(result) => {
                        if matches!(
                            result.transition.transition,
                            eew_core::LiveStationXmlTransitionOutcome::RefreshFailed { .. }
                                | eew_core::LiveStationXmlTransitionOutcome::CandidateRejected { .. }
                        ) {
                            summary.failed_attempts += 1;
                        }
                        summary.last_attempt = Some(result.attempt);
                    }
                    Err(_) => {
                        summary.failed_attempts += 1;
                        summary.failure_category = Some("metadata_refresh_evidence");
                    }
                }
                views.send_replace(controller.pinning_view());
            }
            Ok(Err(category)) => {
                summary.failure_category = Some(category);
                return summary;
            }
            Err(_) => {
                summary.failure_category = Some("metadata_worker_join");
                return summary;
            }
        }
    }
    match tokio::task::spawn_blocking(move || controller.store().verify_all()).await {
        Ok(Ok(verified)) => summary.store_verification = Some(verified),
        _ => summary.failure_category = Some("metadata_store_readback"),
    }
    summary
}

#[cfg(test)]
mod tests;
