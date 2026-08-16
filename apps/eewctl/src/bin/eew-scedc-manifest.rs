//! Acquire-only planning for the bounded SCEDC Gate A corpus.
//!
//! This binary performs no provider or AWS network access. It converts a strict
//! request into exact SCEDC S3 object identities and verifies deterministic
//! manifests before a separate acquisition implementation is allowed to run.

mod scedc_manifest;

use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use anyhow::Result;
use clap::{Parser, Subcommand};

use scedc_manifest::{plan_from_path, verify_from_path, write_create_new};

#[derive(Debug, Parser)]
#[command(
    name = "eew-scedc-manifest",
    version,
    about = "Build or verify a bounded SCEDC corpus manifest; performs no network access"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Build a deterministic plan from a strict JSON request.
    Plan {
        /// Strict request JSON.
        #[arg(long)]
        request: PathBuf,
        /// Create this manifest path without replacing an existing file.
        /// When omitted, JSON is written to stdout.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Rebuild a manifest from its embedded request and require exact equality.
    Verify {
        /// Manifest JSON produced by this tool.
        #[arg(long)]
        manifest: PathBuf,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let _diagnostic = writeln!(io::stderr().lock(), "error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    match Cli::parse().command {
        Command::Plan { request, output } => {
            let bytes = plan_from_path(&request)?;
            if let Some(output) = output {
                write_create_new(&output, &bytes)?;
            } else {
                io::stdout().lock().write_all(&bytes)?;
            }
        }
        Command::Verify { manifest } => {
            io::stdout()
                .lock()
                .write_all(&verify_from_path(&manifest)?)?;
        }
    }
    Ok(())
}
