use std::{
    env,
    io::{self, Read, Write},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};

use anyhow::{Context, Result};
use clap::Parser;
use eew_capture::FilesystemCaptureStorage;
use eew_core::{
    AcquisitionApplicationInspectionFailure, AcquisitionApplicationRestartDisposition,
    ConfigValidationContext, GroundworkPipeline, RELEASE_STAGE_ID, RELEASE_STAGE_LABEL,
    ValidatedConfig, build_groundwork_runtime, find_repository_root,
    inspect_acquisition_application_restart, prepare_capture_storage_topology,
};
use eew_protocol::signed::application_config::{DETACHED_SIGNATURE_BYTES, TrustedConfigurationKey};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

mod serve;

#[derive(Debug, Parser)]
#[command(group(clap::ArgGroup::new("regional_input").args(["recorded_regional", "development_regional"])))]
#[command(
    name = "eewd",
    version,
    about = "Experimental research daemon with bounded development capture; not an earthquake warning service"
)]
struct Cli {
    /// Strict TOML configuration file.
    #[arg(long, default_value = "config/example.toml")]
    config: PathBuf,

    /// Require a detached signature for the exact application TOML.
    #[arg(long, requires_all = ["config", "trusted_config_key"], conflicts_with_all = ["replay_regional_policy", "recorded_regional", "development_regional", "recorded_policy_file", "regional_observed_policy"])]
    config_signature: Option<PathBuf>,

    /// Independently pinned configuration Ed25519 public key in lowercase hex.
    #[arg(long, requires = "config_signature")]
    trusted_config_key: Option<String>,

    /// Validate, start the bounded pipeline, report health, and shut down immediately.
    #[arg(long)]
    dry_run: bool,

    /// Reproduce a stopped regional shadow policy from its original grids and observed service clocks.
    /// Supply result.json and its SHA-256. Prints a comparison after regenerating in temporary storage.
    #[arg(long, num_args=2, value_names=["RESULT","SHA256"], conflicts_with_all=["serve","dry_run","development_capture","development_station_processing","recorded_regional","development_regional"])]
    replay_regional_policy: Vec<String>,

    /// Inspect an original closed regional source cut at its recorded processing monotonic nanoseconds.
    /// Supply the result and independent source finalization SHA-256 pins.
    #[arg(long, num_args=4, value_names=["RESULT","RESULT_SHA256","SOURCE_FINALIZATION_SHA256","PROCESSING_NS"], conflicts_with_all=["serve","dry_run","replay_regional_policy","development_capture","development_station_processing","development_live_shadow","recorded_regional","development_regional","config_signature"])]
    inspect_regional_event_archive: Vec<String>,

    /// Select the original zero-based journal ordinal when multiple cuts share a processing clock.
    #[arg(long, requires = "inspect_regional_event_archive")]
    regional_event_archive_ordinal: Option<u64>,

    /// Write a region's default live setup (ADR-0115): fetch and pin its station
    /// metadata once, then write profiles, descriptor and rolling configuration
    /// under --live-root. One bounded HTTPS request; no waveform contact.
    #[arg(long, value_name = "REGION", requires = "live_root", conflicts_with_all = ["serve", "dry_run", "development_regional"])]
    prepare_live_region: Option<String>,

    /// The folder that holds a region's default live setup.
    #[arg(long, value_name = "DIR", requires = "prepare_live_region")]
    live_root: Option<PathBuf>,

    /// Prepare the default live feed using the installed console's saved preferences.
    #[arg(long, value_name = "SETTINGS_DIR", conflicts_with_all = ["serve", "dry_run", "prepare_live_region", "development_regional", "development_capture", "recorded_regional"])]
    prepare_installed_live: Option<PathBuf>,

    /// Run the default live feed after admitting the installed preparation and preferences again.
    #[arg(long, value_name = "SETTINGS_DIR", requires_all = ["serve", "endpoint", "site_registry", "installed_stop_file"],
        conflicts_with_all = ["prepare_live_region", "development_regional", "development_live_shadow", "regional_rolling", "regional_predecessor", "regional_policy_predecessor", "regional_observed_policy", "recorded_policy_file", "development_replay_checkpoint", "lifecycle_root", "decision_root", "development_signing_key", "config_signature"])]
    installed_live: Option<PathBuf>,

    /// A unique stop request path used by the paired desktop owner.
    #[arg(long, value_name = "PATH", requires = "serve")]
    installed_stop_file: Option<PathBuf>,

    /// Process existing verified regional SeedLink captures without provider contact.
    /// Processing clocks/order are authored; this is not continuous or latency evidence.
    #[arg(long, requires = "recorded_regional_output", conflicts_with_all = ["serve", "dry_run", "development_capture", "development_station_processing", "development_regional"])]
    recorded_regional: Option<PathBuf>,

    /// New JSONL output retaining original input provenance and native station products.
    #[arg(long, requires = "recorded_regional")]
    recorded_regional_output: Option<PathBuf>,

    /// Interpret the recorded regional input as a segmented series index.
    /// Use '-' as the input path to read index rows from standard input.
    /// Provide a new output directory for its separate journals.
    #[arg(long, requires = "recorded_regional")]
    recorded_regional_series: bool,

    /// Explicit finite regional provider run using enabled profiles and pinned metadata.
    /// Real transport clocks remain unqualified; no warning delivery or restart resume.
    #[arg(long, conflicts_with_all = ["dry_run", "development_capture", "development_station_processing", "recorded_regional"])]
    development_regional: Option<PathBuf>,

    /// Require a detached signature for the selected regional verified_source input.
    #[arg(long, requires_all = ["development_regional", "regional_working_state", "trusted_regional_source_key"])]
    regional_source_signature: Option<PathBuf>,

    /// Independently pinned regional source-fitting Ed25519 public key in lowercase hex.
    #[arg(long, requires = "regional_source_signature")]
    trusted_regional_source_key: Option<String>,

    /// Show one fixed regional station on the local console Station health panel.
    #[arg(long, num_args=2, value_names=["NETWORK","STATION"], requires_all=["serve","development_regional"],
        conflicts_with_all=["development_live_shadow","regional_checkpoint","regional_predecessor","regional_policy_predecessor","lifecycle_root","lifecycle_demo","decision_root","development_replay_checkpoint"])]
    regional_station_view: Vec<String>,

    /// Monitor every exact station assignment in the regional descriptor.
    #[arg(long, requires_all=["serve","development_regional"],
        conflicts_with_all=["regional_station_view","development_live_shadow","regional_policy_predecessor","lifecycle_root","lifecycle_demo","decision_root","development_replay_checkpoint"])]
    regional_station_monitor: bool,

    /// Run bounded station DSP on provisional regional inputs and retain its private diagnostics.
    #[arg(long, requires = "development_regional", conflicts_with_all = ["regional_checkpoint", "regional_predecessor"])]
    regional_shadow_dsp: bool,

    /// Journal independently observed motion from verified regional captures.
    #[arg(long, requires_all = ["development_regional","regional_working_state"])]
    regional_station_motion: bool,

    /// Rotate regional diagnostics into immutable data segments with this byte cap.
    #[arg(long, requires = "development_regional")]
    regional_journal_segment_bytes: Option<usize>,

    /// Retire closed superseded native metadata groups and preserve late-input
    /// frontiers across loss resets. Still finite; cold restart requires a pinned predecessor.
    #[arg(long, requires = "regional_input")]
    regional_working_state: bool,

    /// Write confirmed journal-prefix checkpoints and explicitly withhold unknown
    /// captured tails during cold recovery. Still finite and non-operational.
    #[arg(long, requires_all = ["regional_working_state", "development_regional"], conflicts_with_all = ["recorded_regional", "recorded_regional_output", "dry_run", "development_capture", "development_station_processing"])]
    regional_checkpoint: bool,

    /// Pinned finalized native regional result for cold progress recovery.
    /// Requires the original capture roots and a new run directory; no crash-tail resume.
    #[arg(long, requires_all = ["regional_working_state", "development_regional", "regional_predecessor_sha256"], conflicts_with_all = ["recorded_regional", "recorded_regional_output", "dry_run", "development_capture", "development_station_processing"])]
    regional_predecessor: Option<PathBuf>,

    /// Exact SHA-256 of the finalized predecessor result supplied above.
    #[arg(long, requires = "regional_predecessor", conflicts_with_all = ["recorded_regional", "recorded_regional_output", "dry_run", "development_capture", "development_station_processing"])]
    regional_predecessor_sha256: Option<String>,

    /// Rolling local successors for operator-declared public profiles (ADR-0116):
    /// a JSON file with the rolling root, public source terms and retained runs.
    #[arg(long, requires = "development_regional", conflicts_with_all = ["regional_predecessor", "regional_policy_predecessor", "regional_source_signature", "regional_station_view", "recorded_regional", "recorded_regional_output", "dry_run", "development_capture", "development_station_processing"])]
    regional_rolling: Option<PathBuf>,

    /// Retire the last independently published observed-policy cut in a new run.
    #[arg(long, num_args=4, value_names=["DIRECTORY","DECLARATION_SHA256","CUT","CUT_SHA256"],
        requires_all=["development_regional","regional_working_state"])]
    regional_policy_predecessor: Vec<String>,

    /// Execute one explicitly configured finite development provider capture.
    #[arg(long, conflicts_with_all = ["serve", "dry_run"])]
    development_capture: bool,

    /// Process pinned records with unselected /5 DSP and retain native products.
    /// No source, alert delivery or live-clock qualification.
    #[arg(long, requires = "development_capture")]
    development_station_processing: bool,

    /// Serve one configured finite development station capture through the local client.
    /// Host clocks and unselected products remain unqualified; no warning delivery.
    #[arg(long, requires = "serve", conflicts_with_all = ["development_capture", "development_station_processing", "dry_run", "lifecycle_root", "lifecycle_demo", "decision_root", "development_replay_checkpoint"])]
    development_live_shadow: bool,

    /// Add independent causal development-band PGA/PGV with monotonic live leases.
    #[arg(long, requires_all = ["serve", "development_live_shadow"])]
    development_station_motion: bool,

    /// Project independent live motion with an explicit bounded NowcastConfig JSON file.
    #[arg(long, requires_all = ["serve", "development_live_shadow", "development_station_motion"])]
    development_direct_nowcast: Option<PathBuf>,

    /// Require a detached direct-nowcast JSON signature with an independent key pin.
    #[arg(long, requires_all = ["development_direct_nowcast", "trusted_direct_nowcast_key"])]
    direct_nowcast_signature: Option<PathBuf>,

    /// Independently pinned direct-nowcast Ed25519 public key in lowercase hex.
    #[arg(long, requires = "direct_nowcast_signature")]
    trusted_direct_nowcast_key: Option<String>,
    /// Associate original unselected live picks using an explicit SystemSourceConfig JSON file.
    #[arg(long, requires_all = ["serve", "development_live_shadow"])]
    development_source: Option<PathBuf>,

    /// Require a detached source-fitting JSON signature with an independent key pin.
    #[arg(long, requires_all = ["development_source", "trusted_source_key"])]
    source_signature: Option<PathBuf>,

    /// Independently pinned source-fitting Ed25519 public key in lowercase hex.
    #[arg(long, requires = "source_signature")]
    trusted_source_key: Option<String>,

    /// Serve the local console backend. Optional development live shadow attaches
    /// finite station processing to this same background daemon.
    #[arg(long)]
    serve: bool,

    /// Local endpoint to serve on. Platform default when unset.
    #[arg(long)]
    endpoint: Option<String>,

    /// Identity this backend instance reports to clients.
    ///
    /// A client that reconnects and finds a different instance identity knows
    /// the backend restarted, and asks for a fresh snapshot rather than
    /// continuing against state that no longer exists.
    #[arg(long)]
    service_instance_id: Option<String>,

    /// Explicit private monitored-site registry file for `--serve`.
    ///
    /// When omitted, only session-only sites are admitted. The path is never
    /// included in exported diagnostics.
    #[arg(long, requires = "serve")]
    site_registry: Option<PathBuf>,
    /// Explicit private lifecycle registration/ledger root for the offline backend.
    /// Does not enable association, source solutions or warnings.
    #[arg(long, requires = "serve")]
    lifecycle_root: Option<PathBuf>,
    /// Retained predecessor roots in oldest-to-newest order for a continued journal.
    #[arg(long, requires = "lifecycle_root")]
    lifecycle_predecessor_root: Vec<PathBuf>,
    /// Create one authored synthetic bookkeeping record in a new lifecycle root.
    /// Its two-second lease expires independently of console connections.
    #[arg(
        long,
        requires = "lifecycle_root",
        conflicts_with = "lifecycle_predecessor_root"
    )]
    lifecycle_demo: bool,
    /// PKCS#8 Ed25519 development key; signed local messages only, no delivery authority.
    #[arg(long, requires = "serve")]
    development_signing_key: Option<PathBuf>,
    /// Relay pinned recorded-regional policy files over signed local IPC. Repeat
    /// for each segment in order, then its finalization file and original hash.
    #[arg(long, num_args=2,value_names=["PATH","SHA256"],action=clap::ArgAction::Append,
        requires_all=["serve","development_signing_key"],conflicts_with_all=["dry_run","development_live_shadow","development_capture","development_regional","recorded_regional","site_registry","lifecycle_root","decision_root","development_replay_checkpoint","lifecycle_demo"])]
    recorded_policy_file: Vec<String>,
    /// Follow a private regional policy directory over signed local IPC.
    /// Pin the exact SHA-256 of that directory's declaration.json.
    #[arg(long="regional-policy", visible_alias="regional-observed-policy", num_args=2, value_names=["DIRECTORY","DECLARATION_SHA256"],
        requires_all=["serve","development_signing_key"],conflicts_with_all=["dry_run","development_live_shadow","development_capture","development_regional","recorded_regional","site_registry","lifecycle_root","decision_root","development_replay_checkpoint","lifecycle_demo","recorded_policy_file"])]
    regional_observed_policy: Vec<String>,
    /// Serve the recovered terminal cut for the pinned predecessor policy.
    #[arg(long, num_args=2, value_names=["SUCCESSOR_DIRECTORY","RECOVERY_SHA256"],
        requires="regional_observed_policy")]
    regional_policy_retirement: Vec<String>,
    /// Private development replay checkpoint; requires explicit persistent sites.
    #[arg(long, requires_all = ["serve", "site_registry"], conflicts_with_all = ["lifecycle_root", "decision_root"])]
    development_replay_checkpoint: Option<PathBuf>,
    #[command(flatten)]
    decisions: serve::DecisionOptions,
}

fn main() -> ExitCode {
    if let Err(error) = initialize_tracing() {
        let _write_outcome = writeln!(
            io::stderr(),
            "eewd startup failure [{RELEASE_STAGE_LABEL}]: unable to initialize structured tracing: {error:#}"
        );
        return ExitCode::FAILURE;
    }
    let cli = Cli::parse();
    if let Some(settings) = &cli.prepare_installed_live {
        return eewd::live_region::prepare_installed(settings).into();
    }
    let runtime = match build_groundwork_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(
                component = "eewd",
                release_stage = RELEASE_STAGE_ID,
                error_category = "runtime_initialization",
                error = %error,
                "could not build R0 async runtime"
            );
            return ExitCode::FAILURE;
        }
    };
    let development = cli.development_capture
        || cli.development_live_shadow
        || cli.development_regional.is_some()
        || cli.installed_live.is_some()
        || !cli.regional_observed_policy.is_empty();
    let outcome = runtime.block_on(run(cli));
    if development {
        runtime.shutdown_timeout(eew_core::DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT);
    }
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(
                component = "eewd",
                release_stage = RELEASE_STAGE_ID,
                error_category = "process_failure",
                error = %format_args!("{error:#}"),
                "experimental groundwork daemon failed"
            );
            ExitCode::FAILURE
        }
    }
}

fn initialize_tracing() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::registry()
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_target(false)
                .with_current_span(false),
        )
        .try_init()
        .context("initialize structured tracing")
}

fn validate_served_regional_recovery(cli: &Cli) -> Result<()> {
    if cli.serve && (cli.regional_checkpoint || cli.regional_predecessor.is_some()) {
        anyhow::ensure!(
            cli.regional_station_monitor,
            "serving regional recovery requires --regional-station-monitor"
        );
        // Rolling runs start only from a finalized predecessor result, never
        // from a served checkpoint prefix, so they may keep the rotating
        // compact journal that 44 live stations need (ADR-0115).
        anyhow::ensure!(
            cli.regional_journal_segment_bytes.is_none()
                || (cli.regional_rolling.is_some() && cli.regional_predecessor.is_none()),
            "serving regional recovery requires a plain regional journal"
        );
    }
    Ok(())
}

async fn run(mut cli: Cli) -> Result<()> {
    let _installed_owner = if let Some(settings) = &cli.installed_live {
        let (owner, descriptor, rolling) = eewd::live_region::open_installed(settings)?;
        cli.development_regional = Some(descriptor);
        cli.regional_rolling = Some(rolling);
        cli.regional_station_monitor = true;
        cli.regional_working_state = true;
        cli.regional_station_motion = true;
        cli.regional_checkpoint = true;
        cli.regional_journal_segment_bytes = Some(eewd::live_region::JOURNAL_SEGMENT_BYTES);
        Some(owner)
    } else {
        None
    };
    validate_served_regional_recovery(&cli)?;
    anyhow::ensure!(
        cli.config_signature.is_none() || !cli.serve || cli.development_live_shadow,
        "--config-signature requires an application TOML consumer; ordinary --serve uses its own defaults"
    );
    if let (Some(region), Some(root)) = (&cli.prepare_live_region, &cli.live_root) {
        let region = eewd::live_region::region(region)
            .with_context(|| format!("no default live setup for region {region}"))?;
        let ntp = eew_core::NtpClock::new();
        let _snap = ntp
            .sync_once(
                eew_core::DEFAULT_NTP_SERVERS,
                eew_core::DEFAULT_QUERY_TIMEOUT,
            )
            .await;
        let now = eew_core::Clock::now(&ntp)?.utc.utc().unix_nanos();
        let prepared = eewd::live_region::prepare(region, root, now)?;
        writeln!(
            io::stdout().lock(),
            "{}",
            serde_json::json!({"descriptor": prepared.descriptor, "rolling": prepared.rolling,
                "stations": prepared.stations, "skipped": prepared.skipped})
        )?;
        return Ok(());
    }
    if let [result, result_pin, terminal_pin, processing_ns] =
        cli.inspect_regional_event_archive.as_slice()
    {
        let cut = eewd::development_regional::inspect_regional_event_archive(
            std::path::Path::new(result),
            eew_domain::ContentHash::from_hex(result_pin)?,
            eew_domain::ContentHash::from_hex(terminal_pin)?,
            eew_domain::MonotonicTimestamp::from_nanos(
                processing_ns
                    .parse()
                    .context("processing monotonic nanoseconds")?,
            ),
            cli.regional_event_archive_ordinal,
        )?;
        writeln!(io::stdout().lock(), "{}", serde_json::to_string(&cut)?)?;
        return Ok(());
    }
    if let [result, expected] = cli.replay_regional_policy.as_slice() {
        let summary = eewd::development_regional::replay_observed_policy(
            std::path::Path::new(result),
            eew_domain::ContentHash::from_hex(expected)?,
        )
        .await?;
        writeln!(io::stdout().lock(), "{}", serde_json::to_string(&summary)?)?;
        return Ok(());
    }
    if let Some(path) = &cli.development_regional {
        let current_directory = env::current_dir().context("determine current directory")?;
        let context =
            ConfigValidationContext::from_process(find_repository_root(&current_directory))?;
        let options = eewd::development_regional::RegionalRunOptions {
            working_retirement: cli.regional_working_state,
            checkpoint: cli.regional_checkpoint,
            shadow_dsp: cli.regional_shadow_dsp,
            station_motion: cli.regional_station_motion,
            journal_segment_bytes: cli.regional_journal_segment_bytes,
            response_designs: eewd::development_regional::ResponseDesigns::default(),
            rolling_carryover: eewd::development_regional::RollingCarryover::default(),
            predecessor: cli
                .regional_predecessor
                .as_ref()
                .map(|result| {
                    Ok::<_, anyhow::Error>(eewd::development_regional::PredecessorInput {
                        result: result.clone(),
                        sha256: cli
                            .regional_predecessor_sha256
                            .clone()
                            .context("regional predecessor SHA-256 required")?,
                    })
                })
                .transpose()?,
        };
        let producer = serve::development_producer()?;
        let observed_policy_predecessor =
            serve::policy_predecessor(&cli.regional_policy_predecessor, &producer).await?;
        let source_signature = cli
            .regional_source_signature
            .map(|path| -> Result<_> {
                let key = cli
                    .trusted_regional_source_key
                    .as_deref()
                    .context("regional source signature requires its pinned public key")?;
                let trusted_key =
                    eew_protocol::signed::source_fitting_config::TrustedSourceFittingKey::from_hex(
                        key,
                    )?;
                Ok(eewd::development_regional::SourceSignature { path, trusted_key })
            })
            .transpose()?;
        let admission = eewd::development_regional::RegionalRunAdmission {
            observed_policy_predecessor,
            source_signature,
            ..Default::default()
        };
        if cli.serve
            && let Some(rolling_path) = &cli.regional_rolling
        {
            anyhow::ensure!(
                cli.regional_station_monitor,
                "serving rolling regional runs requires --regional-station-monitor"
            );
            let endpoint = cli.endpoint.map_or_else(serve::default_endpoint, Ok)?;
            return serve::run_rolling_regional_monitor(
                path.clone(),
                context,
                producer,
                rolling_options(&options),
                read_rolling(rolling_path)?,
                endpoint,
                cli.service_instance_id,
                cli.site_registry,
                cli.development_signing_key,
                cli.installed_stop_file,
            )
            .await;
        }
        if cli.serve {
            let station = match cli.regional_station_view.as_slice() {
                [network, station] => Some(eew_ingest::SeedLinkStationKey::new(network, station)?),
                [] if cli.regional_station_monitor => None,
                _ => anyhow::bail!(
                    "serving a regional run requires --regional-station-view NETWORK STATION or --regional-station-monitor"
                ),
            };
            let endpoint = cli.endpoint.map_or_else(serve::default_endpoint, Ok)?;
            return serve::run_regional_station_view(
                path.clone(),
                context,
                producer,
                options,
                admission,
                station,
                endpoint,
                cli.service_instance_id,
                cli.site_registry,
                cli.development_signing_key,
            )
            .await;
        }
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let interrupt = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                stop.send_replace(true);
            }
        });
        let ntp = Arc::new(eew_core::NtpClock::new());
        let ntp_refresh =
            if eewd::development_regional::descriptor_uses_only_loopback_endpoints(path) {
                tokio::spawn(async {})
            } else {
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
                        uncertainty_ms = snap.uncertainty_nanos.unwrap_or(0) / 1_000_000,
                        "NTP clock synchronized for regional development run"
                    );
                } else {
                    tracing::warn!(
                        reason = snap.failure_reason.as_deref().unwrap_or("unreachable"),
                        "NTP clock sync unavailable; falling back to host system clock"
                    );
                }
                ntp.spawn_refresh(eew_core::DEFAULT_REFRESH_INTERVAL, shutdown.clone())
            };
        let clock: Arc<dyn eew_core::Clock> = ntp;
        if let Some(rolling_path) = &cli.regional_rolling {
            let rolling = read_rolling(rolling_path)?;
            let summary = eewd::development_regional::run_rolling(
                path,
                &context,
                producer,
                clock,
                shutdown,
                rolling_options(&options),
                &rolling,
            )
            .await;
            interrupt.abort();
            ntp_refresh.abort();
            drop(ntp_refresh.await);
            writeln!(
                io::stdout().lock(),
                "{}",
                serde_json::to_string_pretty(&summary?)?
            )?;
            return Ok(());
        }
        let result = eewd::development_regional::run_with_admission(
            path, &context, producer, clock, shutdown, options, admission,
        )
        .await;
        interrupt.abort();
        ntp_refresh.abort();
        drop(ntp_refresh.await);
        let summary = result?;
        writeln!(
            io::stdout().lock(),
            "{}",
            serde_json::to_string_pretty(&summary)?
        )?;
        anyhow::ensure!(
            summary["status"] == "stopped",
            "regional development run failed; retained result records the limits and outcome"
        );
        return Ok(());
    }
    if let Some(path) = &cli.recorded_regional {
        let output = cli
            .recorded_regional_output
            .as_ref()
            .context("recorded regional output is required")?;
        let producer = serve::development_producer()?;
        let summary = if cli.recorded_regional_series && path.as_os_str() == "-" {
            eewd::recorded_regional::run_series_from_reader(io::stdin().lock(), output, producer)?
        } else if cli.recorded_regional_series {
            eewd::recorded_regional::run_series(path, output, producer)?
        } else {
            eewd::recorded_regional::run_selected(
                path,
                output,
                producer,
                cli.regional_working_state,
            )?
        };
        writeln!(
            io::stdout().lock(),
            "{}",
            serde_json::to_string_pretty(&summary)?
        )?;
        return Ok(());
    }
    if cli.serve {
        if !cli.recorded_policy_file.is_empty() || !cli.regional_observed_policy.is_empty() {
            let endpoint = match cli.endpoint {
                Some(endpoint) => endpoint,
                None => serve::default_endpoint()?,
            };
            let key = cli
                .development_signing_key
                .as_deref()
                .context("signed regional policy requires a development key")?;
            if !cli.regional_observed_policy.is_empty() {
                return serve::run_regional_policy(
                    &cli.regional_observed_policy,
                    &cli.regional_policy_retirement,
                    &endpoint,
                    key,
                    cli.service_instance_id.as_deref(),
                )
                .await;
            }
            return serve::run_recorded_policy(
                &cli.recorded_policy_file,
                &endpoint,
                key,
                cli.service_instance_id.as_deref(),
            )
            .await;
        }
        let live_config = if cli.development_live_shadow {
            let current_directory = env::current_dir().context("determine current directory")?;
            let context =
                ConfigValidationContext::from_process(find_repository_root(&current_directory))?;
            let config = load_application_config(&cli, &context)?;
            anyhow::ensure!(
                config.development_capture().is_some() && config.live_stationxml().is_enabled(),
                "development live shadow requires a finite development capture and enabled development StationXML"
            );
            Some(config)
        } else {
            None
        };
        let endpoint = match cli.endpoint.clone() {
            Some(endpoint) => endpoint,
            None => serve::default_endpoint().context("determine local endpoint")?,
        };
        tracing::info!(
            component = "eewd",
            release_stage = RELEASE_STAGE_ID,
            %endpoint,
            "serving the local console backend"
        );
        return serve::run(
            endpoint,
            cli.service_instance_id.clone(),
            cli.site_registry.clone(),
            cli.lifecycle_root.clone(),
            cli.lifecycle_predecessor_root.clone(),
            cli.lifecycle_demo,
            cli.decisions,
            cli.development_signing_key,
            cli.development_replay_checkpoint,
            live_config,
            cli.development_station_motion,
            cli.development_direct_nowcast
                .map(|configuration| serve::ScientificJsonInput {
                    configuration,
                    signature: cli.direct_nowcast_signature,
                    public_key: cli.trusted_direct_nowcast_key,
                }),
            cli.development_source
                .map(|configuration| serve::ScientificJsonInput {
                    configuration,
                    signature: cli.source_signature,
                    public_key: cli.trusted_source_key,
                }),
            cli.installed_stop_file,
        )
        .await;
    }
    let current_directory = env::current_dir().context("determine current directory")?;
    let repository_root = find_repository_root(&current_directory);
    let context = ConfigValidationContext::from_process(repository_root)?;
    let config = load_application_config(&cli, &context)?;
    if cli.development_capture {
        let (stop, receiver) = tokio::sync::watch::channel(false);
        let signal = tokio::spawn(async move {
            let _signal = tokio::signal::ctrl_c().await;
            let _stop = stop.send(true);
        });
        let producer = cli
            .development_station_processing
            .then(serve::development_producer)
            .transpose()?;
        let result = eewd::development_capture::run_with_station_processing(
            &config,
            Arc::new(eew_core::SystemClock::new()),
            receiver,
            producer,
        )
        .await;
        signal.abort();
        let result = result?;
        writeln!(
            io::stdout().lock(),
            "{}",
            serde_json::to_string_pretty(&result)?
        )?;
        anyhow::ensure!(
            result.capture.failure_category.is_none(),
            "development capture failed: {:?}",
            result.capture.failure_category
        );
        anyhow::ensure!(
            result
                .metadata
                .as_ref()
                .is_none_or(|metadata| metadata.failure_category.is_none()),
            "development metadata did not finalize cleanly; inspect metadata-result.json"
        );
        anyhow::ensure!(
            result
                .station_processing
                .as_ref()
                .is_none_or(|s| s.failure_category.is_none()),
            "development station processing failed; inspect station-processing-result.json"
        );
        return Ok(());
    }
    if config.development_capture().is_some() {
        anyhow::ensure!(
            cli.dry_run,
            "development capture requires --development-capture; no provider was contacted"
        );
        tracing::info!(
            component = "development_capture",
            configured = config.provider_execution_ready(),
            provider_contacted = false,
            "development configuration validated without storage mutation or provider contact"
        );
        return Ok(());
    }
    if prepare_schema_three_boundary(&config, cli.dry_run)? {
        return Ok(());
    }
    let storage = Arc::new(FilesystemCaptureStorage::new(config.capture_directory())?);
    let pipeline = GroundworkPipeline::start(
        storage.clone(),
        config.channel_capacity(),
        config.max_payload_bytes(),
    )?;
    let live_stationxml_owner =
        eewd::live_stationxml::LiveStationXmlDaemonOwner::disabled(config.channel_capacity())?;

    tracing::info!(
        component = "eewd",
        release_stage = RELEASE_STAGE_ID,
        mode = if cli.dry_run { "dry_run" } else { "idle" },
        experimental = true,
        provider_profile_configured = config.provider().is_enabled(),
        provider_connections_enabled = config.provider_execution_ready(),
        live_stationxml_enabled = config.live_stationxml().is_enabled(),
        warning_capability = false,
        queue_capacity = config.channel_capacity(),
        "bounded experimental pipeline started; no earthquake detector or warning service exists"
    );

    let run_result = if cli.dry_run {
        Ok(())
    } else {
        tokio::signal::ctrl_c()
            .await
            .context("wait for shutdown signal")
    };

    let live_stationxml_shutdown = live_stationxml_owner.shutdown().await;
    let shutdown_result = pipeline.shutdown().await;
    run_result?;
    let live_stationxml_summary = live_stationxml_shutdown?;
    tracing::info!(
        component = "live_stationxml_owner",
        mode = ?live_stationxml_summary.mode,
        durable_captures_observed = live_stationxml_summary.durable_captures_observed,
        normalized_records = live_stationxml_summary.normalized_records,
        metadata_pins_unavailable = live_stationxml_summary.metadata_pins_unavailable,
        provider_contact_enabled = false,
        warning_capability = false,
        "live metadata ownership shut down cleanly"
    );
    let health = shutdown_result?;
    tracing::info!(
        component = "eewd",
        release_stage = RELEASE_STAGE_ID,
        status = ?health.status,
        accepted_records = health.accepted_records,
        captured_records = health.captured_records,
        failed_records = health.failed_records,
        warning_capability = false,
        "groundwork pipeline shut down cleanly"
    );
    Ok(())
}

fn load_application_config(
    cli: &Cli,
    context: &ConfigValidationContext,
) -> Result<ValidatedConfig> {
    let Some(signature_path) = &cli.config_signature else {
        return Ok(ValidatedConfig::load(&cli.config, context)?);
    };
    let key = TrustedConfigurationKey::from_hex(
        cli.trusted_config_key
            .as_deref()
            .context("signed application TOML requires an independently pinned key")?,
    )?;
    let signature = read_detached_signature(signature_path, DETACHED_SIGNATURE_BYTES)?;
    let original = ValidatedConfig::read_toml_bytes(&cli.config)?;
    let configuration_sha256 = key.verify(&original, &signature)?;
    let config = ValidatedConfig::from_toml_bytes(&original, context)
        .context("validate authenticated application TOML")?;
    tracing::info!(
        component = "eewd",
        %configuration_sha256,
        signer_sha256 = %key.identity(),
        "authenticated and validated application TOML"
    );
    Ok(config)
}

fn read_detached_signature(path: &std::path::Path, maximum: usize) -> Result<Vec<u8>> {
    let mut signature = Vec::new();
    std::fs::File::open(path)
        .context("open detached configuration signature")?
        .take(u64::try_from(maximum)? + 1)
        .read_to_end(&mut signature)
        .context("read bounded detached configuration signature")?;
    Ok(signature)
}

fn prepare_schema_three_boundary(config: &ValidatedConfig, dry_run: bool) -> Result<bool> {
    let Some(reserved) = config.reserved_multi_inflight() else {
        return Ok(false);
    };
    let inspection = inspect_acquisition_application_restart(reserved);
    let preparable = matches!(
        inspection.failure,
        Some(AcquisitionApplicationInspectionFailure::TopologyMissing)
            | Some(AcquisitionApplicationInspectionFailure::EmptyTopology)
    );
    if preparable {
        let topology = prepare_capture_storage_topology(reserved.storage_topology())?;
        tracing::info!(
            component = "capture_storage_topology",
            schema_version = topology.schema_version(),
            disposition = ?topology.disposition(),
            restart_disposition = ?inspection.disposition,
            restart_failure = ?inspection.failure,
            provider_profile_configured = config.provider().is_enabled(),
            provider_connections_enabled = config.provider_execution_ready(),
            provider_contacted = topology.provider_contacted(),
            complete_exposure = topology.complete_exposure(),
            "schema-3 empty storage topology is prepared"
        );
    } else {
        tracing::info!(
            component = "acquisition_application_restart_inspection",
            schema_version = inspection.schema_version,
            disposition = ?inspection.disposition,
            failure = ?inspection.failure,
            mutation_performed = inspection.mutation_performed,
            provider_contacted = inspection.provider_contacted,
            "schema-3 existing application state was inspected"
        );
        if inspection.disposition != AcquisitionApplicationRestartDisposition::CleanFinalizedRun {
            anyhow::bail!(
                "schema-3 application restart disposition is {:?} with failure {:?}; eewd refuses mutation or guessed recovery, and no provider was contacted",
                inspection.disposition,
                inspection.failure
            );
        }
    }
    if !dry_run {
        anyhow::bail!(
            "schema-3 reserved_multi_inflight has Package-D injected application finalization and inspect-only restart ownership, but eewd was given no injected local transport or StationXML consumer; registered-live/provider transport remains locked behind the separate Package-E activation gates, and no provider was contacted"
        );
    }
    Ok(true)
}

/// A bounded read of the operator's rolling configuration (ADR-0116).
fn read_rolling(path: &std::path::Path) -> Result<eewd::development_regional::RollingConfig> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("read rolling configuration {}", path.display()))?;
    anyhow::ensure!(
        bytes.len() <= 64 * 1024,
        "rolling configuration is too large"
    );
    serde_json::from_slice(&bytes).context("rolling configuration")
}

const fn rolling_options(
    options: &eewd::development_regional::RegionalRunOptions,
) -> eewd::development_regional::RollingRunOptions {
    eewd::development_regional::RollingRunOptions {
        working_retirement: options.working_retirement,
        checkpoint: options.checkpoint,
        shadow_dsp: options.shadow_dsp,
        station_motion: options.station_motion,
        journal_segment_bytes: options.journal_segment_bytes,
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn working_retirement_requires_an_explicit_regional_consumer() {
        assert!(Cli::try_parse_from(["eewd", "--regional-working-state"]).is_err());
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--development-regional",
                "private.json",
                "--regional-working-state"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--recorded-regional",
                "private.json",
                "--recorded-regional-output",
                "new.jsonl",
                "--regional-working-state"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["eewd", "--development-capture", "--regional-working-state"])
                .is_err()
        );
    }

    #[test]
    fn regional_provider_mode_is_explicit_and_excludes_other_daemon_modes() {
        let base = ["eewd", "--development-regional", "private.json"];
        assert!(Cli::try_parse_from(base).is_ok());
        for flag in [
            "--dry-run",
            "--development-capture",
            "--development-station-processing",
            "--recorded-regional-series",
        ] {
            assert!(
                Cli::try_parse_from(base.into_iter().chain([flag])).is_err(),
                "regional provider mode accepted {flag}"
            );
        }
        assert!(
            Cli::try_parse_from(base.into_iter().chain([
                "--recorded-regional",
                "recorded.json",
                "--recorded-regional-output",
                "out.jsonl"
            ]))
            .is_err()
        );
    }

    #[test]
    fn regional_journal_segments_require_a_provider_run() {
        let option = ["--regional-journal-segment-bytes", "8192"];
        assert!(Cli::try_parse_from(["eewd"].into_iter().chain(option)).is_err());
        let provider = ["eewd", "--development-regional", "private.json"];
        assert!(Cli::try_parse_from(provider.into_iter().chain(option)).is_ok());
        assert!(
            Cli::try_parse_from(
                provider
                    .into_iter()
                    .chain(option)
                    .chain(["--regional-working-state", "--regional-checkpoint"])
            )
            .is_ok()
        );
    }

    #[test]
    fn recorded_regional_requires_a_new_output_and_excludes_provider_modes() {
        assert!(Cli::try_parse_from(["eewd", "--recorded-regional", "private.json"]).is_err());
        assert!(Cli::try_parse_from(["eewd", "--recorded-regional-output", "new.jsonl"]).is_err());
        assert!(Cli::try_parse_from(["eewd", "--recorded-regional-series"]).is_err());
        let base = [
            "eewd",
            "--recorded-regional",
            "private.json",
            "--recorded-regional-output",
            "new.jsonl",
        ];
        assert!(Cli::try_parse_from(base).is_ok());
        assert!(
            Cli::try_parse_from(base.into_iter().chain(["--recorded-regional-series"])).is_ok()
        );
        for flag in [
            "--serve",
            "--development-capture",
            "--development-station-processing",
            "--dry-run",
        ] {
            assert!(Cli::try_parse_from(base.into_iter().chain([flag])).is_err());
        }
    }

    #[test]
    fn regional_station_view_requires_both_the_local_service_and_regional_owner() {
        let view = ["--regional-station-view", "XF", "REG01"];
        assert!(Cli::try_parse_from(["eewd", "--serve"].into_iter().chain(view)).is_err());
        let regional = ["eewd", "--development-regional", "private.json"];
        assert!(Cli::try_parse_from(regional.into_iter().chain(view)).is_err());
        assert!(Cli::try_parse_from(regional.into_iter().chain(["--serve"]).chain(view)).is_ok());
        assert!(
            Cli::try_parse_from(
                regional
                    .into_iter()
                    .chain(["--serve", "--development-live-shadow"])
                    .chain(view)
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn regional_local_service_requires_an_explicit_station_scope() -> Result<()> {
        let cli =
            Cli::try_parse_from(["eewd", "--development-regional", "private.json", "--serve"])?;
        let error = run(cli)
            .await
            .expect_err("the local regional service requires a station selector");
        assert!(
            error.to_string().contains(
                "requires --regional-station-view NETWORK STATION or --regional-station-monitor"
            ),
            "{error:#}"
        );
        Ok(())
    }

    #[test]
    fn regional_station_monitor_requires_explicit_regional_service_and_excludes_fixed_view() {
        let flag = "--regional-station-monitor";
        let regional = ["eewd", "--development-regional", "private.json"];
        assert!(Cli::try_parse_from(["eewd", "--serve", flag]).is_err());
        assert!(Cli::try_parse_from(regional.into_iter().chain([flag])).is_err());
        assert!(Cli::try_parse_from(regional.into_iter().chain(["--serve", flag])).is_ok());
        assert!(
            Cli::try_parse_from(regional.into_iter().chain([
                "--serve",
                flag,
                "--regional-station-view",
                "XF",
                "REG01"
            ]))
            .is_err()
        );
    }

    #[test]
    fn development_station_processing_requires_explicit_capture() {
        assert!(Cli::try_parse_from(["eewd", "--development-station-processing"]).is_err());
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--development-capture",
                "--development-station-processing"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--serve",
                "--development-capture",
                "--development-station-processing"
            ])
            .is_err()
        );
    }

    #[test]
    fn development_live_shadow_requires_serve_and_excludes_replay_authorities() {
        assert!(Cli::try_parse_from(["eewd", "--development-live-shadow"]).is_err());
        assert!(Cli::try_parse_from(["eewd", "--serve", "--development-live-shadow"]).is_ok());
        for flag in [
            "--development-capture",
            "--development-station-processing",
            "--dry-run",
        ] {
            assert!(
                Cli::try_parse_from(["eewd", "--serve", "--development-live-shadow", flag])
                    .is_err()
            );
        }
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--serve",
                "--development-live-shadow",
                "--lifecycle-root",
                "private-ledger"
            ])
            .is_err()
        );
        assert!(
            !Cli::try_parse_from(["eewd", "--serve"])
                .expect("default serve")
                .development_live_shadow
        );
    }

    #[test]
    fn live_motion_requires_the_explicit_live_station_consumer() {
        assert!(Cli::try_parse_from(["eewd", "--development-station-motion"]).is_err());
        assert!(Cli::try_parse_from(["eewd", "--serve", "--development-station-motion"]).is_err());
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--serve",
                "--development-live-shadow",
                "--development-station-motion"
            ])
            .is_ok()
        );
    }

    #[test]
    fn live_nowcast_requires_explicit_live_motion_and_a_configuration() {
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--serve",
                "--development-live-shadow",
                "--development-direct-nowcast",
                "grid.json"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--serve",
                "--development-station-motion",
                "--development-direct-nowcast",
                "grid.json"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--serve",
                "--development-live-shadow",
                "--development-station-motion",
                "--development-direct-nowcast",
                "grid.json"
            ])
            .is_ok()
        );
    }

    #[test]
    fn direct_nowcast_signature_requires_a_key_and_the_enabled_consumer() {
        let mode = [
            "eewd",
            "--serve",
            "--development-live-shadow",
            "--development-station-motion",
        ];
        let nowcast = ["--development-direct-nowcast", "grid.json"];
        let signature = ["--direct-nowcast-signature", "grid.sig"];
        let key = ["--trusted-direct-nowcast-key", "authored-key"];
        assert!(Cli::try_parse_from([mode.as_slice(), &signature, &key].concat()).is_err());
        assert!(Cli::try_parse_from([mode.as_slice(), &nowcast, &signature].concat()).is_err());
        assert!(Cli::try_parse_from([mode.as_slice(), &nowcast, &key].concat()).is_err());
        assert!(
            Cli::try_parse_from([mode.as_slice(), &nowcast, &signature, &key].concat()).is_ok()
        );
    }

    #[test]
    fn live_source_requires_explicit_finite_live_shadow_and_configuration() {
        assert!(Cli::try_parse_from(["eewd", "--development-source", "source.json"]).is_err());
        assert!(
            Cli::try_parse_from(["eewd", "--serve", "--development-source", "source.json"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--serve",
                "--development-live-shadow",
                "--development-source",
                "source.json"
            ])
            .is_ok()
        );
    }

    #[test]
    fn source_signature_requires_its_own_key_and_the_enabled_source_consumer() {
        let mode = ["eewd", "--serve", "--development-live-shadow"];
        let source = ["--development-source", "source.json"];
        let signature = ["--source-signature", "source.sig"];
        let key = ["--trusted-source-key", "authored-key"];
        assert!(Cli::try_parse_from([mode.as_slice(), &signature, &key].concat()).is_err());
        assert!(Cli::try_parse_from([mode.as_slice(), &source, &signature].concat()).is_err());
        assert!(Cli::try_parse_from([mode.as_slice(), &source, &key].concat()).is_err());
        assert!(Cli::try_parse_from([mode.as_slice(), &source, &signature, &key].concat()).is_ok());
    }

    #[test]
    fn replay_reconstruction_requires_private_sites_and_separates_host_ledgers() {
        let base = [
            "eewd",
            "--serve",
            "--site-registry",
            "private-sites.json",
            "--development-replay-checkpoint",
            "private-replay.json",
        ];
        assert!(Cli::try_parse_from(base).is_ok());
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--serve",
                "--development-replay-checkpoint",
                "private-replay.json"
            ])
            .is_err()
        );
        for flag in ["--lifecycle-root", "--decision-root"] {
            let mut arguments = base.to_vec();
            arguments.extend([flag, "private-ledger"]);
            assert!(
                Cli::try_parse_from(arguments.clone()).is_err(),
                "{arguments:?}"
            );
        }
    }

    #[test]
    fn decision_flags_require_the_offline_server_and_explicit_root() {
        for arguments in [
            vec!["eewd", "--serve", "--decision-predecessor-root", "old"],
            vec![
                "eewd",
                "--serve",
                "--decision-root",
                "new",
                "--decision-demo",
                "--decision-predecessor-root",
                "old",
            ],
            vec!["eewd", "--decision-root", "private"],
            vec!["eewd", "--serve", "--decision-demo"],
            vec!["eewd", "--development-capture", "--decision-demo"],
            vec!["eewd", "--dry-run", "--decision-demo"],
            vec!["eewd", "--serve", "--dry-run", "--decision-root", "private"],
            vec![
                "eewd",
                "--development-capture",
                "--decision-root",
                "private",
            ],
        ] {
            assert!(
                Cli::try_parse_from(arguments.clone()).is_err(),
                "{arguments:?}"
            );
        }
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--serve",
                "--decision-root",
                "private",
                "--decision-demo"
            ])
            .is_ok()
        );
    }

    #[test]
    fn regional_checkpoint_requires_the_actual_working_provider_consumer() {
        for arguments in [
            vec!["eewd", "--regional-checkpoint"],
            vec![
                "eewd",
                "--regional-checkpoint",
                "--development-regional",
                "input.json",
            ],
            vec![
                "eewd",
                "--regional-checkpoint",
                "--regional-working-state",
                "--recorded-regional",
                "input.json",
                "--recorded-regional-output",
                "output.jsonl",
            ],
        ] {
            assert!(Cli::try_parse_from(arguments).is_err());
        }
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--regional-checkpoint",
                "--regional-working-state",
                "--development-regional",
                "input.json"
            ])
            .is_ok()
        );
    }

    #[test]
    fn regional_recovery_serving_requires_the_explicit_monitor_and_plain_journal() -> Result<()> {
        let base = [
            "eewd",
            "--serve",
            "--development-regional",
            "regional.json",
            "--regional-working-state",
        ];
        let hash = "a".repeat(64);
        for recovery in [
            vec!["--regional-checkpoint"],
            vec![
                "--regional-predecessor",
                "old/result.json",
                "--regional-predecessor-sha256",
                &hash,
            ],
            vec![
                "--regional-checkpoint",
                "--regional-predecessor",
                "old/result.json",
                "--regional-predecessor-sha256",
                &hash,
            ],
        ] {
            let unscoped = Cli::try_parse_from(base.into_iter().chain(recovery.iter().copied()))?;
            let refusal = validate_served_regional_recovery(&unscoped)
                .err()
                .ok_or_else(|| anyhow::anyhow!("unscoped regional recovery was admitted"))?;
            assert!(
                refusal
                    .to_string()
                    .contains("requires --regional-station-monitor")
            );
            assert!(
                Cli::try_parse_from(base.into_iter().chain(recovery.iter().copied()).chain([
                    "--regional-station-view",
                    "XF",
                    "REG01"
                ]))
                .is_err()
            );
            let monitor = Cli::try_parse_from(
                base.into_iter()
                    .chain(recovery.iter().copied())
                    .chain(["--regional-station-monitor"]),
            )?;
            validate_served_regional_recovery(&monitor)?;
            let segmented = Cli::try_parse_from(base.into_iter().chain(recovery).chain([
                "--regional-station-monitor",
                "--regional-journal-segment-bytes",
                "65536",
            ]))?;
            let refusal = validate_served_regional_recovery(&segmented)
                .err()
                .ok_or_else(|| anyhow::anyhow!("segmented served recovery was admitted"))?;
            assert!(
                refusal
                    .to_string()
                    .contains("requires a plain regional journal")
            );
        }
        Ok(())
    }

    #[test]
    fn only_served_rolling_runs_may_segment_a_checkpointed_journal() -> anyhow::Result<()> {
        let rolling = Cli::try_parse_from([
            "eewd",
            "--serve",
            "--development-regional",
            "private.json",
            "--regional-rolling",
            "rolling.json",
            "--regional-station-monitor",
            "--regional-working-state",
            "--regional-checkpoint",
            "--regional-journal-segment-bytes",
            "8388608",
        ])?;
        validate_served_regional_recovery(&rolling)?;
        let single = Cli::try_parse_from([
            "eewd",
            "--serve",
            "--development-regional",
            "private.json",
            "--regional-station-monitor",
            "--regional-working-state",
            "--regional-checkpoint",
            "--regional-journal-segment-bytes",
            "8388608",
        ])?;
        assert!(validate_served_regional_recovery(&single).is_err());
        Ok(())
    }

    #[test]
    fn regional_predecessor_requires_provider_working_mode_and_explicit_pin() {
        let hash = "a".repeat(64);
        for arguments in [
            vec!["eewd", "--regional-predecessor", "old/result.json"],
            vec!["eewd", "--regional-predecessor-sha256", hash.as_str()],
            vec![
                "eewd",
                "--development-regional",
                "input.json",
                "--regional-predecessor",
                "old/result.json",
                "--regional-predecessor-sha256",
                hash.as_str(),
            ],
            vec![
                "eewd",
                "--recorded-regional",
                "input.json",
                "--recorded-regional-output",
                "out.jsonl",
                "--regional-working-state",
                "--regional-predecessor",
                "old/result.json",
                "--regional-predecessor-sha256",
                hash.as_str(),
            ],
        ] {
            assert!(Cli::try_parse_from(arguments).is_err());
        }
        assert!(
            Cli::try_parse_from([
                "eewd",
                "--development-regional",
                "input.json",
                "--regional-working-state",
                "--regional-predecessor",
                "old/result.json",
                "--regional-predecessor-sha256",
                hash.as_str()
            ])
            .is_ok()
        );
    }

    #[test]
    fn schema_three_dry_run_prepares_topology_and_non_dry_run_requires_injected_transport()
    -> Result<()> {
        let temporary = TempDir::new()?;
        let context = ConfigValidationContext::new(None, temporary.path().join("platform"));
        let config = ValidatedConfig::from_toml_bytes(
            include_bytes!("../../../config/reserved_multi_inflight.example.toml"),
            &context,
        )?;
        assert!(prepare_schema_three_boundary(&config, true)?);
        let plan = config
            .reserved_multi_inflight()
            .context("missing schema-3 contract")?
            .storage_topology();
        assert!(plan.raw_capture_root().is_dir());
        assert!(plan.capture_run_ledger_root().is_dir());
        assert!(plan.acquisition_exposure_root().is_dir());
        assert!(plan.application_diagnostics_root().is_dir());
        let error = prepare_schema_three_boundary(&config, false)
            .expect_err("non-dry execution without an injected transport must fail closed");
        assert!(error.to_string().contains("no injected local transport"));
        assert!(error.to_string().contains("no provider was contacted"));
        Ok(())
    }
}
