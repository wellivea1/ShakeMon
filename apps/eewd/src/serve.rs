//! `eewd serve`: the headless backend a console connects to.
//!
//! One authority, one endpoint. ADR-0043 chose a length-prefixed frame over a
//! platform-local pipe — a named pipe on Windows, a Unix-domain socket
//! elsewhere — so nothing is reachable from the network and access is governed
//! by platform endpoint permissions. Explicit development signing additionally
//! authenticates server messages to clients with out-of-band public-key pins.
//!
//! The daemon outlives its clients. A console that closes, crashes, or is
//! killed ends one session; the service keeps its state, and the next console
//! to connect is caught up from it.

#[cfg(windows)]
use std::ffi::OsStr;
use std::{
    io,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use eew_backend::{BackendService, execution::ExecutionHandle, session::serve_owned};
use eew_protocol::{
    BuildIdentity, Limits, OpaqueId, ProducerIdentity, ProtocolTimestamp, Sha256Hex,
    signed::{direct_nowcast_config, source_fitting_config},
};
use eewd::current_binary_hash;
use sha2::{Digest, Sha256};
#[cfg(windows)]
use weida_winpipe::{OwnerOnlyDacl, create_instance};

mod decision;
mod recorded_policy_relay;
mod regional_policy;
pub use decision::DecisionOptions;
pub(crate) use recorded_policy_relay::run as run_recorded_policy;
pub(crate) use regional_policy::{policy_predecessor, run as run_regional_policy};

/// Bounds this backend will not exceed, stated to every client that connects.
const LIMITS: Limits = Limits {
    maximum_message_bytes: 16_777_216,
    maximum_snapshot_products: 10_000,
    maximum_delta_changes: 1_024,
    maximum_waveform_viewport_samples: 262_144,
    journal_capacity: 100_000,
    maximum_monitored_sites: 32,
};

/// The default endpoint, per platform.
pub fn default_endpoint() -> io::Result<String> {
    eew_backend::local_endpoint::default_endpoint()
}

/// The launcher creates the unique marker before waiting for the daemon to
/// finish its existing capture and backend drains. Terminal runs also accept Ctrl+C.
async fn operator_stop(marker: Option<&std::path::Path>) -> Result<()> {
    let file_stop = async {
        let Some(path) = marker else {
            return std::future::pending::<Result<()>>().await;
        };
        loop {
            if path.try_exists().context("read installed stop request")? {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    };
    tokio::select! {
        result = file_stop => result,
        result = tokio::signal::ctrl_c() => result.context("wait for operator stop"),
    }
}

/// Runs the backend until the process is asked to stop.
///
/// # Errors
///
/// Returns the reason the endpoint could not be created or the service could
/// not be built. A client-side failure ends that session and is not an error
/// here: the daemon is expected to outlive whatever connects to it.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run(
    endpoint: String,
    service_instance_id: Option<String>,
    site_registry_path: Option<PathBuf>,
    lifecycle_root: Option<PathBuf>,
    lifecycle_predecessors: Vec<PathBuf>,
    lifecycle_demo: bool,
    decisions: DecisionOptions,
    development_signing_key: Option<PathBuf>,
    development_replay_checkpoint: Option<PathBuf>,
    development_live_shadow: Option<eew_core::ValidatedConfig>,
    development_station_motion: bool,
    development_direct_nowcast: Option<ScientificJsonInput>,
    development_source: Option<ScientificJsonInput>,
    installed_stop_file: Option<PathBuf>,
) -> Result<()> {
    anyhow::ensure!(
        !development_station_motion || development_live_shadow.is_some(),
        "development station motion requires the explicit live station owner"
    );
    anyhow::ensure!(
        development_direct_nowcast.is_none()
            || (development_station_motion && development_live_shadow.is_some()),
        "direct nowcast requires the explicit independent live station motion owner"
    );
    let direct_nowcast = development_direct_nowcast
        .map(|input| input.load(ScientificJsonKind::DirectNowcast))
        .transpose()?;
    anyhow::ensure!(
        development_source.is_none() || development_live_shadow.is_some(),
        "development source requires the explicit finite live-shadow owner"
    );
    let source_fitting = development_source
        .map(|input| input.load(ScientificJsonKind::SourceFitting))
        .transpose()?;
    anyhow::ensure!(
        development_live_shadow.is_none()
            || (lifecycle_root.is_none()
                && decisions.decision_root.is_none()
                && development_replay_checkpoint.is_none()),
        "development live station owner excludes replay and ledger authorities"
    );
    anyhow::ensure!(
        development_replay_checkpoint.is_none()
            || (lifecycle_root.is_none() && decisions.decision_root.is_none()),
        "development replay reconstruction excludes host-clock authority ledgers"
    );
    let signer = development_signing_key
        .as_deref()
        .map(load_development_signer)
        .transpose()?;
    decisions.validate(lifecycle_root.as_deref(), &lifecycle_predecessors)?;
    if lifecycle_demo {
        anyhow::ensure!(
            lifecycle_root.as_ref().is_some_and(|root| !root.exists())
                && lifecycle_predecessors.is_empty(),
            "authored lifecycle demo requires a new absent root and no predecessors"
        );
    }
    let service_instance_id = service_instance_id.unwrap_or_else(|| runtime_identity("service"));
    let stream_epoch = runtime_identity("epoch");
    let reconstruction = development_replay_checkpoint
        .as_deref()
        .map(|path| {
            eew_backend::reconstruction::ReconstructionFile::exclude_input_paths(
                path,
                site_registry_path
                    .iter()
                    .chain(development_signing_key.iter())
                    .map(|p| p.as_path()),
            )?;
            eew_backend::reconstruction::ReconstructionFile::open(path, current_binary_hash()?)
                .map_err(anyhow::Error::from)
        })
        .transpose()?;
    if let Some((file, _)) = &reconstruction {
        file.exclude_inputs(site_registry_path.iter().map(|path| path.as_path()))?;
    }
    let clock = std::sync::Arc::new(eew_core::SystemClock::new());
    let mut service = build_service(
        &service_instance_id,
        &stream_epoch,
        site_registry_path,
        clock.clone(),
    )?;
    if let Some((file, checkpoint)) = reconstruction {
        service.attach_reconstruction_file(file, checkpoint)?;
        tracing::info!(
            "private historical replay reconstruction admitted; replay paused, no warning authority"
        );
    }
    if let Some(root) = lifecycle_root {
        let authority = content_hash(runtime_identity("lifecycle-authority").as_bytes());
        let epoch = content_hash(runtime_identity("lifecycle-clock-epoch").as_bytes());
        let mut lifecycle =
            tokio::task::spawn_blocking(
                move || -> Result<eew_backend::lifecycle::BackendLifecycle> {
                    let mut settings = eew_backend::lifecycle::BackendLifecycleSettings {
                        evidence_class: eew_domain::EvidenceClass::SyntheticFaultInjection,
                        producer: eew_core::EventLifecycleProducer {
                            software_sha256: current_binary_hash()?,
                            configuration_sha256: content_hash(b"pending configuration encoding"),
                        },
                        max_events: 128,
                        max_evidence_refs: 64,
                        max_lineage_refs: 16,
                        max_commits: 4096,
                        max_storage_bytes: 1_073_741_824,
                    };
                    let policy = serde_json::to_vec(&(
                        "eewd.offline-lifecycle/1",
                        settings.evidence_class,
                        settings.max_events,
                        settings.max_evidence_refs,
                        settings.max_lineage_refs,
                        settings.max_commits,
                        settings.max_storage_bytes,
                    ))?;
                    settings.producer.configuration_sha256 = content_hash(&policy);
                    if lifecycle_demo {
                        settings.producer.configuration_sha256 = content_hash(&serde_json::to_vec(
                            &("eewd.authored-lifecycle-demo/1", &policy, 2_000_000_000_u64),
                        )?);
                    }
                    eew_backend::lifecycle::BackendLifecycle::open_or_create_with_predecessors(
                        root,
                        settings,
                        authority,
                        epoch,
                        std::sync::Arc::new(eew_core::SystemClock::new()),
                        &lifecycle_predecessors,
                    )
                    .map_err(Into::into)
                },
            )
            .await
            .context("join lifecycle initialization")??;
        if lifecycle_demo {
            lifecycle.submit(eew_core::EventLifecycleCommand::Birth(eew_core::EventBirth {
                evidence_refs: vec![content_hash(b"eewd.authored-lifecycle-demo/1; one project-authored bookkeeping birth; no waveform, association or source")],
                lease: eew_domain::DurationNanos::from_nanos(2_000_000_000),
            }))?;
            tracing::info!(
                evidence_class = "synthetic_fault_injection",
                "one authored lifecycle demonstration submitted; no scientific source or warning"
            );
        }
        service.attach_lifecycle(lifecycle)?;
        tracing::info!(
            evidence_class = "synthetic_fault_injection",
            source_products = "unavailable",
            "backend lifecycle registration and recovery admitted"
        );
    }
    decisions.attach(&mut service).await?;
    tracing::info!(
        monitored_site_persistence = if service.site_registry().persistence_configured() {
            "explicit_local_file"
        } else {
            "session_only"
        },
        maximum_monitored_sites = service.site_registry().maximum_sites(),
        "private monitored-site registry admitted"
    );
    let mut listener = Endpoint::bind(&endpoint)
        .with_context(|| format!("binding the local endpoint at {endpoint}"))?;

    let (stop, stopped) = tokio::sync::watch::channel(false);
    let mut capture_worker = None;
    let mut drain = eew_core::DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT;
    if let Some(config) = development_live_shadow {
        let profile = match config.live_stationxml() {
            eew_core::ValidatedLiveStationXmlActivation::Development(profile) => profile,
            _ => anyhow::bail!("development StationXML is required"),
        };
        anyhow::ensure!(
            config.development_capture().is_some(),
            "finite development capture is required"
        );
        drain += profile.request_timeout();
        let mut station =
            eewd::development_station::Owner::new(development_producer()?, clock.clone())?;
        if development_station_motion {
            station.enable_motion(&runtime_identity("live-motion"))?;
        }
        if let Some(nowcast) = direct_nowcast {
            nowcast.enable(&mut station)?;
        }
        if let Some(source) = source_fitting {
            source.enable(&mut station)?;
        }
        let receiver = station.connect_live_view(
            eew_backend::live_station::view::InputMode::DevelopmentProvider,
            profile.registry().required_sources().to_vec(),
            5_000_000_000,
        )?;
        service.attach_development_live_station(receiver)?;
        let capture_failed = station.capture_failure_notifier();
        let station = std::sync::Arc::new(std::sync::Mutex::new(station));
        capture_worker = Some(tokio::spawn(async move {
            let result = eewd::development_capture::run_with_live_station(
                &config,
                clock,
                stopped,
                station.clone(),
            )
            .await;
            let failed_capture = result.as_ref().map_or(true, |r| {
                r.capture.failure_category.is_some()
                    || r.metadata
                        .as_ref()
                        .is_some_and(|m| m.failure_category.is_some())
            });
            let failed_station = result.as_ref().is_ok_and(|r| {
                r.station_processing
                    .as_ref()
                    .is_some_and(|s| s.failure_category.is_some())
            });
            if failed_capture {
                capture_failed();
            }
            if failed_capture || failed_station {
                tracing::warn!("finite development station capture failed; client status retained");
                anyhow::bail!("finite development station capture or processing failed");
            } else {
                tracing::info!(
                    "finite development station capture finished; retained client state remains available"
                );
            }
            result
        }));
    }
    service.enable_backend_replay(std::sync::Arc::new(eew_core::SystemClock::new()))?;
    let (execution, mut owner) = ExecutionHandle::spawn(service);
    let mut owner_finished = false;
    let outcome = tokio::select! {
        result = serve_clients(&mut listener, &execution, signer) => result,
        result = operator_stop(installed_stop_file.as_deref()) => result,
        result = &mut owner => {
            owner_finished = true;
            match result {
                Ok(_) => Err(anyhow::anyhow!("backend execution owner stopped unexpectedly")),
                Err(error) => Err(error).context("join backend execution owner"),
            }
        },
    };
    let _stop = stop.send(true);
    let capture_outcome = async {
        if let Some(mut worker) = capture_worker {
            match tokio::time::timeout(drain, &mut worker).await {
                Ok(result) => {
                    result.context("join development capture")??;
                }
                Err(_) => {
                    worker.abort();
                    anyhow::bail!("development capture shutdown outcome unknown");
                }
            }
        }
        Ok(())
    }
    .await;
    let owner_outcome = if owner_finished {
        drop(execution);
        Ok(())
    } else {
        drain_execution_owner(execution, owner).await
    };
    outcome.and(capture_outcome).and(owner_outcome)
}

/// Bounded shutdown drain ceiling for served regional capture runs.
///
/// A 44-station regional run flushes capture read-back, station workers,
/// closed-progress witnesses, four journals, and the rolling ledger on exit,
/// which routinely exceeds the single-stage 5 s drain budget on Windows NTFS.
const REGIONAL_SERVED_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

async fn init_live_ntp_clock(
    descriptor: &std::path::Path,
    shutdown: tokio::sync::watch::Receiver<bool>,
) -> (
    std::sync::Arc<eew_core::NtpClock>,
    tokio::task::JoinHandle<()>,
) {
    let ntp = std::sync::Arc::new(eew_core::NtpClock::new());
    if eewd::development_regional::descriptor_uses_only_loopback_endpoints(descriptor) {
        return (ntp, tokio::spawn(async {}));
    }
    let snap = ntp
        .sync_once(
            eew_core::DEFAULT_NTP_SERVERS,
            eew_core::DEFAULT_QUERY_TIMEOUT,
        )
        .await;
    if snap.synced {
        tracing::info!(
            server = snap.server.as_deref().unwrap_or(""),
            stratum = snap.stratum.unwrap_or(0),
            offset_ms = snap.offset_nanos.unwrap_or(0) / 1_000_000,
            round_trip_ms = snap.round_trip_nanos.unwrap_or(0) / 1_000_000,
            uncertainty_ms = snap.uncertainty_nanos.unwrap_or(0) / 1_000_000,
            "NTP clock synchronized for live regional monitoring (host clock remains scientifically unqualified)"
        );
    } else {
        tracing::warn!(
            reason = snap.failure_reason.as_deref().unwrap_or("unreachable"),
            "NTP clock sync unavailable; falling back to host system clock"
        );
    }
    let refresh = ntp.spawn_refresh(eew_core::DEFAULT_REFRESH_INTERVAL, shutdown);
    (ntp, refresh)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_regional_station_view(
    path: PathBuf,
    context: eew_core::ConfigValidationContext,
    producer: ProducerIdentity,
    options: eewd::development_regional::RegionalRunOptions,
    mut admission: eewd::development_regional::RegionalRunAdmission,
    station: Option<eew_ingest::SeedLinkStationKey>,
    endpoint: String,
    service_instance_id: Option<String>,
    site_registry_path: Option<PathBuf>,
    signing_key: Option<PathBuf>,
) -> Result<()> {
    let signer = signing_key
        .as_deref()
        .map(load_development_signer)
        .transpose()?;
    let mut listener = Endpoint::bind(&endpoint)
        .with_context(|| format!("binding the local endpoint at {endpoint}"))?;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let (ntp_clock, ntp_refresh) = init_live_ntp_clock(&path, stopped.clone()).await;
    let clock: std::sync::Arc<dyn eew_core::Clock> = ntp_clock.clone();
    let mut service = build_service(
        &service_instance_id.unwrap_or_else(|| runtime_identity("service")),
        &runtime_identity("epoch"),
        site_registry_path,
        clock.clone(),
    )?;
    service.set_ntp_clock(ntp_clock);
    use eewd::development_regional::StationViewRequest;
    let attach_site_decision = station.is_none();
    let (request, fixed, monitor) = if let Some(station) = station {
        let (request, ready) = StationViewRequest::new(station);
        let history = eew_backend::waveform::LiveWaveformHistory::default();
        (
            request.with_waveforms(history.clone()),
            Some((ready, history)),
            None,
        )
    } else {
        let (request, ready) = StationViewRequest::monitor();
        (request, None, Some(ready))
    };
    let (request, source_ready) = request.with_regional_source();
    let (request, nowcast_ready) = request.with_regional_nowcast();
    let (request, decision_ready) = if attach_site_decision {
        let (request, ready) = request.with_regional_decision();
        (request, Some(ready))
    } else {
        (request, None)
    };
    admission.station_view = Some(request);
    admission.finalized_predecessor_only = true;
    let mut capture = tokio::spawn(async move {
        eewd::development_regional::run_with_admission(
            &path, &context, producer, clock, stopped, options, admission,
        )
        .await
    });
    let attach = async {
        if let Some((ready, history)) = fixed {
            let receiver = ready.await.context("regional station view did not start")?;
            service.attach_development_live_station_with_waveforms(receiver, history)?;
        } else if let Some(ready) = monitor {
            let subscriptions = ready
                .await
                .context("regional station monitor did not start")?;
            service.attach_development_regional_station_monitor(subscriptions)?;
        }
        Ok(true)
    };
    let startup = tokio::select! {
        ready = attach => ready,
        stopped = tokio::signal::ctrl_c() => stopped.map(|()| false).context("wait for operator stop"),
    };
    let outcome =
        match startup {
            Ok(true) => async {
                if let Some(source) = source_ready
                    .await
                    .context("regional source view did not start")?
                {
                    source.attach(&mut service)?;
                }
                if let Some(nowcast) = nowcast_ready
                    .await
                    .context("regional direct-motion view did not start")?
                {
                    service.attach_development_regional_nowcast(nowcast)?;
                }
                if let Some(ready) = decision_ready
                    && let Some(decision) = ready
                        .await
                        .context("regional site decision view did not start")?
                {
                    service.attach_development_regional_decision(decision)?;
                }
                let (execution, mut owner) = ExecutionHandle::spawn(service);
                let mut owner_finished = false;
                let outcome = tokio::select! {
                    result = serve_clients(&mut listener, &execution, signer) => result,
                    result = tokio::signal::ctrl_c() => result.context("wait for operator stop"),
                    result = &mut owner => {
                        owner_finished = true;
                        result.context("join regional station backend owner")?;
                        Err(anyhow::anyhow!("regional station backend owner stopped unexpectedly"))
                    },
                };
                stop.send_replace(true);
                if owner_finished {
                    outcome
                } else {
                    outcome.and(drain_execution_owner(execution, owner).await)
                }
            }
            .await,
            Ok(false) => Ok(()),
            Err(error) => Err(error),
        };
    stop.send_replace(true);
    ntp_refresh.abort();
    drop(ntp_refresh.await);
    let capture_result =
        match tokio::time::timeout(REGIONAL_SERVED_DRAIN_TIMEOUT, &mut capture).await {
            Ok(result) => result.context("join regional station capture")?,
            Err(_) => {
                capture.abort();
                anyhow::bail!("regional station capture shutdown outcome unknown");
            }
        };
    let report = capture_result?;
    anyhow::ensure!(
        report["status"] == "stopped",
        "regional station capture failed; see the retained regional result"
    );
    outcome
}

/// One rolling run's view receivers, fulfilled as the run starts.
struct RunViews {
    monitor: tokio::sync::oneshot::Receiver<Vec<eew_backend::live_station::monitor::Subscription>>,
    source: tokio::sync::oneshot::Receiver<Option<eewd::development_regional::RegionalSourceViews>>,
    nowcast: tokio::sync::oneshot::Receiver<
        Option<eew_backend::live_station::nowcast::RegionalNowcastReceiver>,
    >,
    decision: tokio::sync::oneshot::Receiver<
        Option<eew_backend::site::policy::current::RegionalDecisionReceiver>,
    >,
}

/// A started run's views, ready for the backend owner.
struct ReadyViews {
    monitor: Vec<eew_backend::live_station::monitor::Subscription>,
    source: Option<eewd::development_regional::RegionalSourceViews>,
    nowcast: Option<eew_backend::live_station::nowcast::RegionalNowcastReceiver>,
    decision: Option<eew_backend::site::policy::current::RegionalDecisionReceiver>,
}

impl RunViews {
    /// The monitor, source, direct-motion and site-decision requests the
    /// single-run monitor path makes, for one rolling run.
    fn request() -> (eewd::development_regional::StationViewRequest, Self) {
        let (request, monitor) = eewd::development_regional::StationViewRequest::monitor();
        let (request, source) = request.with_regional_source();
        let (request, nowcast) = request.with_regional_nowcast();
        let (request, decision) = request.with_regional_decision();
        (
            request,
            Self {
                monitor,
                source,
                nowcast,
                decision,
            },
        )
    }

    async fn ready(self) -> Result<ReadyViews> {
        Ok(ReadyViews {
            monitor: self
                .monitor
                .await
                .context("the rolling run did not start its station monitor")?,
            source: self
                .source
                .await
                .context("the rolling run's regional source view did not start")?,
            nowcast: self
                .nowcast
                .await
                .context("the rolling run's direct-motion view did not start")?,
            decision: self
                .decision
                .await
                .context("the rolling run's site decision view did not start")?,
        })
    }
}

impl ReadyViews {
    /// Attaches the monitor, replacing a finished predecessor's, then the
    /// run's own source, direct-motion and site-decision views.
    fn attach(
        self,
        service: &mut BackendService,
        replace: bool,
    ) -> Result<(), eew_backend::BackendError> {
        if replace {
            service.replace_development_regional_station_monitor(self.monitor)?;
        } else {
            service.attach_development_regional_station_monitor(self.monitor)?;
        }
        if let Some(source) = self.source {
            source.attach(service)?;
        }
        if let Some(nowcast) = self.nowcast {
            service.attach_development_regional_nowcast(nowcast)?;
        }
        if let Some(decision) = self.decision {
            service.attach_development_regional_decision(decision)?;
        }
        Ok(())
    }
}

/// The saved site a rolling run evaluates (ADR-0117), from this service's registry.
fn saved_site(service: &BackendService) -> Option<eew_protocol::MonitoredSite> {
    eewd::development_regional::rolling::eligible_site(service.site_registry().sites())
}

/// Reads the registry's saved site once a second through the owner and
/// publishes a change to the rolling supervisor, which rotates the run.
fn follow_saved_site(
    execution: ExecutionHandle,
    sender: std::sync::Arc<tokio::sync::watch::Sender<Option<eew_protocol::MonitoredSite>>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let sender = sender.clone();
            let read = execution
                .change(move |service| {
                    let site = saved_site(service);
                    sender.send_if_modified(|current| {
                        let changed = *current != site;
                        if changed {
                            *current = site;
                        }
                        changed
                    });
                    Ok(())
                })
                .await;
            if read.is_err() {
                break;
            }
        }
    })
}

/// Serves one console across rolling regional runs (ADR-0116). The first
/// run's views attach before serving starts; each successor's replace them at
/// a fresh stream epoch, with its own source, direct-motion and site-decision
/// views, so a connected console receives a new snapshot instead of the
/// finished run's state.
#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the single-run serving entry point"
)]
pub(crate) async fn run_rolling_regional_monitor(
    path: PathBuf,
    context: eew_core::ConfigValidationContext,
    producer: ProducerIdentity,
    options: eewd::development_regional::RollingRunOptions,
    rolling: eewd::development_regional::RollingConfig,
    endpoint: String,
    service_instance_id: Option<String>,
    site_registry_path: Option<PathBuf>,
    signing_key: Option<PathBuf>,
    installed_stop_file: Option<PathBuf>,
) -> Result<()> {
    use eewd::development_regional::RegionalRunAdmission;
    anyhow::ensure!(
        !rolling.follow_saved_site || site_registry_path.is_some(),
        "following the saved site needs --site-registry"
    );
    let signer = signing_key
        .as_deref()
        .map(load_development_signer)
        .transpose()?;
    let mut listener = Endpoint::bind(&endpoint)
        .with_context(|| format!("binding the local endpoint at {endpoint}"))?;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let (ntp_clock, ntp_refresh) = init_live_ntp_clock(&path, stopped.clone()).await;
    let clock: std::sync::Arc<dyn eew_core::Clock> = ntp_clock.clone();
    let mut service = build_service(
        &service_instance_id.unwrap_or_else(|| runtime_identity("service")),
        &runtime_identity("epoch"),
        site_registry_path,
        clock.clone(),
    )?;
    service.set_ntp_clock(ntp_clock);
    let (views, mut successors) = tokio::sync::mpsc::channel::<RunViews>(2);
    // ADR-0117: the saved site each run evaluates, kept current from the
    // registry this service owns.
    let (site_sender, site_receiver) = if rolling.follow_saved_site {
        let (sender, receiver) = tokio::sync::watch::channel(saved_site(&service));
        (Some(std::sync::Arc::new(sender)), Some(receiver))
    } else {
        (None, None)
    };
    let mut capture = tokio::spawn({
        let clock = clock.clone();
        async move {
            eewd::development_regional::run_rolling_with(
                &path,
                stopped,
                options,
                &rolling,
                site_receiver,
                |descriptor, run_options, run_stop| {
                    let (request, ready) = RunViews::request();
                    let admission = RegionalRunAdmission {
                        station_view: Some(request),
                        finalized_predecessor_only: true,
                        ..Default::default()
                    };
                    let (context, producer, clock, stop, views) = (
                        &context,
                        producer.clone(),
                        clock.clone(),
                        run_stop,
                        views.clone(),
                    );
                    async move {
                        views
                            .send(ready)
                            .await
                            .map_err(|_| anyhow::anyhow!("the console server stopped"))?;
                        eewd::development_regional::run_with_admission(
                            &descriptor,
                            context,
                            producer,
                            clock,
                            stop,
                            run_options,
                            admission,
                        )
                        .await
                    }
                },
            )
            .await
        }
    });
    let stop_requested = operator_stop(installed_stop_file.as_deref());
    tokio::pin!(stop_requested);
    let first = tokio::select! {
        ready = async {
            let Some(ready) = successors.recv().await else {
                return Ok::<_, anyhow::Error>(None);
            };
            ready.ready().await.map(Some)
        } => ready,
        stopped = &mut stop_requested => stopped.map(|()| None),
    };
    let outcome = match first {
        Ok(Some(ready)) => {
            // Admitting the first live view before serving this endpoint
            // keeps a bundled replay from becoming a competing authority.
            ready.attach(&mut service, false)?;
            let (execution, mut owner) = ExecutionHandle::spawn(service);
            let follower = site_sender.map(|sender| follow_saved_site(execution.clone(), sender));
            let mut owner_finished = false;
            let outcome = {
                let clients = serve_clients(&mut listener, &execution, signer);
                let follow_runs = async {
                    // Admit successors in producer order, even when an older
                    // run's views take longer to become ready.
                    while let Some(ready) = successors.recv().await {
                        match ready.ready().await {
                            Ok(views) => {
                                if let Err(error) = execution
                                    .change(move |service| views.attach(service, true))
                                    .await
                                {
                                    tracing::warn!(%error, "rolling successor views were not attached");
                                }
                            }
                            Err(error) => {
                                tracing::warn!(%error, "a rolling successor did not start its views")
                            }
                        }
                    }
                };
                tokio::pin!(clients, follow_runs);
                let mut rolling_open = true;
                loop {
                    tokio::select! {
                        result = &mut clients => break result,
                        result = &mut stop_requested => break result,
                        result = &mut owner => {
                            owner_finished = true;
                            result.context("join rolling regional backend owner")?;
                            break Err(anyhow::anyhow!("rolling regional backend owner stopped unexpectedly"));
                        }
                        () = &mut follow_runs, if rolling_open => {
                            // Installed owners can reopen the offline feed on
                            // terminal failure. Standalone runs retain their
                            // last view for inspection.
                            if installed_stop_file.is_some() {
                                break Ok(());
                            }
                            rolling_open = false;
                        },
                    }
                }
            };
            stop.send_replace(true);
            if let Some(follower) = follower {
                follower.abort();
                drop(follower.await);
            }
            if owner_finished {
                outcome
            } else {
                outcome.and(drain_execution_owner(execution, owner).await)
            }
        }
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    stop.send_replace(true);
    ntp_refresh.abort();
    drop(ntp_refresh.await);
    let report = match tokio::time::timeout(REGIONAL_SERVED_DRAIN_TIMEOUT, &mut capture).await {
        Ok(result) => result.context("join rolling regional capture")??,
        Err(_) => {
            capture.abort();
            anyhow::bail!("rolling regional capture shutdown outcome unknown");
        }
    };
    tracing::info!(runs = %report["runs"], reason = %report["reason"], "rolling regional supervisor stopped");
    outcome
}

async fn drain_execution_owner(
    execution: ExecutionHandle,
    owner: tokio::task::JoinHandle<BackendService>,
) -> Result<()> {
    // Closing admission lets the owner finish an already admitted site write.
    // Aborting the owner would detach its blocking write, not roll it back.
    drop(execution);
    tracing::info!("draining admitted backend work; filesystem I/O can delay orderly shutdown");
    let mut service = owner.await.context("drain backend execution owner")?;
    let decisions = service
        .close_decisions()
        .await
        .context("close backend decision owner");
    let lifecycle = service
        .close_lifecycle()
        .await
        .context("close backend lifecycle owner");
    decisions.and(lifecycle)
}

async fn serve_clients(
    listener: &mut Endpoint,
    service: &ExecutionHandle,
    signer: Option<eew_protocol::signed::DevelopmentSigner>,
) -> Result<()> {
    loop {
        // An endpoint failure is different from a connected client's failure.
        // Return through run's worker/owner shutdown rather than spin
        // on a listener that may no longer be able to accept anything.
        let stream = listener
            .accept()
            .await
            .context("local endpoint accept failed; stopping the daemon")?;
        // The endpoint still admits one console at a time. Its reads, writes
        // and checkpoint wait never borrow or stop the execution owner.
        match serve_owned(stream, service, signer.clone()).await {
            Ok(()) => tracing::info!("the console disconnected"),
            Err(error) => tracing::warn!(%error, "the session ended"),
        }
    }
}

pub(super) struct ScientificJsonInput {
    pub(super) configuration: PathBuf,
    pub(super) signature: Option<PathBuf>,
    pub(super) public_key: Option<String>,
}

#[derive(Clone, Copy)]
enum ScientificJsonKind {
    DirectNowcast,
    SourceFitting,
}

struct LoadedScientificJson {
    kind: ScientificJsonKind,
    original: Vec<u8>,
    authenticated: Option<(Sha256Hex, Sha256Hex)>,
}

impl ScientificJsonInput {
    fn load(self, kind: ScientificJsonKind) -> Result<LoadedScientificJson> {
        let maximum = match kind {
            ScientificJsonKind::DirectNowcast => {
                eew_backend::live_station::nowcast::MAX_CONFIG_BYTES
            }
            ScientificJsonKind::SourceFitting => eew_backend::source::live::MAX_CONFIG_BYTES,
        };
        let original = load_live_consumer_config(&self.configuration, maximum)?;
        let authenticated = match (self.signature, self.public_key) {
            (None, None) => None,
            (Some(signature), Some(public_key)) => {
                Some(kind.verify(&original, &signature, &public_key)?)
            }
            _ => {
                anyhow::bail!(
                    "a detached scientific configuration signature requires its pinned public key"
                )
            }
        };
        Ok(LoadedScientificJson {
            kind,
            original,
            authenticated,
        })
    }
}

impl ScientificJsonKind {
    fn verify(
        self,
        original: &[u8],
        signature: &std::path::Path,
        public_key: &str,
    ) -> Result<(Sha256Hex, Sha256Hex)> {
        match self {
            Self::DirectNowcast => {
                let key = direct_nowcast_config::TrustedDirectNowcastKey::from_hex(public_key)?;
                let detached = crate::read_detached_signature(
                    signature,
                    direct_nowcast_config::DETACHED_SIGNATURE_BYTES,
                )?;
                Ok((key.verify(original, &detached)?, key.identity()))
            }
            Self::SourceFitting => {
                let key = source_fitting_config::TrustedSourceFittingKey::from_hex(public_key)?;
                let detached = crate::read_detached_signature(
                    signature,
                    source_fitting_config::DETACHED_SIGNATURE_BYTES,
                )?;
                Ok((key.verify(original, &detached)?, key.identity()))
            }
        }
    }
}

impl LoadedScientificJson {
    fn enable(self, station: &mut eewd::development_station::Owner) -> Result<()> {
        let message = match self.kind {
            ScientificJsonKind::DirectNowcast => {
                station.enable_direct_nowcast(&self.original)?;
                "authenticated and admitted direct-nowcast JSON"
            }
            ScientificJsonKind::SourceFitting => {
                station.enable_source(&self.original, &runtime_identity("live-source"))?;
                "authenticated and admitted source-fitting JSON"
            }
        };
        if let Some((configuration_sha256, signer_sha256)) = self.authenticated {
            tracing::info!(%configuration_sha256, %signer_sha256, "{message}");
        }
        Ok(())
    }
}

fn load_live_consumer_config(path: &std::path::Path, maximum: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).context("open live scientific consumer configuration")?;
    let mut bytes = Vec::new();
    file.take(u64::try_from(maximum)? + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= maximum,
        "live scientific consumer configuration exceeds byte capacity"
    );
    Ok(bytes)
}

fn load_development_signer(
    path: &std::path::Path,
) -> Result<eew_protocol::signed::DevelopmentSigner> {
    use std::io::Read;
    let metadata =
        std::fs::symlink_metadata(path).context("inspect private development signing key")?;
    anyhow::ensure!(
        metadata.file_type().is_file() && metadata.len() <= 4096,
        "development signing key must be a bounded regular PKCS#8 file"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .context("open private development signing key")?
        .take(4097)
        .read_to_end(&mut bytes)
        .context("read private development signing key")?;
    anyhow::ensure!(
        bytes.len() <= 4096,
        "development signing key grew beyond its bound"
    );
    eew_protocol::signed::DevelopmentSigner::from_pkcs8(&bytes)
        .context("decode private development signing key")
}

fn build_service(
    service_instance_id: &str,
    stream_epoch: &str,
    site_registry_path: Option<PathBuf>,
    clock: std::sync::Arc<dyn eew_core::Clock>,
) -> Result<BackendService> {
    let producer = development_producer()?;
    let origin = ProtocolTimestamp::parse("2026-08-20T00:00:00Z")
        .context("the demo origin instant is not a protocol timestamp")?;
    let sites = site_registry_path.map_or_else(
        || eew_backend::SiteRegistry::ephemeral(LIMITS.maximum_monitored_sites),
        |path| eew_backend::SiteRegistry::load_local_file(path, LIMITS.maximum_monitored_sites),
    )?;
    BackendService::new_with_site_registry_and_publication_clock(
        service_instance_id,
        stream_epoch,
        producer,
        origin,
        LIMITS,
        sites,
        clock,
    )
    .context("building the backend service")
}

pub(crate) fn development_producer() -> Result<ProducerIdentity> {
    let (commit_sha, dirty) = build_commit_identity();
    Ok(ProducerIdentity {
        component: "eewd".to_owned(),
        build: BuildIdentity {
            build_id: OpaqueId::new("build_id", format!("build.{}", env!("CARGO_PKG_VERSION")))
                .context("the build identifier is not a usable identity")?,
            commit_sha,
            version: env!("CARGO_PKG_VERSION").to_owned(),
            target: std::env::consts::ARCH.to_owned(),
            dirty,
        },
        // No static scientific configuration file participates in the bundled
        // demo. Mutable private sites carry their own opaque identity and
        // revision in their product lineage; they are deliberately not folded
        // into a stable coordinate hash, which planning/16 forbids as a privacy
        // pseudonym. The persistence path likewise never enters diagnostics.
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).map_err(|reason| {
            anyhow::anyhow!("the empty configuration digest is not a digest: {reason}")
        })?,
    })
}

fn content_hash(bytes: &[u8]) -> eew_domain::ContentHash {
    eew_domain::ContentHash::from_bytes(Sha256::digest(bytes).into())
}

fn build_commit_identity() -> (String, bool) {
    let commit = option_env!("EEW_COMMIT_SHA").filter(|value| {
        value.len() == 40
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    });
    commit.map_or_else(|| ("0".repeat(40), true), |value| (value.to_owned(), false))
}

fn runtime_identity(kind: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let nonce = NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{kind}.eewd.{}.{}.{}", std::process::id(), nanos, nonce)
}

/// The platform's local endpoint.
///
/// Split by `cfg` rather than abstracted behind a trait: there are exactly two
/// implementations, they differ only in how a connection is obtained, and the
/// session that consumes them is already generic over the stream.
struct Endpoint {
    #[cfg(windows)]
    name: String,
    #[cfg(windows)]
    dacl: OwnerOnlyDacl,
    #[cfg(windows)]
    server: tokio::net::windows::named_pipe::NamedPipeServer,
    #[cfg(all(test, windows))]
    fault: Option<PipeFault>,
    #[cfg(all(test, windows))]
    accept_calls: usize,
    #[cfg(not(windows))]
    listener: tokio::net::UnixListener,
    #[cfg(not(windows))]
    path: PathBuf,
    #[cfg(not(windows))]
    identity: SocketIdentity,
}

#[cfg(all(test, windows))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PipeFault {
    Connect,
    Replacement,
}

#[cfg(not(windows))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SocketIdentity {
    device: u64,
    inode: u64,
}

#[cfg(not(windows))]
impl SocketIdentity {
    fn read(path: &std::path::Path) -> io::Result<Self> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let metadata = std::fs::symlink_metadata(path)?;
        if !metadata.file_type().is_socket() {
            return Err(io::Error::other(
                "local endpoint path is no longer a socket",
            ));
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

#[cfg(windows)]
impl Endpoint {
    fn bind(endpoint: &str) -> Result<Self> {
        let dacl = OwnerOnlyDacl::for_current_user()
            .context("create the named pipe ACL for the daemon process user and LocalSystem")?;
        let server = create_instance(OsStr::new(endpoint), &dacl, true)
            .with_context(|| format!("creating the named pipe {endpoint}"))?;
        Ok(Self {
            name: endpoint.to_owned(),
            dacl,
            server,
            #[cfg(test)]
            fault: None,
            #[cfg(test)]
            accept_calls: 0,
        })
    }

    async fn accept(&mut self) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
        // A named pipe instance *is* the connection once a client attaches, so
        // the next instance is created before this one is handed out. Creating
        // it afterwards leaves a window where a connecting client is refused.
        #[cfg(test)]
        {
            self.accept_calls += 1;
        }
        self.server.connect().await?;
        #[cfg(test)]
        if self.fault == Some(PipeFault::Connect) {
            return Err(io::Error::other("injected pipe connect completion failure"));
        }
        #[cfg(test)]
        if self.fault == Some(PipeFault::Replacement) {
            return Err(io::Error::other(
                "injected replacement pipe creation failure",
            ));
        }
        let next = create_instance(OsStr::new(&self.name), &self.dacl, false)?;
        Ok(std::mem::replace(&mut self.server, next))
    }
}

#[cfg(not(windows))]
impl Endpoint {
    fn bind(endpoint: &str) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;

        let path = PathBuf::from(endpoint);
        eew_backend::local_endpoint::prepare_parent(&path)
            .context("prepare private local endpoint directory")?;
        // Connecting cannot prove ownership or staleness. Preserve every
        // existing entry, including a dead socket, for deliberate operator
        // cleanup after confirming that no daemon owns it.
        match std::fs::symlink_metadata(&path) {
            Ok(_) => anyhow::bail!(
                "local endpoint already exists at {endpoint}; confirm it is unused before explicitly removing a stale socket"
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspect local endpoint path"),
        }
        let listener = tokio::net::UnixListener::bind(&path)
            .with_context(|| format!("binding the socket at {endpoint}"))?;
        let identity = SocketIdentity::read(&path).context("identify created local socket")?;
        let endpoint = Self {
            listener,
            path,
            identity,
        };
        std::fs::set_permissions(&endpoint.path, std::fs::Permissions::from_mode(0o600))
            .context("restrict created local socket")?;
        Ok(endpoint)
    }

    async fn accept(&mut self) -> io::Result<tokio::net::UnixStream> {
        let (stream, _address) = self.listener.accept().await?;
        Ok(stream)
    }
}

#[cfg(not(windows))]
impl Drop for Endpoint {
    fn drop(&mut self) {
        // Best effort: a socket file outliving its listener is confusing to the
        // next run, and failing to remove it is not worth failing shutdown for.
        if SocketIdentity::read(&self.path).is_ok_and(|identity| identity == self.identity) {
            let _removed = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod endpoint_tests;

#[cfg(test)]
mod tests {
    use super::{LIMITS, build_commit_identity, build_service, default_endpoint, runtime_identity};
    use anyhow::Context;
    use eew_protocol::{
        LocationSource, MonitoredSiteDraft, ProtocolTimestamp, SitePersistencePolicy,
        SitePrivacyPolicy,
    };

    #[test]
    fn private_signing_key_loader_refuses_non_files_oversize_and_secret_diagnostics() {
        let directory = tempfile::tempdir().expect("tempdir");
        assert!(super::load_development_signer(directory.path()).is_err());
        let path = directory.path().join("test-private-key.pk8");
        std::fs::write(&path, vec![0_u8; 4097]).expect("oversized fixture");
        assert!(super::load_development_signer(&path).is_err());
        let secret = "PRIVATE_TEST_CONTENT_MUST_NOT_APPEAR_IN_DIAGNOSTICS";
        std::fs::write(&path, secret).expect("malformed fixture");
        let failure = super::load_development_signer(&path)
            .err()
            .expect("refused");
        assert!(!format!("{failure:#}").contains(secret));
    }

    #[test]
    fn the_default_endpoint_is_local_to_the_platform() {
        let endpoint = default_endpoint().expect("valid local default");
        if cfg!(windows) {
            assert!(
                endpoint.starts_with(r"\\.\pipe\"),
                "a Windows endpoint is a named pipe, not a port: {endpoint}"
            );
        } else {
            assert!(
                endpoint.starts_with('/'),
                "a Unix endpoint is a filesystem path, not a port: {endpoint}"
            );
        }
        // Whichever platform: nothing that could be reached over a network.
        assert!(!endpoint.contains("127.0.0.1"));
        assert!(!endpoint.contains("localhost"));
    }

    #[test]
    fn the_service_builds_and_states_its_bounds() {
        let mut service = build_service(
            "service.test",
            "epoch.test",
            None,
            std::sync::Arc::new(eew_core::SystemClock::new()),
        )
        .expect("the service builds");
        let capabilities = service.capabilities();
        assert_eq!(
            capabilities.limits.maximum_message_bytes,
            LIMITS.maximum_message_bytes
        );
        // A client is told what it may send before it sends anything.
        assert!(capabilities.limits.maximum_delta_changes > 0);
        assert!(!service.snapshot().products.is_empty());
    }

    #[test]
    fn the_serve_path_reloads_explicit_private_site_persistence() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("private-sites.json");
        let acquired = ProtocolTimestamp::parse("2026-08-24T12:00:00Z").expect("valid timestamp");
        let mut registry =
            eew_backend::SiteRegistry::load_local_file(&path, LIMITS.maximum_monitored_sites)
                .expect("registry");
        let created = registry
            .create(
                MonitoredSiteDraft {
                    label: "Restart fixture".to_owned(),
                    latitude_degrees: 35.25,
                    longitude_degrees: -117.75,
                    elevation_metres: None,
                    horizontal_uncertainty_metres: 50.0,
                    location_source: LocationSource::Manual,
                    location_provider: None,
                    acquired_utc: acquired,
                    persistence: SitePersistencePolicy::LocalFile,
                    privacy: SitePrivacyPolicy::PrivateLocalExact,
                    active: true,
                    local_decision_profile_id: None,
                },
                acquired,
            )
            .expect("site persisted");
        drop(registry);

        let mut restarted = build_service(
            "service.restart",
            "epoch.restart",
            Some(path),
            std::sync::Arc::new(eew_core::SystemClock::new()),
        )
        .expect("service restarts");
        assert!(restarted.site_registry().get(&created.site_id).is_some());
        let snapshot = restarted.snapshot();
        assert_eq!(
            snapshot
                .products
                .iter()
                .filter(|product| {
                    product.product_kind == eew_protocol::ProductKind::MonitoredSiteState
                })
                .count(),
            1
        );
        assert_eq!(
            snapshot
                .products
                .iter()
                .filter(|product| product.product_kind == eew_protocol::ProductKind::SiteImpact)
                .count(),
            1
        );
    }

    #[test]
    fn runtime_identities_change_between_calls() {
        let first = runtime_identity("service");
        let second = runtime_identity("service");
        assert_ne!(first, second);
        assert!(eew_protocol::OpaqueId::new("runtime", first).is_ok());
        assert!(eew_protocol::OpaqueId::new("runtime", second).is_ok());
    }

    #[test]
    fn the_runtime_build_commit_has_the_wire_shape() {
        let (commit, dirty) = build_commit_identity();
        assert_eq!(commit.len(), 40);
        assert!(
            commit
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
        );
        if commit.bytes().all(|byte| byte == b'0') {
            assert!(dirty, "an unstamped build must not claim a clean lineage");
        }
    }
    #[test]
    fn signed_direct_nowcast_admits_only_the_original_verified_bytes() -> anyhow::Result<()> {
        use eew_protocol::signed::{DevelopmentSigner, application_config, direct_nowcast_config};
        use ring::{rand::SystemRandom, signature::Ed25519KeyPair};

        let temp = tempfile::tempdir()?;
        let path = temp.path().join("nowcast.json");
        let detached = temp.path().join("nowcast.sig");
        let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| anyhow::anyhow!("generate authored test key"))?;
        let signer = DevelopmentSigner::from_pkcs8(document.as_ref())?;
        let other = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| anyhow::anyhow!("generate alternate authored test key"))?;
        let other = DevelopmentSigner::from_pkcs8(other.as_ref())?;
        let original = br#"{
            "grid": {"grid_id":"authored.signed", "crs":"EPSG:4326",
                "min_latitude_deg":34.0,"max_latitude_deg":35.0,
                "min_longitude_deg":-119.0,"max_longitude_deg":-118.0,"rows":2,"columns":2},
            "radius_km":60.0,"decay_exponent":1.2,"extrapolation_radius_km":5.0,
            "maximum_data_age_nanos":60000000000
        }"#;
        let (signature, configuration) = direct_nowcast_config::sign(&signer, original);
        std::fs::write(&path, original)?;
        std::fs::write(&detached, &signature)?;
        let load = |key: &DevelopmentSigner| {
            super::ScientificJsonInput {
                configuration: path.clone(),
                signature: Some(detached.clone()),
                public_key: Some(key.public_key_hex()),
            }
            .load(super::ScientificJsonKind::DirectNowcast)
        };
        assert!(load(&other).is_err());

        let changed = [original.as_slice(), b"\n"].concat();
        std::fs::write(&path, &changed)?;
        assert!(load(&signer).is_err());
        std::fs::write(&path, original)?;
        std::fs::write(&detached, application_config::sign(&signer, original).0)?;
        assert!(load(&signer).is_err());

        let unrelated_domain = b"eew.eewd.source-json-signature/1\0ed25519\0sha256\0";
        let unrelated = Ed25519KeyPair::from_pkcs8(document.as_ref())
            .map_err(|_| anyhow::anyhow!("read authored test key"))?
            .sign(
                &[
                    unrelated_domain.as_slice(),
                    configuration.content_hash().as_bytes(),
                ]
                .concat(),
            );
        let header = signature
            .lines()
            .next()
            .context("authored signature header")?;
        let unrelated_hex = unrelated
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        std::fs::write(&detached, format!("{header}\n{unrelated_hex}\n"))?;
        assert!(load(&signer).is_err());

        std::fs::write(&detached, &signature)?;
        let loaded = load(&signer)?;
        let mut station = eewd::development_station::Owner::new(
            super::development_producer()?,
            std::sync::Arc::new(eew_core::SystemClock::new()),
        )?;
        station.enable_motion("authored.signed.nowcast")?;
        std::fs::write(&path, &changed)?;
        loaded.enable(&mut station)?;
        assert_eq!(station.nowcast_configuration(), Some(original.as_slice()));
        let summary = station.summary();
        assert!(!summary.warning_capability);
        assert_eq!(
            summary
                .nowcast
                .context("actual nowcast owner")?
                .original_config_sha256,
            configuration.to_hex()
        );

        let mut legacy = eewd::development_station::Owner::new(
            super::development_producer()?,
            std::sync::Arc::new(eew_core::SystemClock::new()),
        )?;
        legacy.enable_motion("authored.unsigned.nowcast")?;
        super::ScientificJsonInput {
            configuration: path,
            signature: None,
            public_key: None,
        }
        .load(super::ScientificJsonKind::DirectNowcast)?
        .enable(&mut legacy)?;
        assert_eq!(legacy.nowcast_configuration(), Some(changed.as_slice()));
        Ok(())
    }

    #[test]
    fn signed_source_fitting_admits_only_valid_original_bytes() -> anyhow::Result<()> {
        use super::{ScientificJsonInput, ScientificJsonKind};
        use eew_protocol::signed::{
            DevelopmentSigner, application_config, direct_nowcast_config, source_fitting_config,
        };
        use ring::{rand::SystemRandom, signature::Ed25519KeyPair};

        let document = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| anyhow::anyhow!("generate authored test key"))?;
        let signer = DevelopmentSigner::from_pkcs8(document.as_ref())?;
        let key = signer.public_key_hex();
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("source.json");
        let detached = temp.path().join("source.sig");
        let original = include_bytes!("../../../tests/fixtures/source-fitting-config.json");
        let (signature, identity) = source_fitting_config::sign(&signer, original);
        std::fs::write(&path, original)?;
        let load = |public_key: String| {
            ScientificJsonInput {
                configuration: path.clone(),
                signature: Some(detached.clone()),
                public_key: Some(public_key),
            }
            .load(ScientificJsonKind::SourceFitting)
        };
        for wrong_kind in [
            application_config::sign(&signer, original).0,
            direct_nowcast_config::sign(&signer, original).0,
        ] {
            std::fs::write(&detached, &wrong_kind)?;
            assert!(load(key.clone()).is_err());
            let (_, original_signature) =
                wrong_kind.split_once('\n').context("wrong-kind header")?;
            let header = signature.lines().next().context("source header")?;
            std::fs::write(&detached, format!("{header}\n{original_signature}"))?;
            assert!(load(key.clone()).is_err());
        }
        std::fs::write(&detached, &signature)?;
        let another = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| anyhow::anyhow!("generate alternate authored test key"))?;
        assert!(load(DevelopmentSigner::from_pkcs8(another.as_ref())?.public_key_hex()).is_err());
        let changed = [original.as_slice(), b"\n"].concat();
        std::fs::write(&path, &changed)?;
        assert!(load(key.clone()).is_err());

        let mut station = eewd::development_station::Owner::new(
            super::development_producer()?,
            std::sync::Arc::new(eew_core::SystemClock::new()),
        )?;
        let mut invalid: serde_json::Value = serde_json::from_slice(original)?;
        invalid["source"]["availability_delay_nanos"] = serde_json::json!(1);
        let invalid = serde_json::to_vec(&invalid)?;
        std::fs::write(&path, &invalid)?;
        std::fs::write(&detached, source_fitting_config::sign(&signer, &invalid).0)?;
        assert!(load(key.clone())?.enable(&mut station).is_err());
        assert!(station.source_configuration().is_none());

        std::fs::write(&path, original)?;
        std::fs::write(&detached, &signature)?;
        let loaded = load(key)?;
        std::fs::write(&path, &changed)?;
        loaded.enable(&mut station)?;
        assert_eq!(station.source_configuration(), Some(original.as_slice()));
        let summary = station.summary();
        assert!(!summary.warning_capability);
        assert_eq!(
            summary
                .source
                .context("source fitting owner")?
                .original_config_sha256,
            identity.to_hex()
        );

        let mut legacy = eewd::development_station::Owner::new(
            super::development_producer()?,
            std::sync::Arc::new(eew_core::SystemClock::new()),
        )?;
        ScientificJsonInput {
            configuration: path,
            signature: None,
            public_key: None,
        }
        .load(ScientificJsonKind::SourceFitting)?
        .enable(&mut legacy)?;
        assert_eq!(legacy.source_configuration(), Some(changed.as_slice()));
        Ok(())
    }
}
