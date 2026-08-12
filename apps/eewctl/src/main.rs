use std::{
    env,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use eew_core::{
    ConfigValidationContext, ManualClock, RELEASE_STAGE_ID, RELEASE_STAGE_LABEL, ValidatedConfig,
    build_groundwork_runtime, find_repository_root, run_doctor, run_fixture_capture,
    run_fixture_verify,
};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use serde::Serialize;

const FIXTURE_BYTES: &[u8] = include_bytes!("../../../tests/fixtures/synthetic-transport.bin");
const FIXTURE_UTC_NANOS: i64 = 1_800_000_000_000_000_000;
const FIXTURE_MONOTONIC_NANOS: u64 = 123_456_789;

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
                provider_connections_enabled: false,
                warning_capability: false,
                qualification: "configuration validity is not scientific or operational qualification",
            };
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; configuration valid; capture directory: {}; provider connections: disabled; warning capability: none",
                    config.capture_directory().display()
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
