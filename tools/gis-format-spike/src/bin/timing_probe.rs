//! Fresh-process child for the registered GIS-3 timing evaluator.

use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(name = "eew-gis-timing-probe")]
#[command(about = "Internal fresh-process GIS-3 timing probe")]
struct Arguments {
    #[arg(long)]
    representation: String,
    #[arg(long)]
    fixture: String,
    #[arg(long)]
    mode: String,
    #[arg(long)]
    package: Option<PathBuf>,
    #[arg(long)]
    manifest: Option<PathBuf>,
    #[arg(long)]
    style: Option<PathBuf>,
    #[arg(long)]
    order: Option<String>,
    #[arg(long)]
    repetition: Option<u8>,
    #[arg(long)]
    receipt: PathBuf,
    #[arg(long)]
    ready: Option<PathBuf>,
    #[arg(long)]
    continue_file: Option<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let arguments = Arguments::parse();
    eew_gis_format_spike::timing::run_probe(eew_gis_format_spike::timing::ProbeRequest {
        representation: arguments.representation.parse()?,
        fixture: arguments.fixture.parse()?,
        mode: arguments.mode.parse()?,
        package: arguments.package,
        manifest: arguments.manifest,
        style: arguments.style,
        order: arguments.order.map(|value| value.parse()).transpose()?,
        repetition: arguments.repetition,
        receipt: arguments.receipt,
        ready: arguments.ready,
        continue_file: arguments.continue_file,
    })
}
