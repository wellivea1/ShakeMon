//! Drives real archive records through the production detector-input chain.
//!
//! This is the Lane E reproduction harness. It takes a private corpus root, a
//! channel-object pattern with `@` standing in for the component code, and a
//! StationXML object, then walks every record through
//! `normalize_archive_record` and into `DetectorInputPipeline`.
//!
//! It reads paths given on the command line and embeds no data of its own, so
//! it stays outside the repository's payload rules while remaining the exact
//! reproduction for what the evidence report records.
//!
//! Usage:
//!
//! ```text
//! cargo run -p eew-core --example gate_a_spike -- //!     <corpus-root> "CIGSC__HN@___2017010" "stationxml/CI_GSC.xml"
//! ```
//!
//! `EEW_COMPONENT_DEADLINE_NANOS` overrides the component reorder window, which
//! the assembler caps at five seconds.

// A diagnostic harness reports to a terminal; that is the whole of its job. The
// workspace ban on printing exists to keep library code from writing to a
// stream its caller owns, which does not apply to an example binary.
#![allow(
    clippy::print_stdout,
    reason = "a diagnostic harness reports to stdout"
)]
use std::{collections::BTreeMap, error::Error, fs, path::PathBuf, sync::Arc};

use eew_capture::{CaptureWriter, FilesystemCaptureStorage};
use eew_core::{
    ArchiveOrigin, ArchiveRecordWalker, CanonicalOrientationConfig, CausalPassbandConfig,
    CausalResamplingConfig, ComponentAssemblyConfig, ComponentCoherenceConfig,
    DetectorInputPipeline, DetectorInputPipelineConfig, ManualClock, WaveformHealthConfig,
    normalize_archive_record,
};
use eew_domain::{
    DurationNanos, EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp,
    TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};

const MAX_RECORDS_PER_CHANNEL: u64 = 400;

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let (Some(root), Some(station), Some(xml)) =
        (arguments.next(), arguments.next(), arguments.next())
    else {
        return Err(
            "usage: gate_a_spike <corpus-root> <channel-pattern-with-@> <stationxml-object>".into(),
        );
    };
    let root = PathBuf::from(root);

    let xml_bytes = fs::read(root.join(&xml))?;
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("scedc-pds")?,
        EndpointId::new("ARCHIVE:stationxml")?,
        TransportSessionId::new("spike")?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_483_920_000_000_000_000)?),
        "https://scedc-pds.s3.us-west-2.amazonaws.com/FDSNstationXML",
    )?;
    let snapshot = admit_stationxml(&xml_bytes, provenance, StationXmlLimits::default())?;
    let snapshots = [&snapshot];

    let scratch = tempfile::tempdir()?;
    let writer = CaptureWriter::new(Arc::new(FilesystemCaptureStorage::new(
        scratch.path().to_path_buf(),
    )?));

    // Normalize every channel, then interleave by record start time so the
    // pipeline sees the three components in the order a live stream would.
    let mut all = Vec::new();
    for suffix in ["Z", "N", "E"] {
        let key = station.replace('@', suffix);
        let object = fs::read(root.join("continuous_waveforms").join(format!("{key}.ms")))?;
        let origin = ArchiveOrigin {
            provider: "scedc-pds".to_owned(),
            endpoint: "scedc-pds".to_owned(),
            object_key: key.clone(),
            // One acquisition authorized all three objects, so they share a
            // session. Giving each channel its own made the assembler see three
            // separate sessions and never group them into a component set.
            receipt_sha256: "0".repeat(64),
        };
        let mut walker = ArchiveRecordWalker::new(&object);
        let mut taken = 0_u64;
        while let Some(next) = walker.next_record() {
            let (ordinal, bytes) = next?;
            if taken >= MAX_RECORDS_PER_CHANNEL {
                break;
            }
            taken += 1;
            let record = normalize_archive_record(
                &writer,
                &origin,
                bytes,
                ordinal,
                MiniSeedLimits::default(),
                &snapshots,
            )?;
            all.push(record);
        }
        println!("{key}: normalized {taken} records");
    }

    all.sort_by_key(|record| record.admitted_miniseed().start_time_utc().unix_nanos());
    println!("interleaved {} records", all.len());
    // How long a component window would have to wait: the interval between
    // consecutive records on one channel, since a window needs one from each.
    let mut per_channel: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for record in &all {
        per_channel
            .entry(
                record
                    .admitted_miniseed()
                    .source()
                    .source()
                    .canonical()
                    .to_owned(),
            )
            .or_default()
            .push(record.admitted_miniseed().start_time_utc().unix_nanos());
    }
    for (channel, starts) in &per_channel {
        let mut gaps: Vec<i64> = starts.windows(2).map(|pair| pair[1] - pair[0]).collect();
        gaps.sort_unstable();
        if gaps.is_empty() {
            continue;
        }
        // Milliseconds via integer division, then a narrow conversion: a
        // cadence is a handful of seconds, so the value is exact in f64 long
        // before any mantissa concern.
        let seconds = |nanos: i64| f64::from(i32::try_from(nanos / 1_000_000).unwrap_or(i32::MAX));
        let median = seconds(gaps[gaps.len() / 2]) / 1_000.0;
        let worst = seconds(gaps[gaps.len() - 1]) / 1_000.0;
        println!("  {channel:<24} record cadence median {median:.2} s, max {worst:.2} s");
    }
    // Do real samples land on a UTC-second grid? ADR-0034 decision 5 assumes a
    // sample instant is an exact multiple of the period since the epoch.
    let mut offsets: BTreeMap<i64, usize> = BTreeMap::new();
    for record in &all {
        let start = record.admitted_miniseed().start_time_utc().unix_nanos();
        let period = 10_000_000_i64; // 100 Hz
        offsets
            .entry(start.rem_euclid(1_000_000_000) % period)
            .and_modify(|count| *count += 1)
            .or_insert(1);
    }
    println!("  sub-sample offsets from the UTC second (100 Hz period 10 ms):");
    for (offset, count) in offsets.iter().take(8) {
        println!("    {offset:>12} ns : {count} records");
    }
    println!("    distinct offsets: {}", offsets.len());
    // Do the three components share a phase? They are sampled by one digitizer
    // clock, so they should -- and if they do, a per-instrument grid works
    // where a UTC-anchored one cannot.
    let mut per_channel_offsets: BTreeMap<String, BTreeMap<i64, usize>> = BTreeMap::new();
    for record in &all {
        let admitted = record.admitted_miniseed();
        let start = admitted.start_time_utc().unix_nanos();
        *per_channel_offsets
            .entry(admitted.source().source().canonical().to_owned())
            .or_default()
            .entry(start.rem_euclid(1_000_000_000) % 10_000_000)
            .or_default() += 1;
    }
    for (channel, counts) in &per_channel_offsets {
        let modal = counts.iter().max_by_key(|(_, count)| **count);
        if let Some((offset, count)) = modal {
            println!("    {channel:<24} modal phase {offset} ns ({count} records)");
        }
    }

    // How many records share an exact (start, end) boundary pair? That is the
    // window key, so it is the only thing that can put two components in one
    // window.
    let mut boundary_pairs: BTreeMap<(i64, i64), usize> = BTreeMap::new();
    for record in &all {
        let admitted = record.admitted_miniseed();
        *boundary_pairs
            .entry((
                admitted.start_time_utc().unix_nanos(),
                admitted.expected_next_sample_time_utc().unix_nanos(),
            ))
            .or_default() += 1;
    }
    let mut shared_by = BTreeMap::new();
    for count in boundary_pairs.values() {
        *shared_by.entry(*count).or_insert(0_usize) += 1;
    }
    println!("  exact (start,end) pairs shared by N records:");
    for (components, pairs) in &shared_by {
        println!("    {components} record(s): {pairs} distinct boundary pairs");
    }
    // And how many records merely OVERLAP a record on each other channel?
    for record in all.iter().take(0) {
        let admitted = record.admitted_miniseed();
        println!(
            "  {:<24} start={} samples={}",
            admitted.source().source().canonical(),
            admitted.start_time_utc().unix_nanos(),
            admitted.samples().len(),
        );
    }

    let config = DetectorInputPipelineConfig::new(
        ComponentAssemblyConfig::new(
            std::env::var("EEW_COMPONENT_DEADLINE_NANOS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(250_000_000),
            512,
            2_048,
            64,
            32,
            128,
            512,
        )?,
        WaveformHealthConfig::default(),
        CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 64, 4_096)?,
        CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?,
        CanonicalOrientationConfig::bounded(),
        ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
    );
    let mut pipeline = DetectorInputPipeline::new(config);
    // The replay clock tracks record time. A frozen clock never expires the
    // bounded component deadline, so pending records accumulate until the
    // assembler refuses them -- which is what a first run of this spike did.
    let first_start = all.first().map_or(0, |record| {
        record.admitted_miniseed().start_time_utc().unix_nanos()
    });
    let clock = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(first_start)?),
        MonotonicTimestamp::from_nanos(0),
    );
    let mut clock_at = first_start;

    let mut frames = 0_usize;
    let mut unavailable_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    for record in &all {
        // Advance to the record's START, not its end. Three channels record
        // the same instant, so their records share a start time and must share
        // a clock instant; advancing to the end closed each window before its
        // siblings arrived and every frame came out with one component.
        let record_start = record.admitted_miniseed().start_time_utc().unix_nanos();
        if record_start > clock_at {
            clock.advance(DurationNanos::from_nanos(u64::try_from(
                record_start - clock_at,
            )?))?;
            clock_at = record_start;
        }
        match pipeline.ingest(record, &clock) {
            Ok(result) => {
                for frame in result.frames() {
                    frames += 1;
                    if frame.orientation().canonical().is_none() {
                        let summary = frame.orientation().summary();
                        *unavailable_reasons
                            .entry(format!("{:?}", summary.availability))
                            .or_default() += 1;
                    }
                }
            }
            Err(error) => {
                *errors.entry(format!("{error}")).or_default() += 1;
                if pipeline.is_poisoned() {
                    println!("pipeline poisoned; stopping");
                    break;
                }
            }
        }
    }
    let stats = pipeline.statistics();
    println!("detector frames emitted: {frames}");
    println!("  available:   {}", stats.available_frames);
    println!("  unavailable: {}", stats.unavailable_frames);
    println!("  hard failures: {}", stats.hard_failures);
    println!("  poisoned: {}", stats.poisoned);
    for (reason, count) in unavailable_reasons.iter().take(4) {
        println!("  unavailable because: {count:>6}  {reason}");
    }
    if errors.is_empty() {
        println!("no pipeline errors");
    } else {
        println!("pipeline errors:");
        for (message, count) in errors.iter().take(5) {
            println!("  {count:>6}  {message}");
        }
    }
    Ok(())
}
