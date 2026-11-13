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

use std::{
    io,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use eew_backend::{BackendService, ClientSession, Served};
use eew_protocol::{
    BuildIdentity, Limits, OpaqueId, ProducerIdentity, ProtocolTimestamp, Sha256Hex,
};
use sha2::{Digest, Sha256};

mod decision;
pub use decision::DecisionOptions;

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
#[must_use]
pub fn default_endpoint() -> String {
    if cfg!(windows) {
        r"\\.\pipe\eew-local-client".to_owned()
    } else {
        "/tmp/eew-local-client.sock".to_owned()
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
pub async fn run(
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
    development_direct_nowcast: Option<PathBuf>,
    development_source: Option<PathBuf>,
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
    let nowcast_bytes = development_direct_nowcast
        .as_deref()
        .map(load_live_consumer_config)
        .transpose()?;
    anyhow::ensure!(
        development_source.is_none() || development_live_shadow.is_some(),
        "development source requires the explicit finite live-shadow owner"
    );
    let source_bytes = development_source
        .as_deref()
        .map(load_live_consumer_config)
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
        if let Some(bytes) = &nowcast_bytes {
            station.enable_direct_nowcast(bytes)?;
        }
        if let Some(bytes) = &source_bytes {
            station.enable_source(bytes, &runtime_identity("live-source"))?;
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
    let outcome = tokio::select! {
        result = serve_clients(&mut listener, &mut service, signer) => result,
        result = tokio::signal::ctrl_c() => result.context("wait for operator stop"),
    };
    let _stop = stop.send(true);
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
    outcome
}

async fn serve_clients(
    listener: &mut Endpoint,
    service: &mut BackendService,
    signer: Option<eew_protocol::signed::DevelopmentSigner>,
) -> Result<()> {
    loop {
        let accepted = {
            let accepting = listener.accept();
            tokio::pin!(accepting);
            loop {
                tokio::select! {
                    result = &mut accepting => break result,
                    () = tokio::time::sleep(eew_backend::session::LIFECYCLE_TICK_INTERVAL), if service.execution_tick_needed() => {
                        if let Err(error) = service.drive_execution() {
                            tracing::warn!(%error, "backend execution could not advance");
                        }
                    }
                }
            }
        };
        let stream = match accepted {
            Ok(stream) => stream,
            Err(error) => {
                tracing::warn!(%error, "a client could not be accepted");
                continue;
            }
        };
        // One client at a time in this iteration. The session holds no global
        // state, so serving several is a matter of handing each a handle to the
        // service rather than a redesign (ADR-0043).
        match ClientSession::handshake_with_signer(stream, service, signer.clone()).await {
            Ok(mut session) => {
                tracing::info!(
                    client = %session.client_instance_id(),
                    "a console connected"
                );
                loop {
                    match session.serve_next(service).await {
                        Ok(Served::Finished) => {
                            tracing::info!("the console disconnected");
                            break;
                        }
                        Ok(_) => {}
                        Err(error) => {
                            // The session ends; the service does not. A console
                            // that dies must not take the backend with it.
                            tracing::warn!(%error, "the session ended");
                            break;
                        }
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "a client was refused"),
        }
    }
}

fn load_live_consumer_config(path: &std::path::Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).context("open live scientific consumer configuration")?;
    let mut bytes = Vec::new();
    file.take(eew_backend::live_station::nowcast::MAX_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() <= eew_backend::live_station::nowcast::MAX_CONFIG_BYTES,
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

fn current_binary_hash() -> Result<eew_domain::ContentHash> {
    use std::io::Read;
    const MAX_BINARY_BYTES: u64 = 268_435_456;
    let executable = std::env::current_exe().context("locate running lifecycle producer binary")?;
    let mut file = std::fs::File::open(executable)
        .context("open lifecycle producer binary")?
        .take(MAX_BINARY_BYTES + 1);
    let mut digest = Sha256::new();
    let mut count = 0_u64;
    let mut buffer = [0_u8; 65_536];
    loop {
        let read = file
            .read(&mut buffer)
            .context("read lifecycle producer binary")?;
        if read == 0 {
            break;
        }
        count += u64::try_from(read)?;
        anyhow::ensure!(
            count <= MAX_BINARY_BYTES,
            "lifecycle producer binary exceeds its hash bound"
        );
        digest.update(&buffer[..read]);
    }
    Ok(eew_domain::ContentHash::from_bytes(
        digest.finalize().into(),
    ))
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
    server: Option<tokio::net::windows::named_pipe::NamedPipeServer>,
    #[cfg(not(windows))]
    listener: tokio::net::UnixListener,
    #[cfg(not(windows))]
    path: PathBuf,
}

#[cfg(windows)]
impl Endpoint {
    fn bind(endpoint: &str) -> Result<Self> {
        use tokio::net::windows::named_pipe::ServerOptions;
        let server = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(endpoint)
            .with_context(|| format!("creating the named pipe {endpoint}"))?;
        Ok(Self {
            name: endpoint.to_owned(),
            server: Some(server),
        })
    }

    async fn accept(&mut self) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
        use tokio::net::windows::named_pipe::ServerOptions;
        // A named pipe instance *is* the connection once a client attaches, so
        // the next instance is created before this one is handed out. Creating
        // it afterwards leaves a window where a connecting client is refused.
        let current = self
            .server
            .take()
            .ok_or_else(|| io::Error::other("the endpoint has no pipe instance"))?;
        current.connect().await?;
        self.server = Some(
            ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.name)?,
        );
        Ok(current)
    }
}

#[cfg(not(windows))]
impl Endpoint {
    fn bind(endpoint: &str) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;

        let path = PathBuf::from(endpoint);
        // A socket left behind by a previous run would refuse the bind. It is
        // removed only if nothing is listening on it, so a second daemon does
        // not silently steal the first one's endpoint.
        if path.exists() && std::os::unix::net::UnixStream::connect(&path).is_err() {
            std::fs::remove_file(&path)
                .with_context(|| format!("removing the stale socket at {endpoint}"))?;
        }
        let listener = tokio::net::UnixListener::bind(&path)
            .with_context(|| format!("binding the socket at {endpoint}"))?;
        if let Err(error) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        {
            drop(listener);
            let _removed = std::fs::remove_file(&path);
            return Err(error).with_context(|| format!("restricting the socket at {endpoint}"));
        }
        Ok(Self { listener, path })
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
        let _removed = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::{LIMITS, build_commit_identity, build_service, default_endpoint, runtime_identity};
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
        let endpoint = default_endpoint();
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
}
