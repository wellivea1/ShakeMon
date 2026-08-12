use std::{
    env,
    ffi::{OsStr, OsString},
    fmt,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

mod provider_audit;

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
        "ci" if arguments.next().is_none() => {
            run_check(&root)?;
            run_repository_lints(&root)
        }
        "provider-audit" => provider_audit::run(&root, arguments),
        _ => Err(TaskError::Usage),
    }
}

fn run_fmt(root: &Path) -> Result<(), TaskError> {
    run_command(root, cargo(), ["fmt", "--all", "--", "--check"], &[])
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
    )?;
    run_command(root, python(), ["tools/check_docs.py"], &[])
}

fn run_deny(root: &Path) -> Result<(), TaskError> {
    run_command(root, cargo(), ["deny", "check"], &[])
}

fn run_check(root: &Path) -> Result<(), TaskError> {
    run_fmt(root)?;
    run_lint(root)?;
    run_test(root)?;
    run_docs(root)?;
    run_deny(root)
}

fn run_repository_lints(root: &Path) -> Result<(), TaskError> {
    run_command(root, OsString::from("uv"), ["sync", "--locked"], &[])?;
    run_command(
        root,
        OsString::from("uv"),
        ["run", "ruff", "format", "--check", "."],
        &[],
    )?;
    run_command(
        root,
        OsString::from("uv"),
        ["run", "ruff", "check", "."],
        &[],
    )?;
    run_command(
        root,
        OsString::from("uv"),
        ["run", "mypy", "--strict", "tools"],
        &[],
    )?;
    run_command(root, OsString::from("uv"), ["run", "pytest"], &[])?;
    run_command(root, OsString::from("typos"), ["--format", "brief"], &[])?;
    run_command(
        root,
        npm(),
        [
            "exec",
            "--yes",
            "--package=markdownlint-cli2@0.23.2",
            "--",
            "markdownlint-cli2",
            "**/*.md",
            "#target/**",
            "#FULL_PLAN.md",
        ],
        &[],
    )?;
    run_command(
        root,
        OsString::from("actionlint"),
        std::iter::empty::<&str>(),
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

fn python() -> OsString {
    env::var_os("PYTHON").unwrap_or_else(|| OsString::from("python"))
}

#[cfg(target_os = "windows")]
fn npm() -> OsString {
    OsString::from("npm.cmd")
}

#[cfg(not(target_os = "windows"))]
fn npm() -> OsString {
    OsString::from("npm")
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
}

impl TaskError {
    fn exit_code(&self) -> i32 {
        match self {
            Self::CommandFailed { status, .. } => status.code().unwrap_or(1),
            Self::Usage | Self::WorkspaceRoot | Self::Io(_, _) | Self::Spawn { .. } => 2,
            Self::Audit(_) => 1,
        }
    }
}

impl fmt::Display for TaskError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => {
                formatter.write_str("usage: cargo xtask <fmt|lint|test|docs|deny|check|ci> | cargo xtask provider-audit <earthscope-preflight|earthscope-inventory> --output <path>")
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
        }
    }
}
