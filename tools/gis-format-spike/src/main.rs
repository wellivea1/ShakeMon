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
        /// Machine-readable result path; must not already exist.
        #[arg(long)]
        output: PathBuf,
    },
    /// Run the deterministic malformed-input corpus.
    Faults {
        /// Directory produced by `build`.
        #[arg(long)]
        input: PathBuf,
        /// Machine-readable result path; must not already exist.
        #[arg(long)]
        output: PathBuf,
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
        Command::Evaluate { input, output } => {
            eew_gis_format_spike::report::evaluate_all(&input, &output)?;
        }
        Command::Faults { input, output } => {
            eew_gis_format_spike::report::run_faults(&input, &output)?;
        }
    }
    Ok(())
}
