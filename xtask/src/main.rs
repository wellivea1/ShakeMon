use std::{
    env,
    ffi::{OsStr, OsString},
    fmt,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

mod acquisition_exposure_fuzz;
mod alpha;
mod capture_fuzz;
mod capture_run_ledger_fuzz;
mod capture_v2_fuzz;
mod completion_status;
mod config_fuzz;
mod context_manifest_fuzz;
mod context_package_fuzz;
mod context_source_fuzz;
mod fuzz_smoke;
mod gates;
mod map_context_package;
mod map_context_source;
mod miniseed_differential;
mod perf;
mod provenance;
mod provider_audit;
mod raw_capture_activation_fuzz;
mod rt0_control_fuzz;
mod rt0_reference_host_probe;
mod rt0_windows_host_verifier;
mod stationxml_fuzz;
mod workload;

fn main() {
    let code = match run() {
        Ok(()) => 0,
        Err(error) => {
            let _write_result = writeln!(io::stderr().lock(), "xtask: {error}");
            error.exit_code()
        }
    };
    std::process::exit(code);
}

fn run() -> Result<(), TaskError> {
    let mut arguments = env::args_os();
    let _program = arguments.next();
    let task = arguments.next().ok_or(TaskError::Usage)?;
    let root = workspace_root()?;
    match task.to_string_lossy().as_ref() {
        "fmt" if arguments.next().is_none() => run_fmt(&root),
        "lint" if arguments.next().is_none() => run_lint(&root),
        "test" if arguments.next().is_none() => run_test(&root),
        "docs" if arguments.next().is_none() => run_docs(&root),
        "deny" if arguments.next().is_none() => run_deny(&root),
        "check" if arguments.next().is_none() => run_check(&root),
        "python" if arguments.next().is_none() => run_python_quality(&root),
        "ci" if arguments.next().is_none() => {
            run_check(&root)?;
            run_python_quality(&root)?;
            run_repository_lints(&root)
        }
        "alpha" => alpha::run(&root, arguments),
        "provider-audit" => provider_audit::run(&root, arguments),
        "rt0-reference-host" => rt0_reference_host_probe::run(&root, arguments),
        "completion-status" => completion_status::run(&root, arguments),
        "fuzz" => fuzz_smoke::run(&root, arguments),
        "provenance" => provenance::run(&root, arguments),
        "workload" => workload::run(&root, arguments),
        "gates" => gates::run(&root, arguments),
        "map-context" => map_context_source::run(&root, arguments),
        "perf" => perf::run(&root, arguments),
        "miniseed-differential" => miniseed_differential::run(&root, arguments),
        _ => Err(TaskError::Usage),
    }
}

fn run_fmt(root: &Path) -> Result<(), TaskError> {
    run_command(root, cargo(), ["fmt", "--all", "--", "--check"], &[])?;
    run_command(
        root,
        cargo(),
        ["fmt", "--manifest-path", "fuzz/Cargo.toml", "--", "--check"],
        &[],
    )
}

fn run_lint(root: &Path) -> Result<(), TaskError> {
    run_command(
        root,
        cargo(),
        ["check", "--workspace", "--all-targets", "--all-features"],
        &[],
    )?;
    run_command(
        root,
        cargo(),
        [
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--",
            "-D",
            "warnings",
        ],
        &[],
    )?;
    run_command(
        root,
        cargo(),
        [
            "check",
            "--manifest-path",
            "fuzz/Cargo.toml",
            "--all-targets",
            "--locked",
        ],
        &[],
    )?;
    run_command(
        root,
        cargo(),
        [
            "clippy",
            "--manifest-path",
            "fuzz/Cargo.toml",
            "--all-targets",
            "--locked",
            "--",
            "-D",
            "warnings",
        ],
        &[],
    )
}

fn run_test(root: &Path) -> Result<(), TaskError> {
    run_command(
        root,
        cargo(),
        [
            "nextest",
            "run",
            "--workspace",
            "--all-features",
            "--profile",
            "ci",
        ],
        &[],
    )?;
    run_command(root, cargo(), ["test", "--workspace", "--doc"], &[])
}

fn run_docs(root: &Path) -> Result<(), TaskError> {
    run_command(
        root,
        cargo(),
        ["doc", "--workspace", "--all-features", "--no-deps"],
        &[(
            OsString::from("RUSTDOCFLAGS"),
            OsString::from("-D warnings"),
        )],
    )
}

fn run_deny(root: &Path) -> Result<(), TaskError> {
    run_command(root, cargo(), ["deny", "check"], &[])?;
    run_command(
        root,
        cargo(),
        ["deny", "--manifest-path", "fuzz/Cargo.toml", "check"],
        &[],
    )
}

fn run_check(root: &Path) -> Result<(), TaskError> {
    run_fmt(root)?;
    run_lint(root)?;
    run_test(root)?;
    miniseed_differential::verify_committed(root)?;
    map_context_package::verify_bundled_natural_earth(root)?;
    run_docs(root)?;
    run_deny(root)?;
    run_fuzz_smoke(root)
}

fn run_fuzz_smoke(root: &Path) -> Result<(), TaskError> {
    fuzz_smoke::run(root, [OsString::from("smoke")].into_iter())
}

fn run_python_quality(root: &Path) -> Result<(), TaskError> {
    let reference_root = root.join("research/eew-reference");
    let environment = [(
        OsString::from("UV_PYTHON_DOWNLOADS"),
        OsString::from("never"),
    )];
    run_command(
        &reference_root,
        OsString::from("uv"),
        ["sync", "--offline", "--locked", "--all-extras"],
        &environment,
    )?;
    run_command(
        &reference_root,
        OsString::from("uv"),
        [
            "run",
            "--offline",
            "--locked",
            "--all-extras",
            "ruff",
            "format",
            "--check",
            ".",
        ],
        &environment,
    )?;
    run_command(
        &reference_root,
        OsString::from("uv"),
        [
            "run",
            "--offline",
            "--locked",
            "--all-extras",
            "ruff",
            "check",
            ".",
        ],
        &environment,
    )?;
    run_command(
        &reference_root,
        OsString::from("uv"),
        [
            "run",
            "--offline",
            "--locked",
            "--all-extras",
            "mypy",
            "--strict",
            "src/eew_reference",
            "tests",
        ],
        &environment,
    )?;
    run_command(
        &reference_root,
        OsString::from("uv"),
        [
            "run",
            "--offline",
            "--locked",
            "--all-extras",
            "pytest",
            "-m",
            "not requires_fdsn_stationxml_xsd",
        ],
        &environment,
    )
}

fn run_repository_lints(root: &Path) -> Result<(), TaskError> {
    run_command(root, OsString::from("typos"), ["--format", "brief"], &[])?;
    run_command(
        root,
        OsString::from("actionlint"),
        [".github/workflows/ci.yml"],
        &[],
    )?;
    run_command(
        root,
        OsString::from("taplo"),
        ["format", "--check", "--diff"],
        &[],
    )
}

fn run_command<I, S>(
    root: &Path,
    program: OsString,
    arguments: I,
    environment: &[(OsString, OsString)],
) -> Result<(), TaskError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let arguments: Vec<OsString> = arguments
        .into_iter()
        .map(|argument| argument.as_ref().to_os_string())
        .collect();
    let rendered = std::iter::once(program.to_string_lossy().into_owned())
        .chain(
            arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned()),
        )
        .collect::<Vec<_>>()
        .join(" ");
    writeln!(io::stdout().lock(), "> {rendered}")
        .map_err(|source| TaskError::Io("write command diagnostic", source))?;
    let mut command = Command::new(&program);
    command
        .args(&arguments)
        .current_dir(root)
        .envs(environment.iter().cloned());
    let status = command
        .status()
        .map_err(|source| TaskError::Spawn { program, source })?;
    if status.success() {
        Ok(())
    } else {
        Err(TaskError::CommandFailed { rendered, status })
    }
}

fn workspace_root() -> Result<PathBuf, TaskError> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .ok_or(TaskError::WorkspaceRoot)
}

fn cargo() -> OsString {
    env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

#[derive(Debug)]
enum TaskError {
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
    Perf(String),
    MapContext(String),
    ReferenceHostProbe(String),
}

impl TaskError {
    fn exit_code(&self) -> i32 {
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
            | Self::Perf(_)
            | Self::MapContext(_)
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
                formatter.write_str("RT0 host tools: cargo xtask rt0-reference-host probe --run-id ID --raw-root DIR --ledger-root DIR --output-root DIR --retention-root DIR --private-output ABSOLUTE.json --redacted-output internal/evidence/reports/FILE.json | cargo xtask rt0-reference-host verifier-identity | cargo xtask rt0-reference-host verify --baseline-result FILE.json --registration FILE.json --private-input ABSOLUTE.json --private-output ABSOLUTE.json --redacted-output internal/evidence/reports/FILE.json\n")?;
                formatter.write_str("usage: cargo xtask <fmt|lint|test|docs|deny|check|python|ci> | cargo xtask fuzz smoke | cargo xtask map-context <verify-natural-earth --source-dir DIR|build-natural-earth --source-dir DIR --output-dir DIR|verify-bundled-natural-earth> | cargo xtask miniseed-differential <generate --output DIR|observe --oracle FILE --libmseed-source DIR --output FILE|verify [--oracle FILE --libmseed-source DIR]> | cargo xtask provider-audit <earthscope-preflight|earthscope-inventory> --output <path> | cargo xtask provider-audit <compare-inventory|compare-inventory-fixture> --registration <internal/audits/registration.json> --output <internal/evidence/reports/file.json> | cargo xtask provider-audit france-doc-clarification-v2 --registration <internal/audits/registration.json> --temporary-output <target/path> | cargo xtask provider-audit france-doc-clarification-v2-fixture --temporary-output <target/path> | cargo xtask provider-audit france-fdsn-station-metadata-v1 --registration <internal/audits/registration.json> --temporary-output <target/path> | cargo xtask provider-audit france-fdsn-station-metadata-v1-fixture --temporary-output <target/path> --result-output <target/file.json> | cargo xtask provider-audit france-seedlink-identity-v1 --registration <internal/audits/registration.json> --temporary-output <target/path> | cargo xtask provider-audit france-seedlink-identity-v1-fixture --temporary-output <target/path> | cargo xtask provider-audit france-seedlink-streams-info-v1 --registration <internal/audits/registration.json> --temporary-output <target/path> | cargo xtask provider-audit france-seedlink-streams-info-v1-fixture --temporary-output <target/path> --result-output <target/file.json> | cargo xtask provenance --output <internal/evidence/reports/file.json> | cargo xtask workload --input <internal/workloads/file.toml> --output <internal/evidence/reports/file.json> | cargo xtask gates --input <internal/gates/file.toml> --output <internal/evidence/reports/file.json>")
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
            Self::Perf(message) => formatter.write_str(message),
            Self::MapContext(message) => formatter.write_str(message),
            Self::ReferenceHostProbe(message) => formatter.write_str(message),
            Self::CompletionIncomplete => {
                formatter.write_str("software completion contract is not satisfied")
            }
        }
    }
}
