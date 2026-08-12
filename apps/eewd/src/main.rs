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
    ValidatedConfig, build_groundwork_runtime, find_repository_root,
};
use tracing_subscriber::{EnvFilter, layer::SubscriberExt, util::SubscriberInitExt};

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
    let current_directory = env::current_dir().context("determine current directory")?;
    let repository_root = find_repository_root(&current_directory);
    let context = ConfigValidationContext::from_process(repository_root)?;
    let config = ValidatedConfig::load(&cli.config, &context)?;
    let storage = Arc::new(FilesystemCaptureStorage::new(config.capture_directory())?);
    let pipeline = GroundworkPipeline::start(
        storage,
        config.channel_capacity(),
        config.max_payload_bytes(),
    )?;

    tracing::info!(
        component = "eewd",
        release_stage = RELEASE_STAGE_ID,
        mode = if cli.dry_run { "dry_run" } else { "idle" },
        experimental = true,
        provider_connections_enabled = false,
        warning_capability = false,
        queue_capacity = config.channel_capacity(),
        "groundwork pipeline started; no earthquake detector or warning service exists"
    );

    if !cli.dry_run {
        tokio::signal::ctrl_c()
            .await
            .context("wait for shutdown signal")?;
    }

    let health = pipeline.shutdown().await?;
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
