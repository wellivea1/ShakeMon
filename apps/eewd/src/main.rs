use std::{
    env,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
};

use anyhow::{Context, Result};
use clap::Parser;
use eew_capture::FilesystemCaptureStorage;
use eew_core::{
    ConfigValidationContext, GroundworkPipeline, RELEASE_STAGE_ID, RELEASE_STAGE_LABEL,
    SeedLinkCaptureLimit, SeedLinkCaptureRunSafety, SystemClock, ValidatedConfig,
    build_groundwork_runtime, find_repository_root, preflight_capture_run, run_seedlink_capture,
};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

mod serve;

#[derive(Debug, Parser)]
#[command(
    name = "eewd",
    version,
    about = "R0 offline-research groundwork daemon; not an earthquake warning service"
)]
struct Cli {
    /// Strict TOML configuration file.
    #[arg(long, default_value = "config/example.toml")]
    config: PathBuf,

    /// Validate, start the bounded pipeline, report health, and shut down immediately.
    #[arg(long)]
    dry_run: bool,

    /// Serve the local console backend instead of running the capture pipeline.
    ///
    /// One daemon, two jobs, chosen explicitly. `eewd` remains the project's
    /// single scientific daemon (AGENTS.md); this is the surface a console
    /// connects to, not a second service competing with it.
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
    match runtime.block_on(run(cli)) {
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

async fn run(cli: Cli) -> Result<()> {
    if cli.serve {
        let endpoint = cli.endpoint.clone().unwrap_or_else(serve::default_endpoint);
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
        )
        .await;
    }
    let current_directory = env::current_dir().context("determine current directory")?;
    let repository_root = find_repository_root(&current_directory);
    let context = ConfigValidationContext::from_process(repository_root)?;
    let config = ValidatedConfig::load(&cli.config, &context)?;
    let storage = Arc::new(FilesystemCaptureStorage::new(config.capture_directory())?);
    if config.provider().is_enabled() {
        let policy = *config
            .capture_run_policy()
            .context("enabled provider is missing mandatory finite capture-run policy")?;
        let preflight = preflight_capture_run(policy, storage.as_ref())?;
        tracing::info!(
            component = "capture_run_safety",
            available_bytes = preflight.storage.available_bytes,
            required_start_available_bytes = preflight.required_start_available_bytes,
            capacity_state = ?preflight.storage.capacity_state,
            provider_contacted = false,
            "finite capture-run storage preflight passed"
        );
    }
    let pipeline = GroundworkPipeline::start(
        storage.clone(),
        config.channel_capacity(),
        config.max_payload_bytes(),
    )?;
    let mut live_stationxml_owner =
        eewd::live_stationxml::LiveStationXmlDaemonOwner::disabled(config.channel_capacity())?;

    tracing::info!(
        component = "eewd",
        release_stage = RELEASE_STAGE_ID,
        mode = if cli.dry_run {
            "dry_run"
        } else if config.provider().is_enabled() {
            "seedlink_capture"
        } else {
            "idle"
        },
        experimental = true,
        provider_connections_enabled = config.provider().is_enabled(),
        live_stationxml_enabled = config.live_stationxml().is_enabled(),
        warning_capability = false,
        queue_capacity = config.channel_capacity(),
        "bounded experimental pipeline started; no earthquake detector or warning service exists"
    );

    let run_result = if cli.dry_run {
        Ok(())
    } else if let Some(profile) = config.provider().seedlink() {
        let policy = *config
            .capture_run_policy()
            .context("enabled provider is missing mandatory finite capture-run policy")?;
        let client = pipeline.client();
        let clock = SystemClock::new();
        let (shutdown_sender, shutdown_receiver) = tokio::sync::watch::channel(false);
        let acquisition = run_seedlink_capture(
            profile,
            &client,
            &clock,
            SeedLinkCaptureRunSafety::new(policy, storage),
            SeedLinkCaptureLimit::continuous(),
            shutdown_receiver,
            |event| {
                if let eew_core::SeedLinkCaptureEvent::Captured { capture, .. } = event {
                    match live_stationxml_owner.observe_durable_capture(capture, &clock) {
                        Ok(dispatch) => match serde_json::to_string(&dispatch) {
                            Ok(dispatch_json) => tracing::info!(
                                component = "live_stationxml_owner",
                                dispatch_json,
                                "durable capture reached the live metadata ownership boundary"
                            ),
                            Err(error) => tracing::error!(
                                component = "live_stationxml_owner",
                                error_category = "dispatch_serialization",
                                error = %error,
                                "could not serialize live metadata dispatch"
                            ),
                        },
                        Err(error) => tracing::error!(
                            component = "live_stationxml_owner",
                            error_category = "metadata_dispatch",
                            error = %error,
                            "live metadata processing is unavailable; durable capture remains retained"
                        ),
                    }
                }
                match serde_json::to_string(event) {
                    Ok(event_json) => tracing::info!(
                        component = "seedlink_capture",
                        event_json,
                        "SeedLink capture state changed"
                    ),
                    Err(error) => tracing::error!(
                        component = "seedlink_capture",
                        error_category = "event_serialization",
                        error = %error,
                        "could not serialize SeedLink capture event"
                    ),
                }
            },
        );
        tokio::pin!(acquisition);
        let result = tokio::select! {
            result = &mut acquisition => result,
            signal = tokio::signal::ctrl_c() => {
                signal.context("wait for shutdown signal")?;
                let _previous_shutdown = shutdown_sender.send_replace(true);
                acquisition.as_mut().await
            }
        };
        result
            .map(|summary| {
                tracing::info!(
                    component = "seedlink_capture",
                    captured_frames = summary.captured_frames,
                    skipped_overlaps = summary.skipped_overlaps,
                    reconnects_scheduled = summary.reconnects_scheduled,
                    termination = ?summary.termination,
                    "SeedLink acquisition stopped"
                );
            })
            .map_err(anyhow::Error::from)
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
