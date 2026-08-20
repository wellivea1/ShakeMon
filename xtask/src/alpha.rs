//! `cargo xtask alpha`: the one command that starts the historical alpha.
//!
//! Campaign section 8.4 asks that a user be able to launch the backend and the
//! console with one command. Two processes are still two processes — the
//! daemon must outlive the console, which is the whole point of the split — so
//! this starts the daemon, waits for it to be listening, starts the console,
//! and stops the daemon when the console exits.
//!
//! That last part is the reason this is not a shell script in the README. A
//! user who closes the console and leaves a daemon holding a named pipe cannot
//! start the alpha again, and the failure they see is "access is denied" on a
//! pipe they did not know existed.

use std::{
    ffi::OsString,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

use crate::{TaskError, cargo};

/// How long to let the daemon settle before deciding it started.
///
/// The daemon binds its endpoint synchronously at startup, so a daemon that
/// could not bind has already exited by the time this elapses. Waiting longer
/// would not learn anything more, and the console retries regardless.
const SETTLE: Duration = Duration::from_millis(600);

/// Starts the backend and the console together.
///
/// # Errors
///
/// Returns [`TaskError`] when either process cannot be built or started, or
/// when the console exits with a failure.
pub fn run(root: &Path, mut arguments: impl Iterator<Item = OsString>) -> Result<(), TaskError> {
    let session = arguments.next();
    if arguments.next().is_some() {
        return Err(TaskError::Usage);
    }

    // Built first, both of them, so a compile error appears once and before
    // anything is running. Starting the daemon and then failing to build the
    // console would leave a daemon nobody asked for.
    build(root, "eewd")?;
    build(root, "eew-console")?;

    let mut daemon = spawn_daemon(root)?;
    if !started(&mut daemon) {
        // The daemon exited during startup, which means it could not bind and
        // has already said why. Starting a console that can never connect would
        // bury that message under a window.
        return Err(TaskError::Spawn {
            program: OsString::from("eewd"),
            source: std::io::Error::other("the backend exited during startup"),
        });
    }

    let console = run_console(root, session.as_deref());

    // The daemon is ours, so we stop it. A console that exits leaving a daemon
    // holding the endpoint makes the next launch fail on a pipe the user does
    // not know about.
    stop(&mut daemon);
    console
}

fn build(root: &Path, package: &str) -> Result<(), TaskError> {
    crate::run_command(root, cargo(), ["build", "-p", package], &[])
}

fn spawn_daemon(root: &Path) -> Result<Child, TaskError> {
    Command::new(cargo())
        .current_dir(root)
        .args(["run", "-q", "-p", "eewd", "--", "--serve"])
        // Inherited, so a user sees why the backend refused to start rather
        // than a console that never connects.
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|error| TaskError::Spawn {
            program: OsString::from("eewd"),
            source: error,
        })
}

/// Whether the daemon is still running after settling.
///
/// Liveness rather than a connection test: opening the endpoint here would
/// consume a pipe instance the console then could not have. A daemon that
/// failed to bind has already exited and printed why.
fn started(daemon: &mut Child) -> bool {
    thread::sleep(SETTLE);
    matches!(daemon.try_wait(), Ok(None))
}

fn run_console(root: &Path, session: Option<&std::ffi::OsStr>) -> Result<(), TaskError> {
    let mut arguments: Vec<OsString> = ["run", "-q", "-p", "eew-console"]
        .iter()
        .map(OsString::from)
        .collect();
    if let Some(session) = session {
        arguments.push(OsString::from("--"));
        arguments.push(OsString::from("--session"));
        arguments.push(session.to_owned());
    }
    crate::run_command(root, cargo(), arguments, &[])
}

fn stop(daemon: &mut Child) {
    // Killed rather than signalled: there is no portable graceful stop, the
    // daemon holds no unflushed state, and leaving it running is the failure
    // this function exists to prevent.
    drop(daemon.kill());
    drop(daemon.wait());
}
