use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

use xtask::TaskError;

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
mod exact_repeat_fuzz;
mod exp0018_public_fixture;
mod fuzz_smoke;
mod gates;
mod map_context_package;
mod map_context_source;
mod miniseed_differential;
mod parser_caller_limits;
mod parser_limit_dispositions;
mod parser_security_review_scope;
mod perf;
mod provenance;
mod provider_audit;
mod raw_capture_activation_fuzz;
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
            // Reject cheap spelling/workflow/TOML failures before expensive suites.
            run_repository_lints(&root)?;
            run_check(&root)?;
            run_python_quality(&root)
        }
        "alpha" => alpha::run(&root, arguments),
        "provider-audit" => provider_audit::run(&root, arguments),
        "rt0-reference-host" => xtask::run_rt0_reference_host(&root, arguments),
        "completion-status" => completion_status::run(&root, arguments),
        "fuzz" => fuzz_smoke::run(&root, arguments),
        "provenance" => provenance::run(&root, arguments),
        "workload" => workload::run(&root, arguments),
        "gates" => gates::run(&root, arguments),
        "map-context" => map_context_source::run(&root, arguments),
        "parser-limit-dispositions" => parser_limit_dispositions::run(&root, arguments),
        "parser-security-review-scope" => parser_security_review_scope::run(&root, arguments),
        "perf" => perf::run(&root, arguments),
        "miniseed-differential" => miniseed_differential::run(&root, arguments),
        "exp0018-qualified-count-domain-public-fixture" => {
            exp0018_public_fixture::run(&root, arguments)
        }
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
    // Strict Clippy type-checks these same targets/features. A separate check
    // repeats the compiler work without adding coverage.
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
    // Match the test/Rustdoc feature set, reusing their dependency artifacts.
    run_command(
        root,
        cargo(),
        ["test", "--workspace", "--all-features", "--doc"],
        &[],
    )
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
    run_command(root, cargo(), ["deny", "--locked", "check"], &[])?;
    run_command(
        root,
        cargo(),
        [
            "deny",
            "--manifest-path",
            "fuzz/Cargo.toml",
            "--locked",
            "check",
        ],
        &[],
    )
}

fn run_check(root: &Path) -> Result<(), TaskError> {
    run_fmt(root)?;
    // Advisory failures should precede the expensive compiler/conformance run.
    run_deny(root)?;
    run_lint(root)?;
    run_test(root)?;
    miniseed_differential::verify_committed(root)?;
    parser_limit_dispositions::verify_committed(root)?;
    let fuzz_report = fuzz_smoke::verify_committed(root)?;
    parser_security_review_scope::verify_committed(root, &fuzz_report)?;
    map_context_package::verify_bundled_natural_earth(root)?;
    run_docs(root)?;
    fuzz_smoke::write_report(&fuzz_report)
}

fn run_python_quality(root: &Path) -> Result<(), TaskError> {
    let reference_root = root.join("research/eew-reference");
    let current_executable = env::current_exe()
        .map_err(|source| TaskError::Io("resolve current xtask executable", source))?;
    let environment = [
        (
            OsString::from("UV_PYTHON_DOWNLOADS"),
            OsString::from("never"),
        ),
        (
            OsString::from("EEW_XTASK_EXECUTABLE"),
            current_executable.into_os_string(),
        ),
    ];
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
