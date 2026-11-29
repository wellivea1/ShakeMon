use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use eew_backend::lifecycle::BackendLifecycle;
use eew_capture::{
    CaptureReceipt, FilesystemCaptureStorage, VerifiedCapture, verify_capture_directory,
    verify_capture_directory_bounded,
};
use eew_core::{
    AcquisitionApplicationInspectionFailure, AcquisitionApplicationRestartDisposition,
    CanonicalOrientationAnalyzer, CanonicalOrientationComponentWindowSummary,
    CanonicalOrientationConfig, CanonicalOrientationStatistics, CausalPassbandAnalyzer,
    CausalPassbandComponentWindowSummary, CausalPassbandConfig, CausalPassbandStatistics,
    CausalResamplingAnalyzer, CausalResamplingComponentWindowSummary, CausalResamplingConfig,
    CausalResamplingStatistics, CausalResponseCorrectionAnalyzer,
    CausalResponseCorrectionComponentWindowSummary, CausalResponseCorrectionStatistics,
    ComponentAssembler, ComponentAssemblyConfig, ComponentAssemblyStatistics,
    ComponentCoherenceAnalyzer, ComponentCoherenceConfig, ComponentCoherenceStatistics,
    ComponentCoherenceWindowSummary, ComponentInputObservation, ConfigValidationContext,
    HealthAssessedComponentWindowSummary, ManualClock, PhysicalSummary, RELEASE_STAGE_ID,
    RELEASE_STAGE_LABEL, ReplayAction, ReplayLimits, ReplayMode, ReplayOptions, ReplayResult,
    ReplaySchedule, ReplaySession, StationHealthRegistration,
    StationProviderHealthAggregationAnalyzer, StationProviderHealthAggregationConfig,
    StationProviderHealthAggregationSnapshot, StationProviderHealthAggregationStatistics,
    ValidatedConfig, WaveformHealthAnalyzer, WaveformHealthConfig, WaveformHealthStatistics,
    WaveformNormalizationSummary, build_groundwork_runtime, find_repository_root,
    inspect_acquisition_application_restart, normalize_verified_seedlink_capture,
    plan_capture_replay, prepare_capture_storage_topology, read_replay_fault_plan_file, run_doctor,
    run_fixture_capture, run_fixture_verify, verify_canonical_input_ledger_file_against_capture,
    write_canonical_input_ledger_file,
};
use eew_domain::{
    ContentHash, EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp,
    TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    SeedLinkProtocol, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

const FIXTURE_BYTES: &[u8] = include_bytes!("../../../tests/fixtures/synthetic-transport.bin");
const FIXTURE_UTC_NANOS: i64 = 1_800_000_000_000_000_000;
const FIXTURE_MONOTONIC_NANOS: u64 = 123_456_789;

mod agency_event;
mod capture_grant;
mod decision_content;
mod decision_events;
mod development_signing;
mod globalquake_input;
mod provider_support;
mod shadow_receiver;
mod warning_opportunity;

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
    /// Create a new private Ed25519 development key and emit only its public pin.
    DevelopmentSigningKey {
        #[arg(long)]
        output: PathBuf,
    },
    /// Publish a signed profile registration for one predeclared loopback capture grant.
    DevelopmentCaptureGrant {
        #[arg(long)]
        descriptor: PathBuf,
        #[arg(long)]
        connection: String,
        #[arg(long)]
        ordinal: usize,
        #[arg(long, required = true)]
        profile: Vec<PathBuf>,
        #[arg(long)]
        signing_key: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Inspect stopped decision storage from independently retained anchors.
    Decision {
        #[command(subcommand)]
        command: DecisionCommand,
    },
    /// Inspect or explicitly continue stopped lifecycle storage from retained anchors.
    Lifecycle {
        #[command(subcommand)]
        command: LifecycleCommand,
    },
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
    /// Inspect provider captures; new provider contact remains activation-gate locked.
    Provider {
        #[command(subcommand)]
        command: ProviderCommand,
    },
    /// Join one verified capture to an exact StationXML epoch and typed units.
    Waveform {
        #[command(subcommand)]
        command: WaveformCommand,
    },
    /// Replay verified immutable captures into a canonical input ledger.
    Replay {
        #[command(subcommand)]
        command: ReplayCommand,
    },
}

#[derive(Debug, Subcommand)]
enum LifecycleCommand {
    /// Verify recorded state without clock recovery, acknowledgement or writes.
    Inspect {
        #[command(flatten)]
        source: LifecycleSource,
    },
    /// Seal a verified stopped journal and preserve its exact state in a successor.
    Continue {
        #[command(flatten)]
        source: LifecycleSource,
        /// New root, or the exact registered destination of an interrupted handoff.
        #[arg(long)]
        destination: PathBuf,
        /// Caller-declared software identity for the successor genesis.
        #[arg(long)]
        software_sha256: String,
        /// Caller-declared configuration identity for the successor genesis.
        #[arg(long)]
        configuration_sha256: String,
    },
}

#[derive(Debug, Subcommand)]
enum DecisionCommand {
    /// Receive authenticated experimental decision cuts over a platform-local connection.
    ReceiveShadow(shadow_receiver::Options),
    /// Bind all retained decision event references to anchored retained event revisions.
    VerifyEvents {
        #[command(flatten)]
        source: DecisionSource,
        #[command(flatten)]
        events: decision_events::EventSource,
        #[arg(long, default_value_t = 4096)]
        max_unique_event_refs: usize,
        /// Cooperative deadline for binding after both chains have been replayed.
        #[arg(long, default_value_t = 60000)]
        deadline_millis: u64,
        /// Bound the complete JSON result before any output is written.
        #[arg(long, default_value_t = 16777216, value_parser = clap::value_parser!(u64).range(4096..=67108864))]
        max_output_bytes: u64,
    },
    /// Seal a verified stopped journal and preserve its exact state in a successor.
    Continue {
        #[command(flatten)]
        source: DecisionSource,
        /// New root, or the exact registered destination of an interrupted handoff.
        #[arg(long)]
        destination: PathBuf,
        /// Caller-declared software identity for the successor genesis.
        #[arg(long)]
        software_sha256: String,
        /// Caller-declared configuration identity for the successor genesis.
        #[arg(long)]
        configuration_sha256: String,
    },
    /// Verify recorded decisions without clock recovery, acknowledgement or writes.
    Inspect {
        #[command(flatten)]
        source: DecisionSource,
        /// Optional independent event/site timing case for this acknowledged snapshot.
        #[arg(long, requires = "warning_review_sha256")]
        warning_review: Option<PathBuf>,
        /// SHA-256 of the exact warning opportunity case bytes.
        #[arg(long, requires = "warning_review")]
        warning_review_sha256: Option<String>,
    },
    /// Verify declared raw-SHA-256 artifact bytes for all retained decision history.
    VerifyContent {
        #[command(flatten)]
        source: DecisionSource,
        /// Existing local directory of `<lowercase SHA256>.bin` artifact files.
        #[arg(long)]
        artifact_root: PathBuf,
        /// Bound distinct content hashes plus logical target/event references.
        #[arg(long, default_value_t = 16384)]
        max_unique_references: usize,
        #[arg(long, default_value_t = 134217728)]
        max_object_bytes: u64,
        #[arg(long, default_value_t = 536870912)]
        max_total_content_bytes: u64,
        /// Cooperative local-read deadline; does not cancel blocking filesystem I/O.
        #[arg(long, default_value_t = 60000)]
        deadline_millis: u64,
    },
}
#[derive(Debug, clap::Args)]
struct DecisionSource {
    #[arg(long)]
    root: PathBuf,
    /// Registration hash retained outside the inspected root.
    #[arg(long)]
    registration_sha256: String,
    /// Sequence of an independently retained acknowledged head.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    acknowledged_sequence: u64,
    /// Commit hash of that independently retained acknowledged head.
    #[arg(long)]
    acknowledged_commit_sha256: String,
    /// Retained decision predecessor roots, repeated oldest-to-newest (at most seven).
    #[arg(long)]
    predecessor_root: Vec<PathBuf>,
}

#[derive(Debug, clap::Args)]
struct LifecycleSource {
    #[arg(long)]
    root: PathBuf,
    /// Registration hash retained outside the inspected root.
    #[arg(long)]
    registration_sha256: String,
    /// Sequence of an acknowledged head retained outside the inspected root.
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    acknowledged_sequence: u64,
    /// Commit hash of that independently retained acknowledged head.
    #[arg(long)]
    acknowledged_commit_sha256: String,
    /// Retained predecessor roots, repeated in oldest-to-newest order (at most seven).
    #[arg(long)]
    predecessor_root: Vec<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Parse, type-check, resolve, and validate configuration.
    Validate,
    /// Sign the exact valid application TOML with a local development key.
    Sign {
        #[arg(long)]
        signing_key: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Sign valid live direct-nowcast JSON with a local development key.
    SignDirectNowcast {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        signing_key: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Sign valid live source-fitting JSON with a local development key.
    SignSourceFitting {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        signing_key: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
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
    /// Run an enabled development profile; older provider modes remain unavailable.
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
    /// Classify one schema-3 application run without mutation or provider contact.
    Inspect,
    /// Inspect per-stream admission from a finalized finite development run.
    Support {
        #[arg(long)]
        run_directory: PathBuf,
    },
    /// Inspect retrospective agency origin revisions in a retained USGS ComCat GeoJSON detail.
    AgencyEvent {
        /// Original USGS FDSN event GeoJSON detail file.
        #[arg(long)]
        comcat_detail: PathBuf,
        /// Local discovery receipt with the original file hash and retrieval provenance.
        #[arg(long)]
        discovery_receipt: PathBuf,
        /// Optional original station list from a specific ShakeMap product in the detail.
        #[arg(long)]
        shakemap_stationlist: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum WaveformCommand {
    /// Normalize one already verified SeedLink capture without displaying samples.
    Normalize {
        /// Override the configured immutable capture directory.
        #[arg(long)]
        capture_dir: Option<PathBuf>,
        /// Exact capture record ID; required when the directory contains more than one record.
        #[arg(long)]
        record_id: Option<String>,
        /// SeedLink framing version used by the exact captured bytes.
        #[arg(long, value_enum)]
        seedlink_protocol: SeedLinkProtocolCli,
        /// Exact StationXML 1.1 or 1.2 snapshot file.
        #[arg(long)]
        stationxml: PathBuf,
        /// Explicit versioned StationXML admission conventions.
        #[arg(long, value_enum, default_value_t = StationXmlAdmissionCli::LegacyV2)]
        stationxml_admission: StationXmlAdmissionCli,
        /// Provider identity for this metadata retrieval.
        #[arg(long)]
        metadata_provider_id: String,
        /// Endpoint identity for this metadata retrieval.
        #[arg(long)]
        metadata_endpoint_id: String,
        /// Transport/retrieval session identity for this metadata snapshot.
        #[arg(long)]
        metadata_session_id: String,
        /// Authoritative UTC retrieval time as Unix nanoseconds.
        #[arg(long)]
        metadata_retrieved_utc_nanos: i64,
        /// Exact HTTPS URL from which this metadata snapshot was obtained.
        #[arg(long)]
        metadata_source_url: String,
    },
    /// Assemble all verified captures into bounded component/continuity windows.
    Assemble {
        /// Override the configured immutable capture directory.
        #[arg(long)]
        capture_dir: Option<PathBuf>,
        /// SeedLink framing version used by every exact captured frame.
        #[arg(long, value_enum)]
        seedlink_protocol: SeedLinkProtocolCli,
        /// Exact StationXML 1.1 or 1.2 snapshot file covering every input record.
        #[arg(long)]
        stationxml: PathBuf,
        /// Explicit versioned StationXML admission conventions.
        #[arg(long, value_enum, default_value_t = StationXmlAdmissionCli::LegacyV2)]
        stationxml_admission: StationXmlAdmissionCli,
        /// Provider identity for this metadata retrieval.
        #[arg(long)]
        metadata_provider_id: String,
        /// Endpoint identity for this metadata retrieval.
        #[arg(long)]
        metadata_endpoint_id: String,
        /// Transport/retrieval session identity for this metadata snapshot.
        #[arg(long)]
        metadata_session_id: String,
        /// Authoritative UTC retrieval time as Unix nanoseconds.
        #[arg(long)]
        metadata_retrieved_utc_nanos: i64,
        /// Exact HTTPS URL from which this metadata snapshot was obtained.
        #[arg(long)]
        metadata_source_url: String,
        /// Maximum causal component wait in milliseconds.
        #[arg(long, default_value_t = 250)]
        reorder_window_millis: u64,
        /// Maximum verified captures accepted by this bounded run.
        #[arg(long, default_value_t = 10_000)]
        max_records: usize,
        /// Maximum capture-arrival UTC span in seconds.
        #[arg(long, default_value_t = 3_600)]
        max_span_seconds: u64,
        /// Maximum normalized records retained pending a component deadline.
        #[arg(long, default_value_t = 4_096)]
        max_pending_records: usize,
        /// Maximum component windows retained pending their deadlines.
        #[arg(long, default_value_t = 4_096)]
        max_pending_windows: usize,
        /// Maximum one normalized record may fan out across.
        #[arg(long, default_value_t = 64)]
        max_windows_per_record: usize,
        /// Explicit high-pass cutoff in hertz; requires both other filter options.
        #[arg(
            long,
            requires_all = ["filter_low_pass_hz", "filter_warmup_millis"]
        )]
        filter_high_pass_hz: Option<f64>,
        /// Explicit low-pass cutoff in hertz; requires both other filter options.
        #[arg(
            long,
            requires_all = ["filter_high_pass_hz", "filter_warmup_millis"]
        )]
        filter_low_pass_hz: Option<f64>,
        /// Explicit post-reset filter warmup in milliseconds; requires both cutoffs.
        #[arg(
            long,
            requires_all = ["filter_high_pass_hz", "filter_low_pass_hz"]
        )]
        filter_warmup_millis: Option<u64>,
        /// Apply the registered narrow causal response correction as a distinct product.
        #[arg(
            long,
            requires_all = [
                "filter_high_pass_hz",
                "filter_low_pass_hz",
                "filter_warmup_millis"
            ]
        )]
        correct_response: bool,
        /// Causally downsample corrected values at this exact integer-Hz station-local rate.
        #[arg(long, requires = "correct_response")]
        resample_hz: Option<u32>,
        /// Transform a complete supported resampled triad to metadata-derived Z(up)/N/E.
        #[arg(long, requires = "resample_hz")]
        orient_zne: bool,
        /// Observe centered zero-lag canonical component correlations without changing weights.
        #[arg(long, requires = "orient_zne")]
        component_coherence: bool,
        /// Aggregate explicit station/provider health paths without inferring causes or weights.
        #[arg(long, requires = "component_coherence")]
        aggregate_health: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ReplayCommand {
    /// Inspect archived GlobalQuake station routing for a SHA-256-pinned historical session.
    #[command(name = "globalquake-input")]
    GlobalQuakeInput {
        /// Local historical replay descriptor.
        #[arg(long)]
        session: PathBuf,
    },
    /// Execute a verified capture replay and optionally persist its canonical ledger.
    Run {
        /// Override the configured capture directory.
        #[arg(long)]
        capture_dir: Option<PathBuf>,
        /// Pacing mode. Step mode requires one Enter keypress per decision.
        #[arg(long, value_enum, default_value_t = ReplayCliMode::Accelerated)]
        mode: ReplayCliMode,
        /// Integer divisor for captured timing in accelerated mode.
        #[arg(long, default_value_t = 1_000)]
        speedup: u32,
        /// Maximum verified records admitted into this replay.
        #[arg(long, default_value_t = 10_000)]
        max_records: usize,
        /// Maximum captured UTC span admitted, in whole seconds.
        #[arg(long, default_value_t = 3_600)]
        max_span_seconds: u64,
        /// Strict registered deterministic fault-plan JSON.
        #[arg(long)]
        fault_plan: Option<PathBuf>,
        /// Atomically write compact canonical ledger JSON without replacing a file.
        #[arg(long)]
        ledger_output: Option<PathBuf>,
    },
    /// Regenerate a persisted ledger from immutable captures and require exact bytes.
    Verify {
        /// Compact canonical ledger JSON written by replay run.
        #[arg(long)]
        ledger: PathBuf,
        /// Override the configured immutable capture directory.
        #[arg(long)]
        capture_dir: Option<PathBuf>,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ReplayCliMode {
    OriginalTime,
    Accelerated,
    Step,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum SeedLinkProtocolCli {
    V3,
    V4,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum StationXmlAdmissionCli {
    LegacyV2,
    ProviderV3,
    ProviderV4,
    ProviderV5,
    #[value(name = "provider-ascii-latin1-v6")]
    ProviderAsciiLatin1V6,
}

impl From<StationXmlAdmissionCli> for eew_ingest::StationXmlAdmissionProfile {
    fn from(value: StationXmlAdmissionCli) -> Self {
        match value {
            StationXmlAdmissionCli::LegacyV2 => Self::LegacyV2,
            StationXmlAdmissionCli::ProviderV3 => Self::ProviderV3,
            StationXmlAdmissionCli::ProviderV4 => Self::ProviderV4,
            StationXmlAdmissionCli::ProviderV5 => Self::ProviderV5,
            StationXmlAdmissionCli::ProviderAsciiLatin1V6 => Self::ProviderAsciiLatin1V6,
        }
    }
}

impl From<SeedLinkProtocolCli> for SeedLinkProtocol {
    fn from(value: SeedLinkProtocolCli) -> Self {
        match value {
            SeedLinkProtocolCli::V3 => Self::V3,
            SeedLinkProtocolCli::V4 => Self::V4,
        }
    }
}

#[derive(Serialize)]
struct ConfigValidationOutput {
    schema_version: &'static str,
    configuration_schema_version: u16,
    release_stage: &'static str,
    status: &'static str,
    channel_capacity: usize,
    max_payload_bytes: usize,
    capture_directory: String,
    capture_integration_mode: &'static str,
    ledger_parent_directory: Option<String>,
    provider_profile_configured: bool,
    provider_connections_enabled: bool,
    finite_capture_run_policy_configured: bool,
    live_stationxml_enabled: bool,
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
struct WaveformNormalizationOutput {
    schema_version: &'static str,
    release_stage: &'static str,
    status: &'static str,
    normalization: WaveformNormalizationSummary,
    raw_samples_displayed: bool,
    warning_capability: bool,
    qualification: &'static str,
}

#[derive(Serialize)]
struct ComponentAssemblyOutput {
    schema_version: &'static str,
    release_stage: &'static str,
    status: &'static str,
    processing_clock_identity: &'static str,
    processing_clock_origin_utc: UtcTimestamp,
    assembler_config: ComponentAssemblyConfig,
    health_config: WaveformHealthConfig,
    filter_config: Option<CausalPassbandConfig>,
    response_correction_requested: bool,
    resampling_config: Option<CausalResamplingConfig>,
    orientation_config: Option<CanonicalOrientationConfig>,
    coherence_config: Option<ComponentCoherenceConfig>,
    health_aggregation_config: Option<StationProviderHealthAggregationConfig>,
    health_aggregation_registry_source: Option<&'static str>,
    health_aggregation_shared_dependencies_declared: bool,
    input_observations: Vec<ComponentInputObservation>,
    windows: Vec<HealthAssessedComponentWindowSummary>,
    filtered_windows: Vec<CausalPassbandComponentWindowSummary>,
    corrected_windows: Vec<CausalResponseCorrectionComponentWindowSummary>,
    resampled_windows: Vec<CausalResamplingComponentWindowSummary>,
    oriented_windows: Vec<CanonicalOrientationComponentWindowSummary>,
    coherence_windows: Vec<ComponentCoherenceWindowSummary>,
    health_aggregation_snapshot: Option<StationProviderHealthAggregationSnapshot>,
    statistics: ComponentAssemblyStatistics,
    health_statistics: WaveformHealthStatistics,
    filter_statistics: Option<CausalPassbandStatistics>,
    correction_statistics: Option<CausalResponseCorrectionStatistics>,
    resampling_statistics: Option<CausalResamplingStatistics>,
    orientation_statistics: Option<CanonicalOrientationStatistics>,
    coherence_statistics: Option<ComponentCoherenceStatistics>,
    health_aggregation_statistics: Option<StationProviderHealthAggregationStatistics>,
    raw_samples_displayed: bool,
    derived_sample_values_displayed: bool,
    all_records_response_removed: bool,
    all_resampled_records_response_removed: bool,
    all_resampled_records_on_declared_target_grid: bool,
    all_orientation_windows_available: bool,
    all_orientation_windows_have_valid_samples: bool,
    all_coherence_windows_available: bool,
    all_registered_health_paths_current: bool,
    warning_capability: bool,
    qualification: &'static str,
}

#[derive(Serialize)]
struct ReplayExecutionOutput {
    schema_version: &'static str,
    release_stage: &'static str,
    delivered_records: u64,
    delivered_payload_bytes: u64,
    dropped_decisions: u64,
    ledger_output: Option<String>,
    replay: ReplayResult,
    warning_capability: bool,
    qualification: &'static str,
}

#[derive(Serialize)]
struct ReplayLedgerVerificationOutput {
    schema_version: &'static str,
    release_stage: &'static str,
    status: &'static str,
    ledger_sha256: String,
    canonical_ledger_size_bytes: u64,
    replay_id: String,
    input_record_count: u64,
    decision_count: u64,
    fault_plan_sha256: Option<String>,
    mode: ReplayMode,
    exact_capture_replay_verified: bool,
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
    let outcome = runtime.block_on(run(&cli));
    if matches!(
        cli.command,
        Command::Provider {
            command: ProviderCommand::Capture { .. }
        }
    ) {
        runtime.shutdown_timeout(eew_core::DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT);
    }
    match outcome {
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
        Command::DevelopmentSigningKey { output } => development_signing::run(cli.json, output),
        Command::DevelopmentCaptureGrant {
            descriptor,
            connection,
            ordinal,
            profile,
            signing_key,
            output,
        } => capture_grant::run(
            cli.json,
            descriptor,
            connection,
            *ordinal,
            profile,
            signing_key,
            output,
        ),
        Command::Decision {
            command: DecisionCommand::ReceiveShadow(options),
        } => {
            let summary = shadow_receiver::run(options).await?;
            write_output(cli.json, &summary, || {
                format!(
                    "{} authenticated state updates across {} sessions",
                    summary["state_updates"], summary["sessions"]
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Decision {
            command:
                DecisionCommand::VerifyEvents {
                    source,
                    events,
                    max_unique_event_refs,
                    deadline_millis,
                    max_output_bytes,
                },
        } => decision_events::run(
            cli.json,
            source,
            events,
            eew_core::DecisionEventBindingLimits::new(*max_unique_event_refs, *deadline_millis)?,
            *max_output_bytes,
        ),
        Command::Decision {
            command:
                DecisionCommand::VerifyContent {
                    source,
                    artifact_root,
                    max_unique_references,
                    max_object_bytes,
                    max_total_content_bytes,
                    deadline_millis,
                },
        } => decision_content::run(
            cli.json,
            source,
            artifact_root,
            eew_core::DecisionReferenceContentLimits::new(
                *max_unique_references,
                *max_object_bytes,
                *max_total_content_bytes,
                *deadline_millis,
            )?,
        ),
        Command::Decision {
            command:
                DecisionCommand::Inspect {
                    source,
                    warning_review,
                    warning_review_sha256,
                },
        } => {
            let anchor = eew_core::DecisionLifecycleLedgerHead {
                sequence: source.acknowledged_sequence,
                commit_sha256: ContentHash::from_hex(&source.acknowledged_commit_sha256)?,
            };
            let snapshot = eew_backend::decision::BackendDecision::read_snapshot_with_predecessors(
                &source.root,
                ContentHash::from_hex(&source.registration_sha256)?,
                anchor,
                &source.predecessor_root,
            )?;
            let owner = snapshot.ledger().owner();
            let checkpoint = owner.checkpoint_bytes()?;
            let records = owner.records().collect::<Vec<_>>();
            let mut output = serde_json::json!({
                "schema_version": if snapshot.ledger().generation() > 0 || snapshot.ledger().closed_for_continuation() { "eewctl.decision-snapshot/2" } else { "eewctl.decision-snapshot/1" },
                "release_stage": RELEASE_STAGE_ID,
                "status": "verified_recorded_state",
                "registration_sha256": snapshot.registration_sha256(),
                "authority_sha256": owner.authority_sha256(),
                "evidence_class": owner.evidence_class(),
                "supplied_acknowledged_anchor": anchor,
                "acknowledged_head": snapshot.acknowledged_head(),
                "verified_head": snapshot.ledger().head(),
                "has_unacknowledged_tail": snapshot.has_unacknowledged_tail(),
                "checkpoint_sha256": ContentHash::from_bytes(Sha256::digest(&checkpoint).into()),
                "stored_ledger_bytes": snapshot.ledger().stored_bytes(),
                "uncommitted_temporaries": snapshot.ledger().uncommitted_temporaries(),
                "records_as_recorded": records,
                "clock_recovery_applied": false,
                "current_leases_evaluated": false,
                "policy_references_verified": false,
                "scientific_policy_available": false,
                "read_only": true,
                "warning_capability": false,
                "protective_action_capability": false,
                "qualification": "verified recorded state; no current lease, reference-content, adoption or power-loss qualification",
            });
            if snapshot.ledger().generation() > 0 || snapshot.ledger().closed_for_continuation() {
                output["generation"] = snapshot.ledger().generation().into();
                output["closed_for_continuation"] =
                    snapshot.ledger().closed_for_continuation().into();
                output["successor_head"] =
                    serde_json::to_value(snapshot.ledger().successor_head())?;
                output["successor_registration_sha256"] =
                    serde_json::to_value(snapshot.ledger().successor_registration_sha256())?;
            }
            let warning_review_text =
                if let (Some(path), Some(pin)) = (warning_review, warning_review_sha256) {
                    let (report, verdict) = warning_opportunity::inspect(path, pin, &snapshot)?;
                    output["warning_opportunity"] = report;
                    Some(verdict)
                } else {
                    None
                };
            write_output(cli.json, &output, || {
                let mut summary = format!(
                    "{RELEASE_STAGE_LABEL}; decision recorded head {}; acknowledged head {}; {} recorded decisions; unacknowledged tail: {}; current leases unevaluated",
                    snapshot.ledger().head().sequence,
                    snapshot.acknowledged_head().sequence,
                    records.len(),
                    snapshot.has_unacknowledged_tail(),
                );
                if let Some(verdict) = warning_review_text {
                    summary.push_str(". ");
                    summary.push_str(verdict);
                }
                summary
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Decision {
            command:
                DecisionCommand::Continue {
                    source,
                    destination,
                    software_sha256,
                    configuration_sha256,
                },
        } => {
            let anchor = eew_core::DecisionLifecycleLedgerHead {
                sequence: source.acknowledged_sequence,
                commit_sha256: ContentHash::from_hex(&source.acknowledged_commit_sha256)?,
            };
            let producer = eew_core::DecisionLifecycleProducer {
                software_sha256: ContentHash::from_hex(software_sha256)?,
                configuration_sha256: ContentHash::from_hex(configuration_sha256)?,
            };
            let snapshot = eew_backend::decision::BackendDecision::continue_registered(
                &source.root,
                ContentHash::from_hex(&source.registration_sha256)?,
                anchor,
                &source.predecessor_root,
                destination,
                producer,
            )?;
            let output = serde_json::json!({
                "schema_version": "eewctl.decision-continuation/1",
                "release_stage": RELEASE_STAGE_ID,
                "status": "verified_continuation",
                "registration_sha256": snapshot.registration_sha256(),
                "authority_sha256": snapshot.ledger().owner().authority_sha256(),
                "evidence_class": snapshot.ledger().owner().evidence_class(),
                "caller_declared_producer": producer,
                "source_registration_sha256": ContentHash::from_hex(&source.registration_sha256)?,
                "source_acknowledged_anchor": anchor,
                "acknowledged_head": snapshot.acknowledged_head(),
                "verified_head": snapshot.ledger().head(),
                "has_unacknowledged_tail": snapshot.has_unacknowledged_tail(),
                "generation": snapshot.ledger().generation(),
                "checkpoint_sha256": ContentHash::from_bytes(Sha256::digest(snapshot.ledger().owner().checkpoint_bytes()?).into()),
                "source_closed_for_continuation": true,
                "records_as_recorded": snapshot.ledger().owner().records().collect::<Vec<_>>(),
                "clock_recovery_applied": false,
                "current_leases_evaluated": false,
                "read_only": false,
                "warning_capability": false,
                "protective_action_capability": false,
                "scientific_policy_available": false,
                "qualification": "retain successor registration/head anchors independently; writer startup requires the retained predecessor chain and clock recovery; no power-loss qualification",
            });
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; verified decision continuation generation {}; successor registration {}; acknowledged head {}:{}; retain these anchors independently; recorded leases unevaluated",
                    snapshot.ledger().generation(),
                    snapshot.registration_sha256().to_hex(),
                    snapshot.acknowledged_head().sequence,
                    snapshot.acknowledged_head().commit_sha256.to_hex()
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Lifecycle {
            command: LifecycleCommand::Inspect { source },
        } => {
            let anchor = eew_core::EventLifecycleLedgerHead {
                sequence: source.acknowledged_sequence,
                commit_sha256: ContentHash::from_hex(&source.acknowledged_commit_sha256)?,
            };
            let snapshot = BackendLifecycle::read_snapshot_with_predecessors(
                &source.root,
                ContentHash::from_hex(&source.registration_sha256)?,
                anchor,
                &source.predecessor_root,
            )?;
            let checkpoint = snapshot.ledger().owner().checkpoint_bytes()?;
            let records = snapshot.ledger().owner().records().collect::<Vec<_>>();
            let output = serde_json::json!({
                "schema_version": "eewctl.lifecycle-snapshot/1",
                "release_stage": RELEASE_STAGE_ID,
                "status": "verified_recorded_state",
                "registration_sha256": snapshot.registration_sha256(),
                "authority_sha256": snapshot.authority_sha256(),
                "evidence_class": snapshot.evidence_class(),
                "supplied_acknowledged_anchor": anchor,
                "acknowledged_head": snapshot.acknowledged_head(),
                "verified_head": snapshot.ledger().head(),
                "has_unacknowledged_tail": snapshot.has_unacknowledged_tail(),
                "checkpoint_sha256": ContentHash::from_bytes(Sha256::digest(&checkpoint).into()),
                "stored_ledger_bytes": snapshot.ledger().stored_bytes(),
                "uncommitted_temporaries": snapshot.ledger().uncommitted_temporaries(),
                "generation": snapshot.ledger().generation(),
                "closed_for_continuation": snapshot.ledger().closed_for_continuation(),
                "successor_head": snapshot.ledger().successor_head(),
                "successor_registration_sha256": snapshot.ledger().successor_registration_sha256(),
                "records_as_recorded": records,
                "clock_recovery_applied": false,
                "current_leases_evaluated": false,
                "read_only": true,
                "warning_capability": false,
                "qualification": "verified recorded state; no current lease, adoption or power-loss qualification",
            });
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; lifecycle recorded head {}; acknowledged head {}; {} recorded events; unacknowledged tail: {}; current leases unevaluated",
                    snapshot.ledger().head().sequence,
                    snapshot.acknowledged_head().sequence,
                    records.len(),
                    snapshot.has_unacknowledged_tail(),
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Lifecycle {
            command:
                LifecycleCommand::Continue {
                    source,
                    destination,
                    software_sha256,
                    configuration_sha256,
                },
        } => {
            let anchor = eew_core::EventLifecycleLedgerHead {
                sequence: source.acknowledged_sequence,
                commit_sha256: ContentHash::from_hex(&source.acknowledged_commit_sha256)?,
            };
            let producer = eew_core::EventLifecycleProducer {
                software_sha256: ContentHash::from_hex(software_sha256)?,
                configuration_sha256: ContentHash::from_hex(configuration_sha256)?,
            };
            let snapshot = BackendLifecycle::continue_registered(
                &source.root,
                ContentHash::from_hex(&source.registration_sha256)?,
                anchor,
                &source.predecessor_root,
                destination,
                producer,
            )?;
            let output = serde_json::json!({
                "schema_version": "eewctl.lifecycle-continuation/1",
                "release_stage": RELEASE_STAGE_ID,
                "status": "verified_continuation",
                "registration_sha256": snapshot.registration_sha256(),
                "authority_sha256": snapshot.authority_sha256(),
                "evidence_class": snapshot.evidence_class(),
                "caller_declared_producer": producer,
                "source_registration_sha256": ContentHash::from_hex(&source.registration_sha256)?,
                "source_acknowledged_anchor": anchor,
                "acknowledged_head": snapshot.acknowledged_head(),
                "verified_head": snapshot.ledger().head(),
                "has_unacknowledged_tail": snapshot.has_unacknowledged_tail(),
                "generation": snapshot.ledger().generation(),
                "checkpoint_sha256": ContentHash::from_bytes(Sha256::digest(snapshot.ledger().owner().checkpoint_bytes()?).into()),
                "source_closed_for_continuation": true,
                "records_as_recorded": snapshot.ledger().owner().records().collect::<Vec<_>>(),
                "clock_recovery_applied": false,
                "current_leases_evaluated": false,
                "read_only": false,
                "warning_capability": false,
                "qualification": "retain successor registration/head anchors independently; writer startup requires the retained predecessor chain and clock recovery; no power-loss qualification",
            });
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; verified lifecycle continuation generation {}; successor registration {}; acknowledged head {}:{}; retain these anchors independently; recorded leases unevaluated",
                    snapshot.ledger().generation(),
                    snapshot.registration_sha256().to_hex(),
                    snapshot.acknowledged_head().sequence,
                    snapshot.acknowledged_head().commit_sha256.to_hex()
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Config {
            command:
                ConfigCommand::Sign {
                    signing_key,
                    output,
                },
        } => development_signing::sign_config(cli.json, &cli.config, &context, signing_key, output),
        Command::Config {
            command:
                ConfigCommand::SignDirectNowcast {
                    input,
                    signing_key,
                    output,
                },
        } => development_signing::sign_direct_nowcast(cli.json, input, signing_key, output),
        Command::Config {
            command:
                ConfigCommand::SignSourceFitting {
                    input,
                    signing_key,
                    output,
                },
        } => development_signing::sign_source_fitting(cli.json, input, signing_key, output),
        Command::Config {
            command: ConfigCommand::Validate,
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let reserved = config.reserved_multi_inflight();
            let output = ConfigValidationOutput {
                schema_version: "eewctl.config.validate/4",
                configuration_schema_version: config.schema_version(),
                release_stage: RELEASE_STAGE_ID,
                status: "ok",
                channel_capacity: config.channel_capacity(),
                max_payload_bytes: config.max_payload_bytes(),
                capture_directory: config.capture_directory().display().to_string(),
                capture_integration_mode: match config.capture_integration() {
                    eew_core::ValidatedCaptureIntegration::ReservedMultiInflight(_) => {
                        "reserved_multi_inflight"
                    }
                    eew_core::ValidatedCaptureIntegration::DevelopmentSerial(_) => {
                        "development_serial"
                    }
                    eew_core::ValidatedCaptureIntegration::DisabledCompatibility => {
                        "disabled_compatibility"
                    }
                },
                ledger_parent_directory: reserved.map(|config| {
                    config
                        .storage_topology()
                        .ledger_parent_root()
                        .display()
                        .to_string()
                }),
                provider_profile_configured: config.provider().is_enabled(),
                provider_connections_enabled: config.provider_execution_ready(),
                finite_capture_run_policy_configured: config.capture_run_policy().is_some(),
                live_stationxml_enabled: config.live_stationxml().is_enabled(),
                warning_capability: false,
                qualification: "configuration validity is not scientific or operational qualification",
            };
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; configuration valid; capture directory: {}; capture integration: {}; provider profile: {}; provider connections: {}; live StationXML: {}; warning capability: none",
                    config.capture_directory().display(),
                    output.capture_integration_mode,
                    if config.provider().is_enabled() {
                        "configured"
                    } else {
                        "absent"
                    },
                    if config.provider_execution_ready() {
                        "development only"
                    } else {
                        "disabled"
                    },
                    if config.live_stationxml().is_enabled() {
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
            if config.development_capture().is_some() {
                anyhow::ensure!(
                    !config.live_stationxml().is_enabled(),
                    "metadata-enabled development capture requires eewd --development-capture"
                );
                let config = config.with_development_record_limit(*frames)?;
                let (stop, receiver) = tokio::sync::watch::channel(false);
                let signal = tokio::spawn(async move {
                    let _signal = tokio::signal::ctrl_c().await;
                    let _stop = stop.send(true);
                });
                let result = eew_core::run_development_capture(
                    &config,
                    &eew_core::SystemClock::new(),
                    receiver,
                )
                .await;
                signal.abort();
                let result = result?;
                write_output(cli.json, &result, || {
                    format!(
                        "development capture: {} received, {} captured; unqualified receipt clock; no warning capability",
                        result.observations.received_frames, result.observations.captured_frames
                    )
                })?;
                return Ok(if result.failure_category.is_none() {
                    CommandStatus::Success
                } else {
                    CommandStatus::Failure
                });
            }
            prepare_provider_capture_boundary(&config)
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
        Command::Provider {
            command: ProviderCommand::Inspect,
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let reserved = config.reserved_multi_inflight().context(
                "provider inspection requires configuration schema 3 reserved_multi_inflight",
            )?;
            let inspection = inspect_acquisition_application_restart(reserved);
            write_output(cli.json, &inspection, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; schema-3 application restart disposition {:?}; failure {:?}; mutation performed: {}; provider contacted: {}; no warning capability",
                    inspection.disposition,
                    inspection.failure,
                    inspection.mutation_performed,
                    inspection.provider_contacted
                )
            })?;
            Ok(
                if inspection.disposition
                    == AcquisitionApplicationRestartDisposition::CleanFinalizedRun
                {
                    CommandStatus::Success
                } else {
                    CommandStatus::Failure
                },
            )
        }
        Command::Provider {
            command: ProviderCommand::Support { run_directory },
        } => provider_support::run(cli.json, run_directory),
        Command::Provider {
            command:
                ProviderCommand::AgencyEvent {
                    comcat_detail,
                    discovery_receipt,
                    shakemap_stationlist,
                },
        } => agency_event::run(
            cli.json,
            comcat_detail,
            discovery_receipt,
            shakemap_stationlist.as_deref(),
        ),
        Command::Waveform {
            command:
                WaveformCommand::Normalize {
                    capture_dir,
                    record_id,
                    seedlink_protocol,
                    stationxml,
                    stationxml_admission,
                    metadata_provider_id,
                    metadata_endpoint_id,
                    metadata_session_id,
                    metadata_retrieved_utc_nanos,
                    metadata_source_url,
                },
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let config = apply_override(config, capture_dir.as_deref(), &context)?;
            let storage = FilesystemCaptureStorage::new(config.capture_directory())?;
            let verified = verify_capture_directory(&storage)?;
            let capture = select_verified_capture(&verified, record_id.as_deref())?;
            let limits = StationXmlLimits::default();
            let stationxml_bytes = read_bounded_file(
                stationxml,
                limits.config().max_document_bytes,
                "StationXML snapshot",
            )?;
            let provenance = StationXmlSnapshotProvenance::new(
                ProviderId::new(metadata_provider_id.clone())?,
                EndpointId::new(metadata_endpoint_id.clone())?,
                TransportSessionId::new(metadata_session_id.clone())?,
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    *metadata_retrieved_utc_nanos,
                )?),
                metadata_source_url.clone(),
            )?
            .with_admission_profile((*stationxml_admission).into());
            let metadata = admit_stationxml(&stationxml_bytes, provenance, limits)?;
            let normalized = normalize_verified_seedlink_capture(
                capture,
                (*seedlink_protocol).into(),
                &[&metadata],
            )?;
            let output = WaveformNormalizationOutput {
                schema_version: if *stationxml_admission != StationXmlAdmissionCli::LegacyV2 {
                    "eewctl.waveform.normalize/3"
                } else {
                    "eewctl.waveform.normalize/2"
                },
                release_stage: RELEASE_STAGE_ID,
                status: "ok",
                normalization: normalized.summary(),
                raw_samples_displayed: false,
                warning_capability: false,
                qualification: "exact typed normalization boundary only; not response removal, scientific accuracy, or operational qualification",
            };
            write_output(cli.json, &output, || {
                let physical = match &output.normalization.physical {
                    PhysicalSummary::Available { unit, .. } => format!("available ({unit:?})"),
                    PhysicalSummary::Unavailable { reason } => {
                        format!("explicitly unavailable ({reason:?})")
                    }
                };
                format!(
                    "{RELEASE_STAGE_LABEL}; normalized verified capture {} to exact epoch {}; physical samples: {physical}; raw values not displayed; warning capability: none",
                    output.normalization.capture_record_id,
                    output.normalization.metadata_epoch_sha256
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Waveform {
            command:
                WaveformCommand::Assemble {
                    capture_dir,
                    seedlink_protocol,
                    stationxml,
                    stationxml_admission,
                    metadata_provider_id,
                    metadata_endpoint_id,
                    metadata_session_id,
                    metadata_retrieved_utc_nanos,
                    metadata_source_url,
                    reorder_window_millis,
                    max_records,
                    max_span_seconds,
                    max_pending_records,
                    max_pending_windows,
                    max_windows_per_record,
                    filter_high_pass_hz,
                    filter_low_pass_hz,
                    filter_warmup_millis,
                    correct_response,
                    resample_hz,
                    orient_zne,
                    component_coherence,
                    aggregate_health,
                },
        } => {
            if !(1..=1_000_000).contains(max_records) {
                anyhow::bail!("--max-records must be between 1 and 1,000,000");
            }
            let filter_config = causal_passband_config(
                *filter_high_pass_hz,
                *filter_low_pass_hz,
                *filter_warmup_millis,
            )?;
            if *correct_response && filter_config.is_none() {
                anyhow::bail!(
                    "--correct-response requires explicit high-pass, low-pass, and warmup options"
                );
            }
            if resample_hz.is_some() && !*correct_response {
                anyhow::bail!("--resample-hz requires --correct-response");
            }
            if *orient_zne && resample_hz.is_none() {
                anyhow::bail!("--orient-zne requires --resample-hz");
            }
            if *component_coherence && !*orient_zne {
                anyhow::bail!("--component-coherence requires --orient-zne");
            }
            if *aggregate_health && !*component_coherence {
                anyhow::bail!("--aggregate-health requires --component-coherence");
            }
            let resampling_config = resample_hz
                .map(CausalResamplingConfig::bounded)
                .transpose()?;
            let orientation_config = (*orient_zne).then_some(CanonicalOrientationConfig::bounded());
            let coherence_config =
                (*component_coherence).then_some(ComponentCoherenceConfig::bounded());
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let config = apply_override(config, capture_dir.as_deref(), &context)?;
            let storage = FilesystemCaptureStorage::new(config.capture_directory())?;
            let mut verified = verify_capture_directory_bounded(&storage, *max_records)?;
            if verified.is_empty() {
                anyhow::bail!("capture directory contains no finalized captures");
            }
            verified.sort_by(|left, right| {
                let left_metadata = left.record().metadata();
                let right_metadata = right.record().metadata();
                left_metadata
                    .arrival_utc()
                    .cmp(&right_metadata.arrival_utc())
                    .then_with(|| {
                        left_metadata
                            .arrival_monotonic()
                            .cmp(&right_metadata.arrival_monotonic())
                    })
                    .then_with(|| left.receipt().record_id.cmp(&right.receipt().record_id))
            });
            let first_arrival = verified
                .first()
                .context("verified capture list became empty")?
                .record()
                .metadata()
                .arrival_utc()
                .utc()
                .unix_nanos();
            let last_arrival = verified
                .last()
                .context("verified capture list became empty")?
                .record()
                .metadata()
                .arrival_utc()
                .utc()
                .unix_nanos();
            let capture_span_nanos = last_arrival
                .checked_sub(first_arrival)
                .context("capture arrival UTC span overflowed")?;
            let maximum_span_nanos = max_span_seconds
                .checked_mul(1_000_000_000)
                .context("convert component maximum span seconds to nanoseconds")?;
            let capture_span_nanos_u64 =
                u64::try_from(capture_span_nanos).context("capture arrival UTC order reversed")?;
            if capture_span_nanos_u64 > maximum_span_nanos {
                anyhow::bail!(
                    "capture arrival UTC span is {} ns; configured maximum is {} ns",
                    capture_span_nanos_u64,
                    maximum_span_nanos
                );
            }

            let limits = StationXmlLimits::default();
            let stationxml_bytes = read_bounded_file(
                stationxml,
                limits.config().max_document_bytes,
                "StationXML snapshot",
            )?;
            let provenance = StationXmlSnapshotProvenance::new(
                ProviderId::new(metadata_provider_id.clone())?,
                EndpointId::new(metadata_endpoint_id.clone())?,
                TransportSessionId::new(metadata_session_id.clone())?,
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    *metadata_retrieved_utc_nanos,
                )?),
                metadata_source_url.clone(),
            )?
            .with_admission_profile((*stationxml_admission).into());
            let metadata = admit_stationxml(&stationxml_bytes, provenance, limits)?;
            let reorder_window_nanos = reorder_window_millis
                .checked_mul(1_000_000)
                .context("convert component reorder milliseconds to nanoseconds")?;
            let assembler_config = ComponentAssemblyConfig::new(
                reorder_window_nanos,
                *max_pending_records,
                *max_pending_windows,
                *max_windows_per_record,
                1_024,
                3_072,
                *max_records,
            )?;
            let mut assembler = ComponentAssembler::new(assembler_config);
            let health_config = WaveformHealthConfig::default();
            let mut health = WaveformHealthAnalyzer::new(health_config);
            let mut filter = filter_config.map(CausalPassbandAnalyzer::new);
            let mut correction = if *correct_response {
                Some(CausalResponseCorrectionAnalyzer::new(
                    filter_config.context("response correction requires filter configuration")?,
                ))
            } else {
                None
            };
            let mut resampler = resampling_config.map(CausalResamplingAnalyzer::new);
            let mut orientation = orientation_config.map(CanonicalOrientationAnalyzer::new);
            let mut coherence = coherence_config.map(ComponentCoherenceAnalyzer::new);
            let mut observations = Vec::with_capacity(verified.len());
            let mut windows = Vec::new();
            let mut filtered_windows = Vec::new();
            let mut corrected_windows = Vec::new();
            let mut resampled_windows = Vec::new();
            let mut oriented_windows = Vec::new();
            let mut coherence_windows = Vec::new();
            let mut health_observation_times = Vec::new();
            for capture in &verified {
                // One allocation per admitted record; the assembler's fan-out
                // across covered windows shares it.
                let normalized = Arc::new(normalize_verified_seedlink_capture(
                    capture,
                    (*seedlink_protocol).into(),
                    &[&metadata],
                )?);
                let arrival = capture.record().metadata().arrival_utc().utc().unix_nanos();
                let observed_nanos = u64::try_from(
                    arrival
                        .checked_sub(first_arrival)
                        .context("capture arrival UTC offset overflowed")?,
                )
                .context("capture arrival UTC offset was negative")?;
                let result = assembler
                    .ingest(&normalized, MonotonicTimestamp::from_nanos(observed_nanos))?;
                observations.push(result.observation().clone());
                for window in result.into_emitted() {
                    let health_summary = health.assess_window(&window)?;
                    if let Some(filter) = filter.as_mut() {
                        filtered_windows.push(
                            filter
                                .process_window(&window, &health_summary)?
                                .summary()
                                .clone(),
                        );
                    }
                    if let Some(correction) = correction.as_mut() {
                        let corrected = correction.process_window(&window, &health_summary)?;
                        if let Some(resampler) = resampler.as_mut() {
                            let resampled = resampler.process_window(&corrected)?;
                            if let Some(orientation) = orientation.as_mut() {
                                let oriented = orientation.process_window(&resampled)?;
                                if let Some(coherence) = coherence.as_mut() {
                                    coherence_windows.push(
                                        coherence.process_window(&oriented)?.summary().clone(),
                                    );
                                }
                                oriented_windows.push(oriented.summary().clone());
                            }
                            resampled_windows.push(resampled.summary().clone());
                        }
                        corrected_windows.push(corrected.summary().clone());
                    }
                    health_observation_times.push(MonotonicTimestamp::from_nanos(observed_nanos));
                    windows.push(health_summary);
                }
            }
            let final_observed_at = MonotonicTimestamp::from_nanos(capture_span_nanos_u64);
            for window in assembler.finish()? {
                let health_summary = health.assess_window(&window)?;
                if let Some(filter) = filter.as_mut() {
                    filtered_windows.push(
                        filter
                            .process_window(&window, &health_summary)?
                            .summary()
                            .clone(),
                    );
                }
                if let Some(correction) = correction.as_mut() {
                    let corrected = correction.process_window(&window, &health_summary)?;
                    if let Some(resampler) = resampler.as_mut() {
                        let resampled = resampler.process_window(&corrected)?;
                        if let Some(orientation) = orientation.as_mut() {
                            let oriented = orientation.process_window(&resampled)?;
                            if let Some(coherence) = coherence.as_mut() {
                                coherence_windows
                                    .push(coherence.process_window(&oriented)?.summary().clone());
                            }
                            oriented_windows.push(oriented.summary().clone());
                        }
                        resampled_windows.push(resampled.summary().clone());
                    }
                    corrected_windows.push(corrected.summary().clone());
                }
                health_observation_times.push(final_observed_at);
                windows.push(health_summary);
            }
            let filter_statistics = filter.as_ref().map(CausalPassbandAnalyzer::statistics);
            let correction_statistics = correction
                .as_ref()
                .map(CausalResponseCorrectionAnalyzer::statistics);
            let resampling_statistics =
                resampler.as_ref().map(CausalResamplingAnalyzer::statistics);
            let orientation_statistics = orientation
                .as_ref()
                .map(CanonicalOrientationAnalyzer::statistics);
            let coherence_statistics = coherence
                .as_ref()
                .map(ComponentCoherenceAnalyzer::statistics);
            let (
                health_aggregation_config,
                health_aggregation_registry_source,
                health_aggregation_snapshot,
                health_aggregation_statistics,
                all_registered_health_paths_current,
            ) = if *aggregate_health {
                if windows.len() != coherence_windows.len()
                    || windows.len() != health_observation_times.len()
                {
                    anyhow::bail!(
                        "internal aggregation lineage mismatch: {} health windows, {} coherence windows, {} observation times",
                        windows.len(),
                        coherence_windows.len(),
                        health_observation_times.len()
                    );
                }
                let aggregation_config = StationProviderHealthAggregationConfig::bounded();
                let mut registrations = windows
                    .iter()
                    .map(|window| {
                        StationHealthRegistration::from_group(
                            &window.component_window.group,
                            Vec::new(),
                        )
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                registrations.sort_by(|left, right| left.path().cmp(right.path()));
                registrations.dedup_by(|left, right| left.path() == right.path());
                let mut aggregation = StationProviderHealthAggregationAnalyzer::new(
                    aggregation_config,
                    registrations,
                )?;
                for ((window, observed_at), coherence_window) in windows
                    .iter()
                    .zip(&health_observation_times)
                    .zip(&coherence_windows)
                {
                    aggregation.process_observation(
                        *observed_at,
                        window,
                        Some(coherence_window),
                    )?;
                }
                let snapshot = aggregation.advance_clock(final_observed_at)?;
                let all_current = snapshot.overall_counts.expected_paths > 0
                    && snapshot.overall_counts.current_paths
                        == snapshot.overall_counts.expected_paths
                    && snapshot.overall_counts.stale_paths == 0
                    && snapshot.overall_counts.never_observed_paths == 0;
                (
                    Some(aggregation_config),
                    Some("observed_input_paths_without_shared_infrastructure_declarations"),
                    Some(snapshot),
                    Some(aggregation.statistics()),
                    all_current,
                )
            } else {
                (None, None, None, None, false)
            };
            let all_records_response_removed =
                correction_statistics.as_ref().is_some_and(|statistics| {
                    statistics.input_records > 0
                        && statistics.corrected_records == statistics.input_records
                        && statistics.unavailable_records == 0
                });
            let all_resampled_records_response_removed =
                resampling_statistics.as_ref().is_some_and(|statistics| {
                    statistics.available_records > 0
                        && statistics.unavailable_records == 0
                        && resampled_windows
                            .iter()
                            .all(|window| window.all_available_channels_response_removed)
                });
            let all_resampled_records_on_declared_target_grid =
                resampling_statistics.as_ref().is_some_and(|statistics| {
                    statistics.available_records > 0
                        && statistics.unavailable_records == 0
                        && resampled_windows
                            .iter()
                            .all(|window| window.all_available_channels_on_declared_target_grid)
                });
            let all_orientation_windows_available =
                orientation_statistics.as_ref().is_some_and(|statistics| {
                    statistics.input_windows > 0
                        && statistics.available_windows == statistics.input_windows
                        && statistics.unavailable_windows == 0
                });
            let all_orientation_windows_have_valid_samples =
                orientation_statistics.as_ref().is_some_and(|statistics| {
                    statistics.available_windows > 0
                        && statistics.available_windows == statistics.input_windows
                        && statistics.windows_with_valid_samples == statistics.available_windows
                        && statistics.windows_without_valid_samples == 0
                });
            let all_coherence_windows_available =
                coherence_statistics.as_ref().is_some_and(|statistics| {
                    statistics.input_windows > 0
                        && statistics.available_windows == statistics.input_windows
                        && statistics.unavailable_windows == 0
                });
            let output = ComponentAssemblyOutput {
                schema_version: if *stationxml_admission != StationXmlAdmissionCli::LegacyV2 {
                    "eewctl.waveform.assemble/13"
                } else {
                    "eewctl.waveform.assemble/12"
                },
                release_stage: RELEASE_STAGE_ID,
                status: "ok",
                processing_clock_identity: "eewctl/capture-arrival-utc-offset/1",
                processing_clock_origin_utc: UtcTimestamp::from_unix_nanos(first_arrival)?,
                assembler_config,
                health_config,
                filter_config,
                response_correction_requested: *correct_response,
                resampling_config,
                orientation_config,
                coherence_config,
                health_aggregation_config,
                health_aggregation_registry_source,
                health_aggregation_shared_dependencies_declared: false,
                input_observations: observations,
                windows,
                filtered_windows,
                corrected_windows,
                resampled_windows,
                oriented_windows,
                coherence_windows,
                health_aggregation_snapshot,
                statistics: assembler.statistics(),
                health_statistics: health.statistics(),
                filter_statistics,
                correction_statistics,
                resampling_statistics,
                orientation_statistics,
                coherence_statistics,
                health_aggregation_statistics,
                raw_samples_displayed: false,
                derived_sample_values_displayed: false,
                all_records_response_removed,
                all_resampled_records_response_removed,
                all_resampled_records_on_declared_target_grid,
                all_orientation_windows_available,
                all_orientation_windows_have_valid_samples,
                all_coherence_windows_available,
                all_registered_health_paths_current,
                warning_capability: false,
                qualification: "bounded component assembly, causal digital-health observations, optional causal passband filtering, registered-subset causal response correction, integer-ratio causal downsampling, metadata-derived canonical Z(up)/N/E transformation, observation-only centered zero-lag component correlation, and optional aggregation over exact observed station/provider paths; shared-infrastructure declarations, cause attribution, infrastructure-independence proof, calibrated coherence classification or station weighting, scientific accuracy, and operational qualification remain unavailable",
            };
            write_output(cli.json, &output, || {
                let filter_status = output.filter_statistics.as_ref().map_or_else(
                    || "causal passband not requested".to_owned(),
                    |statistics| {
                        format!(
                            "causal passband {} available, {} unavailable, {} without valid post-warmup samples; response removed: no",
                            statistics.available_records,
                            statistics.unavailable_records,
                            statistics.records_without_valid_samples,
                        )
                    },
                );
                let correction_status = output.correction_statistics.as_ref().map_or_else(
                    || "response correction not requested".to_owned(),
                    |statistics| {
                        format!(
                            "causal response correction {} corrected, {} unavailable, {} without valid post-warmup samples; all records response removed: {}",
                            statistics.corrected_records,
                            statistics.unavailable_records,
                            statistics.records_without_valid_samples,
                            if output.all_records_response_removed { "yes" } else { "no" },
                        )
                    },
                );
                let resampling_status = output.resampling_statistics.as_ref().map_or_else(
                    || "causal resampling not requested".to_owned(),
                    |statistics| {
                        format!(
                            "causal resampling {} available, {} unavailable, {} without valid post-filter-history samples; all available records response removed: {}; all available records on their declared station-local target grid: {}",
                            statistics.available_records,
                            statistics.unavailable_records,
                            statistics.records_without_valid_samples,
                            if output.all_resampled_records_response_removed { "yes" } else { "no" },
                            if output.all_resampled_records_on_declared_target_grid { "yes" } else { "no" },
                        )
                    },
                );
                let orientation_status = output.orientation_statistics.as_ref().map_or_else(
                    || "canonical orientation not requested".to_owned(),
                    |statistics| {
                        format!(
                            "canonical orientation {} available, {} unavailable, {} without intersected valid samples; all windows available: {}; all available windows have valid samples: {}; measurement uncertainty: unavailable",
                            statistics.available_windows,
                            statistics.unavailable_windows,
                            statistics.windows_without_valid_samples,
                            if output.all_orientation_windows_available { "yes" } else { "no" },
                            if output.all_orientation_windows_have_valid_samples { "yes" } else { "no" },
                        )
                    },
                );
                let coherence_status = output.coherence_statistics.as_ref().map_or_else(
                    || "component coherence not requested".to_owned(),
                    |statistics| {
                        format!(
                            "component correlation {} available, {} unavailable, {} warmup, {} numerically constant; all windows available: {}; automatic weight changes: none",
                            statistics.available_windows,
                            statistics.unavailable_windows,
                            statistics.warmup_windows,
                            statistics.numerically_constant_windows,
                            if output.all_coherence_windows_available { "yes" } else { "no" },
                        )
                    },
                );
                let aggregation_status = output
                    .health_aggregation_snapshot
                    .as_ref()
                    .map_or_else(
                        || "station/provider health aggregation not requested".to_owned(),
                        |snapshot| {
                            format!(
                                "station/provider health aggregation {} current, {} stale, {} never observed across {} registered paths; {} dependency groups show simultaneous degradation at multiple stations; inferred causes: none; automatic weight changes: none",
                                snapshot.overall_counts.current_paths,
                                snapshot.overall_counts.stale_paths,
                                snapshot.overall_counts.never_observed_paths,
                                snapshot.overall_counts.expected_paths,
                                snapshot.multiple_station_degradation_dependency_groups,
                            )
                        },
                    );
                format!(
                    "{RELEASE_STAGE_LABEL}; assembled and health-assessed {} verified normalized record(s) into {} component window(s): {} base eligible, {} base degraded, {} base ineligible; channel health {} healthy, {} unknown, {} degraded, {} ineligible; {filter_status}; {correction_status}; {resampling_status}; {orientation_status}; {coherence_status}; {aggregation_status}; sample values not displayed; warning capability: none",
                    output.statistics.input_records,
                    output.statistics.emitted_windows,
                    output.statistics.eligible_windows,
                    output.statistics.degraded_windows,
                    output.statistics.ineligible_windows,
                    output.health_statistics.healthy_records,
                    output.health_statistics.unknown_records,
                    output.health_statistics.degraded_records,
                    output.health_statistics.ineligible_records,
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Replay {
            command: ReplayCommand::GlobalQuakeInput { session },
        } => globalquake_input::run(cli.json, session),
        Command::Replay {
            command:
                ReplayCommand::Run {
                    capture_dir,
                    mode,
                    speedup,
                    max_records,
                    max_span_seconds,
                    fault_plan,
                    ledger_output,
                },
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let config = apply_override(config, capture_dir.as_deref(), &context)?;
            if !config.capture_directory().is_dir() {
                anyhow::bail!(
                    "replay capture directory does not exist or is not a directory: {}",
                    config.capture_directory().display()
                );
            }
            let replay_mode = match mode {
                ReplayCliMode::OriginalTime => ReplayMode::OriginalTime,
                ReplayCliMode::Accelerated => ReplayMode::accelerated(*speedup)?,
                ReplayCliMode::Step => ReplayMode::Step,
            };
            let max_capture_span_nanos = max_span_seconds
                .checked_mul(1_000_000_000)
                .context("convert replay maximum span seconds to nanoseconds")?;
            let limits = ReplayLimits::new(*max_records, max_capture_span_nanos)?;
            let options = if let Some(fault_plan_path) = fault_plan {
                ReplayOptions::with_fault_plan(
                    replay_mode,
                    limits,
                    read_replay_fault_plan_file(fault_plan_path)?,
                )?
            } else {
                ReplayOptions::new(replay_mode, limits)?
            };
            let storage = FilesystemCaptureStorage::new(config.capture_directory())?;
            let schedule = plan_capture_replay(&storage, options)?;
            let (replay, delivered_records, delivered_payload_bytes, dropped_decisions) =
                execute_capture_replay(schedule).await?;
            let ledger_output = resolve_ledger_output(
                ledger_output.as_deref(),
                &current_directory,
                config.capture_directory(),
            )?;
            if let Some(path) = ledger_output.as_deref() {
                write_canonical_input_ledger_file(path, &replay)?;
            }
            let output = ReplayExecutionOutput {
                schema_version: "eewctl.replay.run/1",
                release_stage: RELEASE_STAGE_ID,
                delivered_records,
                delivered_payload_bytes,
                dropped_decisions,
                ledger_output: ledger_output
                    .as_ref()
                    .map(|path| path.display().to_string()),
                replay,
                warning_capability: false,
                qualification: "deterministic input replay only; not scientific or operational qualification",
            };
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; applied {} canonical replay decision(s): {} delivered, {} dropped; canonical ledger {}; warning capability: none",
                    output.replay.ledger.decision_count,
                    output.delivered_records,
                    output.dropped_decisions,
                    output.replay.ledger_sha256
                )
            })?;
            Ok(CommandStatus::Success)
        }
        Command::Replay {
            command:
                ReplayCommand::Verify {
                    ledger,
                    capture_dir,
                },
        } => {
            let config = ValidatedConfig::load(&cli.config, &context)?;
            let config = apply_override(config, capture_dir.as_deref(), &context)?;
            if !config.capture_directory().is_dir() {
                anyhow::bail!(
                    "replay capture directory does not exist or is not a directory: {}",
                    config.capture_directory().display()
                );
            }
            let storage = FilesystemCaptureStorage::new(config.capture_directory())?;
            let result = verify_canonical_input_ledger_file_against_capture(ledger, &storage)?;
            let output = ReplayLedgerVerificationOutput {
                schema_version: "eewctl.replay.verify/1",
                release_stage: RELEASE_STAGE_ID,
                status: "ok",
                ledger_sha256: result.ledger_sha256,
                canonical_ledger_size_bytes: result.canonical_ledger_size_bytes,
                replay_id: result.ledger.replay_id,
                input_record_count: result.ledger.input_record_count,
                decision_count: result.ledger.decision_count,
                fault_plan_sha256: result.ledger.fault_plan_sha256,
                mode: result.ledger.mode,
                exact_capture_replay_verified: true,
                warning_capability: false,
                qualification: "canonical input-ledger and immutable-capture replay integrity only; not scientific or operational qualification",
            };
            write_output(cli.json, &output, || {
                format!(
                    "{RELEASE_STAGE_LABEL}; regenerated canonical replay ledger {} from {} exact immutable capture(s) with {} decision(s); warning capability: none",
                    output.ledger_sha256, output.input_record_count, output.decision_count
                )
            })?;
            Ok(CommandStatus::Success)
        }
    }
}

fn select_verified_capture<'a>(
    captures: &'a [VerifiedCapture],
    record_id: Option<&str>,
) -> Result<&'a VerifiedCapture> {
    if captures.is_empty() {
        anyhow::bail!("capture directory contains no finalized captures");
    }
    if let Some(record_id) = record_id {
        let mut matches = captures
            .iter()
            .filter(|capture| capture.receipt().record_id == record_id);
        let selected = matches
            .next()
            .with_context(|| format!("capture record ID {record_id} was not found"))?;
        if matches.next().is_some() {
            anyhow::bail!("capture record ID {record_id} is not unique");
        }
        return Ok(selected);
    }
    if captures.len() != 1 {
        anyhow::bail!(
            "capture directory contains {} records; --record-id is required for an exact selection",
            captures.len()
        );
    }
    Ok(&captures[0])
}

fn read_bounded_file(path: &Path, maximum: usize, kind: &str) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("open {kind} {}", path.display()))?;
    let declared = file
        .metadata()
        .with_context(|| format!("inspect {kind} {}", path.display()))?
        .len();
    let maximum_u64 = u64::try_from(maximum).context("file bound does not fit u64")?;
    if declared > maximum_u64 {
        anyhow::bail!(
            "{kind} {} is {declared} bytes; maximum is {maximum}",
            path.display()
        );
    }
    let read_limit = maximum_u64
        .checked_add(1)
        .context("bounded file read limit overflowed")?;
    let mut bytes = Vec::with_capacity(usize::try_from(declared).unwrap_or(maximum));
    file.take(read_limit)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {kind} {}", path.display()))?;
    if bytes.len() > maximum {
        anyhow::bail!(
            "{kind} {} grew beyond the {maximum}-byte maximum while being read",
            path.display()
        );
    }
    Ok(bytes)
}

async fn execute_capture_replay(schedule: ReplaySchedule) -> Result<(ReplayResult, u64, u64, u64)> {
    let mode = schedule.mode().clone();
    let total_decisions = schedule.decision_count();
    let mut session = ReplaySession::new(schedule);
    let mut delivered_records = 0_u64;
    let mut delivered_payload_bytes = 0_u64;
    let mut dropped_decisions = 0_u64;
    match mode {
        ReplayMode::Step => {
            while !session.is_complete() {
                let next = total_decisions
                    .checked_sub(session.remaining())
                    .and_then(|value| value.checked_add(1))
                    .context("compute next replay step")?;
                wait_for_step_permit(next, total_decisions).await?;
                let emission = session
                    .step()?
                    .context("step replay ended before every decision was applied")?;
                account_replay_emission(
                    &emission,
                    &mut delivered_records,
                    &mut delivered_payload_bytes,
                    &mut dropped_decisions,
                )?;
            }
        }
        ReplayMode::OriginalTime | ReplayMode::Accelerated { .. } => {
            let origin = tokio::time::Instant::now();
            while !session.is_complete() {
                let offset = session
                    .next_scheduled_offset_nanos()
                    .context("timed replay has no next scheduled offset")?;
                let deadline = origin
                    .checked_add(Duration::from_nanos(offset))
                    .context("timed replay deadline overflowed")?;
                tokio::select! {
                    () = tokio::time::sleep_until(deadline) => {}
                    signal = tokio::signal::ctrl_c() => {
                        signal.context("wait for replay shutdown signal")?;
                        anyhow::bail!(
                            "replay cancelled with {} canonical decision(s) pending; no complete canonical ledger was finalized",
                            session.remaining()
                        );
                    }
                }
                for emission in session.advance_to(offset)? {
                    account_replay_emission(
                        &emission,
                        &mut delivered_records,
                        &mut delivered_payload_bytes,
                        &mut dropped_decisions,
                    )?;
                }
            }
        }
    }
    Ok((
        session.finish()?,
        delivered_records,
        delivered_payload_bytes,
        dropped_decisions,
    ))
}

fn account_replay_emission(
    emission: &eew_core::ReplayEmission,
    delivered_records: &mut u64,
    delivered_payload_bytes: &mut u64,
    dropped_decisions: &mut u64,
) -> Result<()> {
    let record = match (emission.decision().action, emission.record()) {
        (ReplayAction::Deliver, Some(record)) => record,
        (ReplayAction::Drop, None) => {
            *dropped_decisions = dropped_decisions
                .checked_add(1)
                .context("replay dropped-decision count overflowed")?;
            return Ok(());
        }
        _ => anyhow::bail!("replay action and emitted payload presence disagree"),
    };
    *delivered_records = delivered_records
        .checked_add(1)
        .context("replay delivered-record count overflowed")?;
    let payload_bytes = u64::try_from(record.payload().len())
        .context("replay payload length does not fit an unsigned 64-bit count")?;
    *delivered_payload_bytes = delivered_payload_bytes
        .checked_add(payload_bytes)
        .context("replay delivered-byte count overflowed")?;
    Ok(())
}

async fn wait_for_step_permit(next: usize, total: usize) -> Result<()> {
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut standard_error = io::stderr().lock();
        writeln!(
            standard_error,
            "replay step {next}/{total}: press Enter to apply one canonical replay decision"
        )?;
        standard_error.flush()?;
        let mut line = String::new();
        let bytes_read = io::stdin().read_line(&mut line)?;
        if bytes_read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "step permit input closed before replay completed",
            ));
        }
        Ok(())
    })
    .await
    .context("join replay step-permit reader")??;
    Ok(())
}

fn resolve_ledger_output(
    requested: Option<&Path>,
    current_directory: &Path,
    capture_directory: &Path,
) -> Result<Option<PathBuf>> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    let file_name = requested
        .file_name()
        .context("canonical ledger output must name a file")?;
    let parent = requested
        .parent()
        .filter(|value| !value.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = if parent.is_absolute() {
        parent.to_path_buf()
    } else {
        current_directory.join(parent)
    };
    let parent = std::fs::canonicalize(&parent).with_context(|| {
        format!(
            "canonicalize existing canonical-ledger output parent {}",
            parent.display()
        )
    })?;
    let resolved = parent.join(file_name);
    let capture_directory = std::fs::canonicalize(capture_directory).with_context(|| {
        format!(
            "canonicalize replay capture directory {}",
            capture_directory.display()
        )
    })?;
    if resolved.starts_with(&capture_directory) {
        anyhow::bail!(
            "canonical decision ledger must remain separate from raw capture storage: {}",
            resolved.display()
        );
    }
    Ok(Some(resolved))
}

fn apply_override(
    config: ValidatedConfig,
    path: Option<&Path>,
    context: &ConfigValidationContext,
) -> Result<ValidatedConfig> {
    if config.reserved_multi_inflight().is_some() {
        anyhow::bail!(
            "schema-3 raw and ledger roots are one reserved_multi_inflight topology; legacy fixture, verification, waveform, and replay commands cannot select the old serial path, and existing roots require the later Package-D inspect/recover owner"
        );
    }
    match path {
        Some(path) => Ok(config.with_capture_directory_override(path, context)?),
        None => Ok(config),
    }
}

fn prepare_provider_capture_boundary(config: &ValidatedConfig) -> Result<CommandStatus> {
    let reserved = config.reserved_multi_inflight().context(
        "provider capture requires configuration schema 3 reserved_multi_inflight; schemas 1 and 2 remain readable only with provider execution disabled",
    )?;
    let inspection = inspect_acquisition_application_restart(reserved);
    if !matches!(
        inspection.failure,
        Some(AcquisitionApplicationInspectionFailure::TopologyMissing)
            | Some(AcquisitionApplicationInspectionFailure::EmptyTopology)
    ) {
        anyhow::bail!(
            "schema-3 application restart disposition is {:?} with failure {:?}; capture refuses to mutate, recover, or replace existing state, and no provider was contacted",
            inspection.disposition,
            inspection.failure
        );
    }
    let topology = prepare_capture_storage_topology(reserved.storage_topology())?;
    anyhow::bail!(
        "schema-3 storage topology is {:?}; the Package-D application owner accepts injected local transport, drains acknowledged continuity consumers, and persists a final diagnostic, while registered-live provider capture remains locked behind the separate Package-E activation gates; no provider was contacted",
        topology.disposition()
    )
}

fn causal_passband_config(
    high_pass_hz: Option<f64>,
    low_pass_hz: Option<f64>,
    warmup_millis: Option<u64>,
) -> Result<Option<CausalPassbandConfig>> {
    match (high_pass_hz, low_pass_hz, warmup_millis) {
        (None, None, None) => Ok(None),
        (Some(high_pass_hz), Some(low_pass_hz), Some(warmup_millis)) => {
            let warmup_nanos = warmup_millis
                .checked_mul(1_000_000)
                .context("convert causal-filter warmup milliseconds to nanoseconds")?;
            Ok(Some(CausalPassbandConfig::bounded(
                high_pass_hz,
                low_pass_hz,
                warmup_nanos,
            )?))
        }
        _ => anyhow::bail!(
            "--filter-high-pass-hz, --filter-low-pass-hz, and --filter-warmup-millis must be supplied together"
        ),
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

#[cfg(test)]
mod tests {
    use eew_capture::CaptureWriter;
    use eew_domain::{
        EvidenceClass, RawRecordMetadata, RawTransportRecord, RecordIdentity, RecordSequence,
        SourceIdentity,
    };
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
    use tempfile::TempDir;

    use super::*;

    const V3_INT16_MINISEED: &[u8] =
        include_bytes!("../../../tests/fixtures/miniseed-differential/v1/records/v3-int16.mseed");

    fn captured_record(sequence: u64) -> Result<RawTransportRecord> {
        Ok(RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    ProviderId::new("fixture-provider")?,
                    EndpointId::new("fixture-endpoint")?,
                    TransportSessionId::new("fixture-session")?,
                    SourceIdentity::new("fixture-source", "fixture-source")?,
                    RecordSequence::new(sequence)?,
                ),
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    1_800_000_000_000_000_000 + i64::try_from(sequence)?,
                )?),
                MonotonicTimestamp::from_nanos(sequence),
                EvidenceClass::SyntheticFaultInjection,
            ),
            vec![u8::try_from(sequence)?, 1, 2, 3],
        )?)
    }

    #[test]
    fn exact_capture_selection_requires_an_id_for_multiple_records() -> Result<()> {
        let temporary = TempDir::new()?;
        let storage = Arc::new(FilesystemCaptureStorage::new(temporary.path())?);
        let writer = CaptureWriter::new(storage.clone());
        writer.capture(&captured_record(1)?)?;
        writer.capture(&captured_record(2)?)?;
        let captures = verify_capture_directory(storage.as_ref())?;
        assert!(select_verified_capture(&captures, None).is_err());
        let expected = captures[1].receipt().record_id.clone();
        assert_eq!(
            select_verified_capture(&captures, Some(&expected))?
                .receipt()
                .record_id,
            expected
        );
        assert!(select_verified_capture(&captures, Some(&"ff".repeat(32))).is_err());
        Ok(())
    }

    #[test]
    fn bounded_metadata_reader_rejects_oversize_files() -> Result<()> {
        let temporary = TempDir::new()?;
        let path = temporary.path().join("metadata.xml");
        std::fs::write(&path, b"1234")?;
        assert_eq!(read_bounded_file(&path, 4, "fixture")?, b"1234");
        assert!(read_bounded_file(&path, 3, "fixture").is_err());
        Ok(())
    }

    #[test]
    fn provider_capture_prepares_schema_three_topology_then_fails_before_transport() -> Result<()> {
        let temporary = TempDir::new()?;
        let context = ConfigValidationContext::new(None, temporary.path().join("platform"));
        let config = ValidatedConfig::from_toml_bytes(
            include_bytes!("../../../config/reserved_multi_inflight.example.toml"),
            &context,
        )?;
        let error = prepare_provider_capture_boundary(&config)
            .err()
            .context("provider boundary unexpectedly executed provider capture")?;
        assert!(error.to_string().contains("no provider was contacted"));
        let topology = config
            .reserved_multi_inflight()
            .context("missing schema-3 contract")?
            .storage_topology();
        assert!(topology.raw_capture_root().is_dir());
        assert!(topology.capture_run_ledger_root().is_dir());
        assert!(topology.acquisition_exposure_root().is_dir());
        assert!(topology.application_diagnostics_root().is_dir());
        let inspection = inspect_acquisition_application_restart(
            config
                .reserved_multi_inflight()
                .context("missing schema-3 contract")?,
        );
        assert_eq!(
            inspection.disposition,
            AcquisitionApplicationRestartDisposition::UnknownOrUnregisteredRun
        );
        assert_eq!(
            inspection.failure,
            Some(AcquisitionApplicationInspectionFailure::EmptyTopology)
        );
        assert!(!inspection.mutation_performed);
        assert!(!inspection.provider_contacted);
        let error = apply_override(config, None, &context)
            .expect_err("schema 3 must not reach any legacy capture consumer");
        assert!(error.to_string().contains("old serial path"));
        Ok(())
    }

    #[test]
    fn normalization_cli_requires_explicit_provenance() {
        let result = Cli::try_parse_from([
            "eewctl",
            "waveform",
            "normalize",
            "--seedlink-protocol",
            "v4",
            "--stationxml",
            "snapshot.xml",
        ]);
        assert!(result.is_err());
    }

    #[test]
    fn assembly_cli_requires_explicit_provenance() {
        let result = Cli::try_parse_from([
            "eewctl",
            "waveform",
            "assemble",
            "--seedlink-protocol",
            "v4",
            "--stationxml",
            "snapshot.xml",
        ]);
        assert!(result.is_err());
    }

    #[test]
    fn assembly_filter_requires_an_explicit_complete_configuration() -> Result<()> {
        let incomplete = Cli::try_parse_from([
            "eewctl",
            "waveform",
            "assemble",
            "--seedlink-protocol",
            "v4",
            "--stationxml",
            "snapshot.xml",
            "--metadata-provider-id",
            "metadata-provider",
            "--metadata-endpoint-id",
            "metadata-endpoint",
            "--metadata-session-id",
            "metadata-session",
            "--metadata-retrieved-utc-nanos",
            "1786672800000000000",
            "--metadata-source-url",
            "https://metadata.invalid/snapshot.xml",
            "--filter-high-pass-hz",
            "0.5",
        ]);
        assert!(incomplete.is_err());
        let correction_without_filter = Cli::try_parse_from([
            "eewctl",
            "waveform",
            "assemble",
            "--seedlink-protocol",
            "v4",
            "--stationxml",
            "snapshot.xml",
            "--metadata-provider-id",
            "metadata-provider",
            "--metadata-endpoint-id",
            "metadata-endpoint",
            "--metadata-session-id",
            "metadata-session",
            "--metadata-retrieved-utc-nanos",
            "1786672800000000000",
            "--metadata-source-url",
            "https://metadata.invalid/snapshot.xml",
            "--correct-response",
        ]);
        assert!(correction_without_filter.is_err());
        assert!(causal_passband_config(Some(0.5), None, Some(100)).is_err());
        assert!(causal_passband_config(None, None, None)?.is_none());
        let config = causal_passband_config(Some(0.5), Some(20.0), Some(100))?
            .context("complete filter configuration was not created")?;
        assert_eq!(config.high_pass_hz(), 0.5);
        assert_eq!(config.low_pass_hz(), 20.0);
        assert_eq!(config.warmup_duration_nanos(), 100_000_000);
        Ok(())
    }

    #[test]
    fn assembly_resampling_requires_response_correction() {
        let aggregation_without_coherence = Cli::try_parse_from([
            "eewctl",
            "waveform",
            "assemble",
            "--seedlink-protocol",
            "v4",
            "--stationxml",
            "snapshot.xml",
            "--metadata-provider-id",
            "metadata-provider",
            "--metadata-endpoint-id",
            "metadata-endpoint",
            "--metadata-session-id",
            "metadata-session",
            "--metadata-retrieved-utc-nanos",
            "1786672800000000000",
            "--metadata-source-url",
            "https://metadata.invalid/snapshot.xml",
            "--aggregate-health",
        ]);
        assert!(aggregation_without_coherence.is_err());

        let coherence_without_orientation = Cli::try_parse_from([
            "eewctl",
            "waveform",
            "assemble",
            "--seedlink-protocol",
            "v4",
            "--stationxml",
            "snapshot.xml",
            "--metadata-provider-id",
            "metadata-provider",
            "--metadata-endpoint-id",
            "metadata-endpoint",
            "--metadata-session-id",
            "metadata-session",
            "--metadata-retrieved-utc-nanos",
            "1786672800000000000",
            "--metadata-source-url",
            "https://metadata.invalid/snapshot.xml",
            "--component-coherence",
        ]);
        assert!(coherence_without_orientation.is_err());

        let orientation_without_resampling = Cli::try_parse_from([
            "eewctl",
            "waveform",
            "assemble",
            "--seedlink-protocol",
            "v4",
            "--stationxml",
            "snapshot.xml",
            "--metadata-provider-id",
            "metadata-provider",
            "--metadata-endpoint-id",
            "metadata-endpoint",
            "--metadata-session-id",
            "metadata-session",
            "--metadata-retrieved-utc-nanos",
            "1786672800000000000",
            "--metadata-source-url",
            "https://metadata.invalid/snapshot.xml",
            "--orient-zne",
            "--component-coherence",
            "--aggregate-health",
        ]);
        assert!(orientation_without_resampling.is_err());

        let without_correction = Cli::try_parse_from([
            "eewctl",
            "waveform",
            "assemble",
            "--seedlink-protocol",
            "v4",
            "--stationxml",
            "snapshot.xml",
            "--metadata-provider-id",
            "metadata-provider",
            "--metadata-endpoint-id",
            "metadata-endpoint",
            "--metadata-session-id",
            "metadata-session",
            "--metadata-retrieved-utc-nanos",
            "1786672800000000000",
            "--metadata-source-url",
            "https://metadata.invalid/snapshot.xml",
            "--resample-hz",
            "50",
            "--orient-zne",
        ]);
        assert!(without_correction.is_err());

        let with_correction = Cli::try_parse_from([
            "eewctl",
            "waveform",
            "assemble",
            "--seedlink-protocol",
            "v4",
            "--stationxml",
            "snapshot.xml",
            "--metadata-provider-id",
            "metadata-provider",
            "--metadata-endpoint-id",
            "metadata-endpoint",
            "--metadata-session-id",
            "metadata-session",
            "--metadata-retrieved-utc-nanos",
            "1786672800000000000",
            "--metadata-source-url",
            "https://metadata.invalid/snapshot.xml",
            "--filter-high-pass-hz",
            "0.5",
            "--filter-low-pass-hz",
            "20",
            "--filter-warmup-millis",
            "100",
            "--correct-response",
            "--resample-hz",
            "50",
            "--orient-zne",
            "--component-coherence",
            "--aggregate-health",
        ]);
        assert!(with_correction.is_ok());
    }

    fn seedlink_v4_frame(sequence: u64, payload: &[u8]) -> Result<Vec<u8>> {
        let station = b"XF_DIF01";
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"SE");
        bytes.push(b'3');
        bytes.push(b'D');
        bytes.extend_from_slice(&u32::try_from(payload.len())?.to_le_bytes());
        bytes.extend_from_slice(&sequence.to_le_bytes());
        bytes.push(u8::try_from(station.len())?);
        bytes.extend_from_slice(station);
        bytes.extend_from_slice(payload);
        Ok(bytes)
    }

    fn component_miniseed(channel: &str) -> Result<Vec<u8>> {
        Ok(encode(
            &MseedRecord::new_v3()
                .with_nslc("XF", "DIF01", "00", channel)
                .with_start_time(NanoTime {
                    year: 2026,
                    day: 226,
                    hour: 1,
                    minute: 2,
                    second: 3,
                    nanosecond: 400_000_000,
                })
                .with_sample_rate(100.0)
                .with_encoding(EncodingFormat::Int32)
                .with_samples(Samples::Int(vec![1, -2, 3, -4])),
        )?)
    }

    fn component_channel_xml(code: &str, azimuth: u16, dip: i16) -> String {
        format!(
            r#"<Channel code="{code}" locationCode="00" startDate="2026-08-14T01:02:03Z">
  <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
  <Depth>1</Depth><Azimuth>{azimuth}</Azimuth><Dip>{dip}</Dip><SampleRate>100</SampleRate>
  <Response><InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
    <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
  </InstrumentSensitivity><Stage number="1"><PolesZeros>
    <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
    <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
    <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency>
    <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
    <Zero number="1"><Real>0</Real><Imaginary>0</Imaginary></Zero>
    <Pole number="2"><Real>-1</Real><Imaginary>-1</Imaginary></Pole>
    <Pole number="3"><Real>-1</Real><Imaginary>1</Imaginary></Pole>
  </PolesZeros><StageGain><Value>2000</Value><Frequency>1</Frequency></StageGain></Stage></Response>
</Channel>"#
        )
    }

    fn component_stationxml() -> String {
        let channels = [
            component_channel_xml("HHZ", 0, -90),
            component_channel_xml("HHN", 0, 0),
            component_channel_xml("HHE", 90, 0),
        ]
        .join("");
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>eewctl-component-fixture</Source><Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="DIF01" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>{channels}
    </Station>
  </Network>
</FDSNStationXML>"#
        )
    }

    fn write_test_config(path: &Path, capture_directory: &Path) -> Result<()> {
        let toml_capture_path = capture_directory
            .display()
            .to_string()
            .replace('\\', "\\\\");
        std::fs::write(
            path,
            format!(
                r#"schema_version = 1
[runtime]
channel_capacity = 2
[capture]
max_payload_bytes = 1048576
[capture.data_directory]
kind = "absolute"
path = "{toml_capture_path}"
[provider]
enabled = false
"#
            ),
        )?;
        Ok(())
    }

    #[tokio::test]
    async fn normalization_command_reaches_verified_capture_and_stationxml() -> Result<()> {
        let temporary = TempDir::new()?;
        let capture_directory = temporary.path().join("capture");
        let storage = Arc::new(FilesystemCaptureStorage::new(&capture_directory)?);
        let raw = RawTransportRecord::new(
            RawRecordMetadata::new(
                RecordIdentity::new(
                    ProviderId::new("fixture-provider")?,
                    EndpointId::new("seedlink4+tls://fixture.invalid:18000")?,
                    TransportSessionId::new("fixture-session")?,
                    SourceIdentity::new("SEEDLINK:XF_DIF01:00HH?.D", "SEEDLINK:XF_DIF01:00HH?.D")?,
                    RecordSequence::new(42)?,
                ),
                ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                    1_786_669_324_000_000_000,
                )?),
                MonotonicTimestamp::from_nanos(42),
                EvidenceClass::SyntheticFaultInjection,
            ),
            seedlink_v4_frame(42, V3_INT16_MINISEED)?,
        )?;
        CaptureWriter::new(storage).capture(&raw)?;

        let stationxml = temporary.path().join("snapshot.xml");
        std::fs::write(
            &stationxml,
            br#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>eewctl-fixture</Source>
  <Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="DIF01" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2026-08-14T01:02:03.4Z" endDate="2026-08-14T01:02:03.45Z">
        <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
        <Depth>1</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response><InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
          <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
        </InstrumentSensitivity></Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#,
        )?;

        let config_path = temporary.path().join("config.toml");
        let toml_capture_path = capture_directory
            .display()
            .to_string()
            .replace('\\', "\\\\");
        std::fs::write(
            &config_path,
            format!(
                r#"schema_version = 1
[runtime]
channel_capacity = 2
[capture]
max_payload_bytes = 1048576
[capture.data_directory]
kind = "absolute"
path = "{toml_capture_path}"
[provider]
enabled = false
"#
            ),
        )?;

        let cli = Cli {
            json: false,
            config: config_path,
            command: Command::Waveform {
                command: WaveformCommand::Normalize {
                    capture_dir: None,
                    record_id: None,
                    seedlink_protocol: SeedLinkProtocolCli::V4,
                    stationxml,
                    stationxml_admission: super::StationXmlAdmissionCli::LegacyV2,
                    metadata_provider_id: "metadata-provider".to_owned(),
                    metadata_endpoint_id: "metadata-endpoint".to_owned(),
                    metadata_session_id: "metadata-session".to_owned(),
                    metadata_retrieved_utc_nanos: 1_786_672_800_000_000_000,
                    metadata_source_url: "https://metadata.invalid/fdsnws/station/1/query"
                        .to_owned(),
                },
            },
        };
        assert!(matches!(run(&cli).await?, CommandStatus::Success));
        Ok(())
    }

    #[tokio::test]
    async fn assembly_command_reaches_three_verified_components() -> Result<()> {
        let temporary = TempDir::new()?;
        let capture_directory = temporary.path().join("component-capture");
        let storage = Arc::new(FilesystemCaptureStorage::new(&capture_directory)?);
        let writer = CaptureWriter::new(storage);
        for (index, channel) in ["HHE", "HHZ", "HHN"].into_iter().enumerate() {
            let sequence = 200 + u64::try_from(index)?;
            let raw = RawTransportRecord::new(
                RawRecordMetadata::new(
                    RecordIdentity::new(
                        ProviderId::new("fixture-provider")?,
                        EndpointId::new("seedlink4+tls://fixture.invalid:18000")?,
                        TransportSessionId::new("fixture-session")?,
                        SourceIdentity::new(
                            "SEEDLINK:XF_DIF01:00HH?.D",
                            "SEEDLINK:XF_DIF01:00HH?.D",
                        )?,
                        RecordSequence::new(sequence)?,
                    ),
                    ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                        1_786_669_324_000_000_000 + i64::try_from(index)?,
                    )?),
                    MonotonicTimestamp::from_nanos(sequence),
                    EvidenceClass::SyntheticFaultInjection,
                ),
                seedlink_v4_frame(sequence, &component_miniseed(channel)?)?,
            )?;
            writer.capture(&raw)?;
        }

        let stationxml = temporary.path().join("components.xml");
        std::fs::write(&stationxml, component_stationxml())?;
        let config_path = temporary.path().join("config.toml");
        write_test_config(&config_path, &capture_directory)?;
        let cli = Cli {
            json: false,
            config: config_path,
            command: Command::Waveform {
                command: WaveformCommand::Assemble {
                    capture_dir: None,
                    seedlink_protocol: SeedLinkProtocolCli::V4,
                    stationxml,
                    stationxml_admission: super::StationXmlAdmissionCli::LegacyV2,
                    metadata_provider_id: "metadata-provider".to_owned(),
                    metadata_endpoint_id: "metadata-endpoint".to_owned(),
                    metadata_session_id: "metadata-session".to_owned(),
                    metadata_retrieved_utc_nanos: 1_786_672_800_000_000_000,
                    metadata_source_url: "https://metadata.invalid/components.xml".to_owned(),
                    reorder_window_millis: 250,
                    max_records: 3,
                    max_span_seconds: 1,
                    max_pending_records: 3,
                    max_pending_windows: 3,
                    max_windows_per_record: 1,
                    filter_high_pass_hz: Some(0.5),
                    filter_low_pass_hz: Some(20.0),
                    filter_warmup_millis: Some(100),
                    correct_response: true,
                    resample_hz: Some(50),
                    orient_zne: true,
                    component_coherence: true,
                    aggregate_health: true,
                },
            },
        };
        assert!(matches!(run(&cli).await?, CommandStatus::Success));
        Ok(())
    }
}
