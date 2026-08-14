use std::{
    env,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use eew_capture::{CaptureReceipt, FilesystemCaptureStorage, verify_capture_directory};
use eew_core::{
    ConfigValidationContext, GroundworkPipeline, ManualClock, RELEASE_STAGE_ID,
    RELEASE_STAGE_LABEL, SeedLinkCaptureEvent, SeedLinkCaptureLimit, SeedLinkCaptureSummary,
    SystemClock, ValidatedConfig, build_groundwork_runtime, find_repository_root, run_doctor,
    run_fixture_capture, run_fixture_verify, run_seedlink_capture,
};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use serde::Serialize;

const FIXTURE_BYTES: &[u8] = include_bytes!("../../../tests/fixtures/synthetic-transport.bin");
const FIXTURE_UTC_NANOS: i64 = 1_800_000_000_000_000_000;
const FIXTURE_MONOTONIC_NANOS: u64 = 123_456_789;
const MAX_PROVIDER_OUTPUT_EVENTS: usize = 8_192;

#[derive(Debug, Parser)]
#[command(
    name = "eewctl",
    version,
    about = "R0 offline-research diagnostics for synthetic EEW groundwork; no warning capability"
)]
struct Cli {
    /// Emit a versioned JSON object instead of human-readable text.
    #[arg(long, global = true)]
    json: bool,

    /// Strict TOML configuration file.
    #[arg(long, global = true, default_value = "config/example.toml")]
    config: PathBuf,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Validate strict local configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Check only local prerequisites for this groundwork milestone.
    Doctor,
    /// Exercise or verify the committed synthetic capture fixture.
    Fixture {
        #[command(subcommand)]
        command: FixtureCommand,
    },
    /// Connect an explicitly permitted provider through immutable raw capture.
    Provider {
        #[command(subcommand)]
        command: ProviderCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Parse, type-check, resolve, and validate configuration.
    Validate,
}

#[derive(Debug, Subcommand)]
enum FixtureCommand {
    /// Capture the committed synthetic bytes through the bounded pipeline.
    Capture {
        /// Override capture storage; still rejected when inside the Git worktree.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Read back and verify finalized fixture captures.
    Verify {
        /// Override the capture directory to verify.
        #[arg(long)]
        capture_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ProviderCommand {
    /// Capture and read back an exact bounded number of SeedLink frames.
    Capture {
        /// Number of non-overlap frames to durably capture.
        #[arg(long, default_value_t = 1)]
        frames: u64,
    },
    /// Verify every finalized provider capture without displaying raw bytes.
    Verify {
        /// Override the capture directory to verify.
        #[arg(long)]
        capture_dir: Option<PathBuf>,
    },
}

#[derive(Serialize)]
struct ConfigValidationOutput {
    schema_version: &'static str,
    release_stage: &'static str,
    status: &'static str,
    channel_capacity: usize,
    max_payload_bytes: usize,
    capture_directory: String,
    provider_connections_enabled: bool,
    warning_capability: bool,
    qualification: &'static str,
}

#[derive(Serialize)]
struct ProviderCaptureOutput {
    schema_version: &'static str,
    release_stage: &'static str,
    provider_id: String,
    endpoint_id: String,
    summary: SeedLinkCaptureSummary,
    events: Vec<SeedLinkCaptureEvent>,
    omitted_event_count: u64,
    warning_capability: bool,
    qualification: &'static str,
}

#[derive(Serialize)]
struct ProviderVerificationOutput {
    schema_version: &'static str,
    release_stage: &'static str,
    status: &'static str,
    verified_capture_count: usize,
    captures: Vec<ProviderVerifiedCapture>,
    warning_capability: bool,
    qualification: &'static str,
}

#[derive(Serialize)]
struct ProviderVerifiedCapture {
    provider_id: String,
    endpoint_id: String,
    session_id: String,
    source_original: String,
    source_canonical: String,
    sequence: u64,
    arrival_utc_unix_nanos: i64,
    arrival_monotonic_nanos: u64,
    capture: CaptureReceipt,
    exact_payload_bytes_verified: bool,
}

#[derive(Serialize)]
struct ErrorOutput<'a> {
    schema_version: &'static str,
    release_stage: &'static str,
    status: &'static str,
    error_category: &'static str,
    message: &'a str,
    warning_capability: bool,
}

enum CommandStatus {
    Success,
    Failure,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match build_groundwork_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            return write_command_failure(&cli, &format!("build R0 async runtime: {error}"));
        }
    };
    match runtime.block_on(run(&cli)) {
        Ok(CommandStatus::Success) => ExitCode::SUCCESS,
        Ok(CommandStatus::Failure) => ExitCode::FAILURE,
        Err(error) => {
            let message = format!("{error:#}");
            write_command_failure(&cli, &message)
        }
    }
}

fn write_command_failure(cli: &Cli, message: &str) -> ExitCode {
    let write_result = if cli.json {
        write_json_to(
            io::stderr().lock(),
            &ErrorOutput {
                schema_version: "eewctl.error/1",
                release_stage: RELEASE_STAGE_ID,
                status: "error",
                error_category: "command_failed",
                message,
                warning_capability: false,
            },
        )
    } else {
        writeln!(
            io::stderr().lock(),
            "error [{RELEASE_STAGE_LABEL}]: {message}"
        )
        .map_err(anyhow::Error::from)
    };
    if write_result.is_err() {
        return ExitCode::FAILURE;
    }
    ExitCode::FAILURE
}

async fn run(cli: &Cli) -> Result<CommandStatus> {
    let current_directory = env::current_dir().context("determine current directory")?;
    let repository_root = find_repository_root(&current_directory);
    let context = ConfigValidationContext::from_process(repository_root)?;
    match &cli.command {
        Command::Config {
            command: ConfigCommand::Validate,
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let output = ConfigValidationOutput {
                schema_version: "eewctl.config.validate/1",
                release_stage: RELEASE_STAGE_ID,
                status: "ok",
                channel_capacity: config.channel_capacity(),
                max_payload_bytes: config.max_payload_bytes(),
                capture_directory: config.capture_directory().display().to_string(),
                provider_connections_enabled: config.provider().is_enabled(),
                warning_capability: false,
                qualification: "configuration validity is not scientific or operational qualification",
            };
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; configuration valid; capture directory: {}; provider connections: {}; warning capability: none",
                    config.capture_directory().display(),
                    if config.provider().is_enabled() {
                        "enabled"
                    } else {
                        "disabled"
                    }
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Doctor => {
            let config_result = ValidatedConfig::load(&cli.config, &context);
            let error_message = config_result.as_ref().err().map(ToString::to_string);
            let report = run_doctor(match config_result.as_ref() {
                Ok(config) => Ok(config),
                Err(_) => Err(error_message.unwrap_or_else(|| "configuration failed".to_owned())),
            });
            write_output(cli.json, &report, || human_doctor(&report))?;
            Ok(if report.passed() {
                CommandStatus::Success
            } else {
                CommandStatus::Failure
            })
        }
        Command::Fixture {
            command: FixtureCommand::Capture { output },
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let config = apply_override(config, output.as_deref(), &context)?;
            let clock = ManualClock::new(
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(FIXTURE_UTC_NANOS)?),
                MonotonicTimestamp::from_nanos(FIXTURE_MONOTONIC_NANOS),
            );
            let result = run_fixture_capture(&config, &clock, FIXTURE_BYTES).await?;
            write_output(cli.json, &result, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; synthetic fixture captured and byte-verified: chunk {}; no warning capability",
                    result.capture.chunk_id
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Fixture {
            command: FixtureCommand::Verify { capture_dir },
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let config = apply_override(config, capture_dir.as_deref(), &context)?;
            let result = run_fixture_verify(config.capture_directory(), FIXTURE_BYTES)?;
            write_output(cli.json, &result, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; verified {} capture(s); {} contain the exact synthetic fixture; no warning capability",
                    result.verified_capture_count, result.fixture_payload_match_count
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Provider {
            command: ProviderCommand::Capture { frames },
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let profile = config
                .provider()
                .seedlink()
                .context("provider capture requires provider.enabled = true and a validated SeedLink profile")?;
            let storage = Arc::new(FilesystemCaptureStorage::new(config.capture_directory())?);
            let pipeline = GroundworkPipeline::start(
                storage,
                config.channel_capacity(),
                config.max_payload_bytes(),
            )?;
            let client = pipeline.client();
            let limit = SeedLinkCaptureLimit::frames(*frames)?;
            let clock = SystemClock::new();
            let (shutdown_sender, shutdown_receiver) = tokio::sync::watch::channel(false);
            let mut events = Vec::new();
            let mut omitted_event_count = 0_u64;
            let capture_result = {
                let capture = run_seedlink_capture(
                    profile,
                    &client,
                    &clock,
                    limit,
                    shutdown_receiver,
                    |event| {
                        if events.len() < MAX_PROVIDER_OUTPUT_EVENTS {
                            events.push(event.clone());
                        } else {
                            omitted_event_count = omitted_event_count.saturating_add(1);
                        }
                    },
                );
                tokio::pin!(capture);
                tokio::select! {
                    result = &mut capture => result,
                    signal = tokio::signal::ctrl_c() => {
                        signal.context("wait for provider-capture shutdown signal")?;
                        let _previous_shutdown = shutdown_sender.send_replace(true);
                        capture.as_mut().await
                    }
                }
            };
            let shutdown_result = pipeline.shutdown().await;
            let summary = capture_result?;
            let _health = shutdown_result?;
            let output = ProviderCaptureOutput {
                schema_version: "eewctl.provider.capture/1",
                release_stage: RELEASE_STAGE_ID,
                provider_id: profile.provider_id().as_str().to_owned(),
                endpoint_id: profile.endpoint_id().as_str().to_owned(),
                summary,
                events,
                omitted_event_count,
                warning_capability: false,
                qualification: "experimental raw capture only; not an earthquake warning or operational qualification",
            };
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; captured and read back {} exact provider frame(s); skipped {} explicit overlap(s); warning capability: none",
                    output.summary.captured_frames, output.summary.skipped_overlaps
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Provider {
            command: ProviderCommand::Verify { capture_dir },
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let config = apply_override(config, capture_dir.as_deref(), &context)?;
            let storage = FilesystemCaptureStorage::new(config.capture_directory())?;
            let verified = verify_capture_directory(&storage)?;
            if verified.is_empty() {
                anyhow::bail!("capture directory contains no finalized provider captures");
            }
            let captures = verified
                .into_iter()
                .map(|verified| {
                    let metadata = verified.record().metadata();
                    let identity = metadata.identity();
                    ProviderVerifiedCapture {
                        provider_id: identity.provider().as_str().to_owned(),
                        endpoint_id: identity.endpoint().as_str().to_owned(),
                        session_id: identity.session().as_str().to_owned(),
                        source_original: identity.source().original().to_owned(),
                        source_canonical: identity.source().canonical().to_owned(),
                        sequence: identity.sequence().get(),
                        arrival_utc_unix_nanos: metadata.arrival_utc().utc().unix_nanos(),
                        arrival_monotonic_nanos: metadata.arrival_monotonic().nanos(),
                        capture: verified.receipt().clone(),
                        exact_payload_bytes_verified: true,
                    }
                })
                .collect::<Vec<_>>();
            let output = ProviderVerificationOutput {
                schema_version: "eewctl.provider.verify/1",
                release_stage: RELEASE_STAGE_ID,
                status: "ok",
                verified_capture_count: captures.len(),
                captures,
                warning_capability: false,
                qualification: "capture integrity evidence only; not scientific or operational qualification",
            };
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; independently verified {} exact provider capture(s); warning capability: none",
                    output.verified_capture_count
                )
            })?;
            Ok(CommandStatus::Success)
        }
    }
}

fn apply_override(
    config: ValidatedConfig,
    path: Option<&Path>,
    context: &ConfigValidationContext,
) -> Result<ValidatedConfig> {
    match path {
        Some(path) => Ok(config.with_capture_directory_override(path, context)?),
        None => Ok(config),
    }
}

fn human_doctor(report: &eew_core::DoctorReport) -> String {
    let mut output = format!(
        "{RELEASE_STAGE_LABEL}; doctor: {} (local software groundwork only; no warning capability)",
        report.status
    );
    for check in &report.checks {
        output.push_str(&format!(
            "\n- {}: {:?} — {}",
            check.name, check.status, check.detail
        ));
    }
    output
}

fn write_output<T: Serialize>(json: bool, value: &T, human: impl FnOnce() -> String) -> Result<()> {
    if json {
        write_json_to(io::stdout().lock(), value)
    } else {
        writeln!(io::stdout().lock(), "{}", human()).context("write command output")
    }
}

fn write_json_to(mut writer: impl Write, value: &impl Serialize) -> Result<()> {
    serde_json::to_writer_pretty(&mut writer, value).context("serialize JSON output")?;
    writeln!(writer).context("finish JSON output")
}
