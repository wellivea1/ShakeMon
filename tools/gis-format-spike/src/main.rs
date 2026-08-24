//! Command-line entry point for the offline GIS-3 comparison.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "eew-gis-format-spike")]
#[command(about = "Deterministic offline GIS package comparison")]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Emit the registered logical fixture receipt.
    FixtureReceipt,
    /// Build deterministic candidate files and an inventory.
    Build {
        /// Directory that must not already contain candidate outputs.
        #[arg(long)]
        output: PathBuf,
        /// Exact bundled context package.
        #[arg(
            long,
            default_value = "assets/map-context/natural-earth-v5.1.2/context-v1.json"
        )]
        real_package: PathBuf,
        /// Exact bundled context manifest.
        #[arg(
            long,
            default_value = "assets/map-context/natural-earth-v5.1.2/manifest-v1.json"
        )]
        real_manifest: PathBuf,
        /// Exact bundled context style.
        #[arg(
            long,
            default_value = "assets/map-context/natural-earth-v5.1.2/style-v1.json"
        )]
        real_style: PathBuf,
    },
    /// Verify and benchmark exact candidate files.
    Evaluate {
        /// Directory produced by `build`.
        #[arg(long)]
        input: PathBuf,
        /// New ignored work directory for isolated builds and fresh-process receipts.
        #[arg(long)]
        work: PathBuf,
        /// Machine-readable result path; must not already exist.
        #[arg(long)]
        output: PathBuf,
    },
    /// Run the deterministic malformed-input corpus.
    Faults {
        /// Directory produced by `build`.
        #[arg(long)]
        input: PathBuf,
        /// New ignored working directory for the generated deterministic corpus.
        #[arg(long)]
        work: PathBuf,
        /// Machine-readable result path; must not already exist.
        #[arg(long)]
        output: PathBuf,
    },
    /// Internal fresh-process probe used only by the fault runner.
    #[cfg(feature = "fault-harness")]
    #[command(hide = true)]
    FaultProbe {
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        receipt: PathBuf,
        #[arg(long, default_value = "open_decode")]
        action: String,
        #[arg(long)]
        cancel_at: Option<String>,
        #[arg(long)]
        ready: Option<PathBuf>,
        #[arg(long)]
        continue_file: Option<PathBuf>,
        #[arg(long)]
        root: Option<PathBuf>,
        #[arg(long)]
        member: Option<PathBuf>,
    },
}

fn main() -> anyhow::Result<()> {
    let arguments = Arguments::parse();
    match arguments.command {
        Command::FixtureReceipt => {
            let receipt = eew_gis_format_spike::fixture::synthetic_receipt()?;
            serde_json::to_writer_pretty(std::io::stdout().lock(), &receipt)?;
        }
        Command::Build {
            output,
            real_package,
            real_manifest,
            real_style,
        } => eew_gis_format_spike::report::build_all(
            &output,
            &real_package,
            &real_manifest,
            &real_style,
        )?,
        Command::Evaluate {
            input,
            work,
            output,
        } => {
            eew_gis_format_spike::report::evaluate_all(&input, &work, &output)?;
        }
        Command::Faults {
            input,
            work,
            output,
        } => {
            eew_gis_format_spike::report::run_faults(&input, &work, &output)?;
        }
        #[cfg(feature = "fault-harness")]
        Command::FaultProbe {
            input,
            receipt,
            action,
            cancel_at,
            ready,
            continue_file,
            root,
            member,
        } => {
            eew_gis_format_spike::faults::run_probe(
                &input,
                &receipt,
                &action,
                cancel_at.as_deref(),
                ready.as_deref(),
                continue_file.as_deref(),
                root.as_deref(),
                member.as_deref(),
            )?;
        }
    }
    Ok(())
}
