//! Acquire-only planning, bounded metadata observation, and private SCEDC corpus retrieval.
//!
//! Offline commands build and verify exact S3 object identities. `fetch-listings`
//! performs authenticated, rate-limited metadata-only S3 listings. `acquire` is
//! the only command that requests object payloads, and the acquisition module
//! itself proves that the canonical destination is outside every Git worktree.

mod scedc_manifest;

use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use anyhow::Result;
use clap::{Parser, Subcommand, ValueEnum};

use scedc_manifest::ObjectKindArg;

/// Product kinds a caller may restrict acquisition to.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum AcquireKind {
    ContinuousWaveform,
    Stationxml,
    YearCatalog,
}

impl AcquireKind {
    fn into_object_kind(self) -> ObjectKindArg {
        match self {
            Self::ContinuousWaveform => ObjectKindArg::ContinuousWaveform,
            Self::Stationxml => ObjectKindArg::StationXml,
            Self::YearCatalog => ObjectKindArg::YearCatalog,
        }
    }
}

use scedc_manifest::{
    acquire_from_manifest, admit_metadata, fetch_listings_to_directory, intersect_catalog,
    inventory_object, listings_from_path, plan_from_path, snapshot_from_paths, verify_from_path,
    write_create_new,
};

#[derive(Debug, Parser)]
#[command(
    name = "eew-scedc-manifest",
    version,
    about = "Build, observe, acquire, or verify a bounded SCEDC corpus manifest"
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
    /// Emit the bounded S3 listing requests a plan implies, without issuing them.
    Listings {
        /// Strict request JSON.
        #[arg(long)]
        request: PathBuf,
        /// Create this listing-plan path without replacing an existing file.
        /// When omitted, JSON is written to stdout.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Fetch the exact bounded S3 listing plan over authenticated HTTPS.
    ///
    /// This command retrieves listing XML metadata only. It never requests
    /// waveform, StationXML, catalog, phase, or other SCEDC object bodies.
    FetchListings {
        /// Strict request JSON, without an availability snapshot.
        #[arg(long)]
        request: PathBuf,
        /// Create this new directory after all listings and reconciliation pass.
        #[arg(long)]
        output_directory: PathBuf,
        /// Retain exact listing XML responses in the private output directory.
        #[arg(long, default_value_t = false)]
        retain_listing_bodies: bool,
    },
    /// Reconcile captured S3 listing responses into an availability snapshot.
    ///
    /// Consumes listing bodies captured elsewhere; issues no request itself.
    Snapshot {
        /// Strict request JSON, without an availability snapshot.
        #[arg(long)]
        request: PathBuf,
        /// Captured `ListObjectsV2` XML response. Repeat for each listing.
        #[arg(long = "listing", required = true)]
        listings: Vec<PathBuf>,
        /// When the listings were observed, as `YYYY-MM-DDTHH:MM:SSZ`.
        #[arg(long)]
        observed_at: String,
        /// Create this reconciliation-report path without replacing a file.
        /// When omitted, the report is written to stdout.
        #[arg(long)]
        output: Option<PathBuf>,
        /// Also write the resolved request, ready for `plan`.
        #[arg(long)]
        request_output: Option<PathBuf>,
    },
    /// Retrieve exact SCEDC object bodies named by a resolved manifest.
    ///
    /// This is the only command that requests object payloads. Every identity
    /// comes from the manifest; none is constructed here.
    Acquire {
        /// Transfer-ready manifest produced by `plan`.
        #[arg(long)]
        manifest: PathBuf,
        /// Existing private directory to hold payloads. It must be outside every
        /// Git worktree; source payloads are not redistributable.
        #[arg(long)]
        object_directory: PathBuf,
        /// Create this acquisition-receipt path without replacing a file.
        /// When omitted, the receipt is written to stdout.
        #[arg(long)]
        output: Option<PathBuf>,
        /// Stop after this many manifest objects.
        #[arg(long)]
        max_objects: Option<usize>,
        /// Restrict acquisition to one product kind.
        #[arg(long, value_enum)]
        kind: Option<AcquireKind>,
        /// Acquisition receipt from an earlier run of this same manifest.
        ///
        /// Required to reuse a payload that is already on disk. Without it a
        /// present file is neither reused nor overwritten: size and a freshly
        /// computed hash prove a file is consistent with itself, not that it is
        /// the object the manifest authorized.
        #[arg(long)]
        prior_receipt: Option<PathBuf>,
    },
    /// Admit every miniSEED record in one acquired object and report continuity.
    Inventory {
        /// Acquired miniSEED object.
        #[arg(long)]
        object: PathBuf,
        /// Create this inventory path without replacing a file.
        /// When omitted, JSON is written to stdout.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Admit an SCEDC StationXML object and resolve acquired waveforms to epochs.
    Metadata {
        /// Acquired StationXML object.
        #[arg(long)]
        stationxml: PathBuf,
        /// Acquired waveform object to join. Repeat for each channel.
        #[arg(long = "waveform")]
        waveforms: Vec<PathBuf>,
        /// Create this report path without replacing a file.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Screen the annual catalog against an acquired station-day window.
    Catalog {
        /// Acquired annual catalog object.
        #[arg(long)]
        catalog: PathBuf,
        /// Window start, as `YYYY-MM-DDTHH:MM:SSZ`.
        #[arg(long)]
        window_start: String,
        /// Window end (exclusive), as `YYYY-MM-DDTHH:MM:SSZ`.
        #[arg(long)]
        window_end: String,
        /// Ignore events beyond this epicentral distance.
        #[arg(long, default_value_t = 200.0)]
        max_distance_km: f64,
        /// Create this report path without replacing a file.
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
        Command::Listings { request, output } => {
            let bytes = listings_from_path(&request)?;
            if let Some(output) = output {
                write_create_new(&output, &bytes)?;
            } else {
                io::stdout().lock().write_all(&bytes)?;
            }
        }
        Command::FetchListings {
            request,
            output_directory,
            retain_listing_bodies,
        } => {
            let report =
                fetch_listings_to_directory(&request, &output_directory, retain_listing_bodies)?;
            io::stdout().lock().write_all(&report)?;
        }
        Command::Snapshot {
            request,
            listings,
            observed_at,
            output,
            request_output,
        } => {
            let (report, resolved) = snapshot_from_paths(&request, &listings, &observed_at)?;
            if let Some(request_output) = request_output {
                write_create_new(&request_output, &resolved)?;
            }
            if let Some(output) = output {
                write_create_new(&output, &report)?;
            } else {
                io::stdout().lock().write_all(&report)?;
            }
        }
        Command::Acquire {
            manifest,
            object_directory,
            output,
            max_objects,
            kind,
            prior_receipt,
        } => {
            let receipt = acquire_from_manifest(
                &manifest,
                &object_directory,
                max_objects,
                kind.map(AcquireKind::into_object_kind),
                prior_receipt.as_deref(),
            )?;
            if let Some(output) = output {
                write_create_new(&output, &receipt)?;
            } else {
                io::stdout().lock().write_all(&receipt)?;
            }
        }
        Command::Inventory { object, output } => {
            let bytes = inventory_object(&object)?;
            if let Some(output) = output {
                write_create_new(&output, &bytes)?;
            } else {
                io::stdout().lock().write_all(&bytes)?;
            }
        }
        Command::Metadata {
            stationxml,
            waveforms,
            output,
        } => {
            let bytes = admit_metadata(&stationxml, &waveforms)?;
            if let Some(output) = output {
                write_create_new(&output, &bytes)?;
            } else {
                io::stdout().lock().write_all(&bytes)?;
            }
        }
        Command::Catalog {
            catalog,
            window_start,
            window_end,
            max_distance_km,
            output,
        } => {
            let bytes = intersect_catalog(&catalog, &window_start, &window_end, max_distance_km)?;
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
