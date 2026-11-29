//! Shared automation boundaries used by the `xtask` CLI and sanitizer targets.

use std::{ffi::OsString, fmt, io, path::Path, process::ExitStatus};

mod rt0_control_fuzz;
mod rt0_reference_host_probe;
mod rt0_windows_host_verifier;

/// Runs the RT0 reference-host command family used by the repository CLI.
pub fn run_rt0_reference_host(
    workspace_root: &Path,
    arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    rt0_reference_host_probe::run(workspace_root, arguments)
}

/// Exercises the exact protected Windows-verifier private-input byte boundary.
pub fn exercise_rt0_windows_host_verifier_fuzz_input(data: &[u8]) {
    rt0_windows_host_verifier::exercise_fuzz_input(data);
}

/// Exercises the exact RT0 control-family byte boundaries.
pub fn exercise_rt0_control_fuzz_input(data: &[u8]) {
    rt0_control_fuzz::exercise_fuzz_input(data);
}

/// Error surface shared by the automation library and CLI.
#[derive(Debug)]
pub enum TaskError {
    Usage,
    WorkspaceRoot,
    Io(&'static str, io::Error),
    Spawn {
        program: OsString,
        source: io::Error,
    },
    CommandFailed {
        rendered: String,
        status: ExitStatus,
    },
    Audit(String),
    Provenance(String),
    Workload(String),
    Gates(String),
    Fuzz(String),
    Completion(String),
    CompletionIncomplete,
    Differential(String),
    Exp0018PublicFixture(String),
    Perf(String),
    MapContext(String),
    ParserLimitDisposition(String),
    ParserSecurityReviewScope(String),
    ReferenceHostProbe(String),
}

impl TaskError {
    /// Returns the process exit code used by the `xtask` CLI.
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::CommandFailed { status, .. } => status.code().unwrap_or(1),
            Self::Usage | Self::WorkspaceRoot | Self::Io(_, _) | Self::Spawn { .. } => 2,
            Self::Audit(_)
            | Self::Provenance(_)
            | Self::Workload(_)
            | Self::Gates(_)
            | Self::Fuzz(_)
            | Self::Completion(_)
            | Self::Differential(_)
            | Self::Exp0018PublicFixture(_)
            | Self::Perf(_)
            | Self::MapContext(_)
            | Self::ParserLimitDisposition(_)
            | Self::ParserSecurityReviewScope(_)
            | Self::ReferenceHostProbe(_)
            | Self::CompletionIncomplete => 1,
        }
    }
}

impl fmt::Display for TaskError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => {
                formatter
                    .write_str("completion status: cargo xtask completion-status [--json]\n")?;
                formatter.write_str("Cargo SBOM: cargo xtask provenance cargo-sbom <root|fuzz|gis-format-spike> [--verify-crate-cache] --output FILE\n")?;
                formatter
                    .write_str("Python SBOM: cargo xtask provenance python-sbom --output FILE\n")?;
                formatter.write_str("Source tar: cargo xtask provenance verify-source-tar COMMIT --archive FILE|-\n")?;
                formatter.write_str("RT0 host tools: cargo xtask rt0-reference-host probe --run-id ID --raw-root DIR --ledger-root DIR --output-root DIR --retention-root DIR --private-output ABSOLUTE.json --redacted-output internal/evidence/reports/FILE.json | cargo xtask rt0-reference-host verifier-identity | cargo xtask rt0-reference-host verify --baseline-result FILE.json --registration FILE.json --private-input ABSOLUTE.json --private-output ABSOLUTE.json --redacted-output internal/evidence/reports/FILE.json\n")?;
                formatter.write_str("usage: cargo xtask <fmt|lint|test|docs|deny|check|python|ci> | cargo xtask exp0018-qualified-count-domain-public-fixture --output ABSOLUTE_DIRECTORY | cargo xtask parser-limit-dispositions | cargo xtask parser-security-review-scope | cargo xtask fuzz smoke | cargo xtask map-context <verify-natural-earth --source-dir DIR|build-natural-earth --source-dir DIR --output-dir DIR|verify-bundled-natural-earth> | cargo xtask miniseed-differential <generate --output DIR|generate-v2 --output DIR|observe --oracle FILE --libmseed-source DIR --output FILE|observe-v2 --oracle FILE --libmseed-source DIR --output FILE|verify [--oracle FILE --libmseed-source DIR]|verify-v2 [--oracle FILE --libmseed-source DIR]|qualify-v2 --output ABSOLUTE.json|verify-qualification> | cargo xtask provider-audit <earthscope-preflight|earthscope-inventory> --output <path> | cargo xtask provider-audit <compare-inventory|compare-inventory-fixture> --registration <internal/audits/registration.json> --output <internal/evidence/reports/file.json> | cargo xtask provider-audit france-doc-clarification-v2 --registration <internal/audits/registration.json> --temporary-output <target/path> | cargo xtask provider-audit france-doc-clarification-v2-fixture --temporary-output <target/path> | cargo xtask provider-audit france-fdsn-station-metadata-v1 --registration <internal/audits/registration.json> --temporary-output <target/path> | cargo xtask provider-audit france-fdsn-station-metadata-v1-fixture --temporary-output <target/path> --result-output <target/file.json> | cargo xtask provider-audit france-seedlink-identity-v1 --registration <internal/audits/registration.json> --temporary-output <target/path> | cargo xtask provider-audit france-seedlink-identity-v1-fixture --temporary-output <target/path> | cargo xtask provider-audit france-seedlink-streams-info-v1 --registration <internal/audits/registration.json> --temporary-output <target/path> | cargo xtask provider-audit france-seedlink-streams-info-v1-fixture --temporary-output <target/path> --result-output <target/file.json> | cargo xtask provenance --output <internal/evidence/reports/file.json> | cargo xtask workload --input <internal/workloads/file.toml> --output <internal/evidence/reports/file.json> | cargo xtask gates --input <internal/gates/file.toml> --output <internal/evidence/reports/file.json>")
            }
            Self::WorkspaceRoot => formatter.write_str("could not resolve workspace root"),
            Self::Io(operation, source) => write!(formatter, "{operation}: {source}"),
            Self::Spawn { program, source } => {
                write!(
                    formatter,
                    "could not start `{}`: {source}",
                    program.to_string_lossy()
                )
            }
            Self::CommandFailed { rendered, status } => {
                write!(formatter, "`{rendered}` failed with {status}")
            }
            Self::Audit(message) => formatter.write_str(message),
            Self::Provenance(message) => formatter.write_str(message),
            Self::Workload(message) => formatter.write_str(message),
            Self::Gates(message) => formatter.write_str(message),
            Self::Fuzz(message) => formatter.write_str(message),
            Self::Completion(message) => formatter.write_str(message),
            Self::Differential(message) => formatter.write_str(message),
            Self::Exp0018PublicFixture(message) => formatter.write_str(message),
            Self::Perf(message) => formatter.write_str(message),
            Self::MapContext(message) => formatter.write_str(message),
            Self::ParserLimitDisposition(message) => formatter.write_str(message),
            Self::ParserSecurityReviewScope(message) => formatter.write_str(message),
            Self::ReferenceHostProbe(message) => formatter.write_str(message),
            Self::CompletionIncomplete => {
                formatter.write_str("software completion contract is not satisfied")
            }
        }
    }
}

impl std::error::Error for TaskError {}
