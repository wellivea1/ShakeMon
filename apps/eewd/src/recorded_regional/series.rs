//! Run one recorded regional host across independently pinned, bounded files.

mod capture_epoch;
mod loss_journal;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use eew_capture::ImmutableObjectWriter;
use eew_core::{ClockReading, ManualClock};
use eew_ingest::{AdmittedStationXmlSnapshot, SeedLinkStationKey, StationXmlLimits};
use eew_protocol::ProducerIdentity;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::failover::{ColdFailover, Replacement};
use super::{
    MAX_CONNECTIONS, MAX_DESCRIPTOR_BYTES, Metadata, RecordOutput, RecordedHost,
    RecordedRegionalConfig, admit_snapshot, direct_motion, hash, policy, read_bounded,
    read_snapshot_bytes, record_frame_observations, source, timing,
};

const SERIES_SCHEMA: &str = "eew.recorded-regional-series/1";
const MAX_INDEX_LINE_BYTES: u64 = 64 * 1024;
const MAX_OUTPUT_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum number of ordered journal files in one rotated export.
pub const MAX_OUTPUT_PARTS: usize = 256;

use crate::regional_station::assembly::PhysicalAssembly;

#[derive(Deserialize)]
#[serde(tag = "record_type", rename_all = "snake_case", deny_unknown_fields)]
enum IndexEntry {
    Header {
        schema_version: String,
        maximum_segments: u64,
        maximum_output_bytes: u64,
        minimum_free_bytes: u64,
        #[serde(default)]
        segment_output_parts: Option<OutputParts>,
        #[serde(default)]
        allow_cold_failover: bool,
        #[serde(default)]
        native_station_diagnostics: bool,
        #[serde(default)]
        native_station_displacement: bool,
        #[serde(default)]
        native_station_displacement_startup: eew_core::DisplacementStartup,
        #[serde(default)]
        native_station_assembly: Option<Box<PhysicalAssembly>>,
        #[serde(default)]
        qualified_vertical_counts: super::vertical_counts::Selection,
        #[serde(default)]
        native_source: Option<source::Selection>,
        #[serde(default)]
        native_source_work_budget: source::WorkBudget,
        #[serde(default)]
        native_station_motion: Option<MotionSelection>,
        #[serde(default)]
        native_direct_motion: Option<Box<direct_motion::Selection>>,
        #[serde(default)]
        native_observed_policy: Option<policy::Selection>,
    },
    Segment {
        path: PathBuf,
        sha256: String,
        #[serde(default)]
        closed_capture_epochs: BTreeMap<String, capture_epoch::Pin>,
        #[serde(default)]
        observed_loss_journal: Option<loss_journal::Pin>,
        #[serde(default)]
        lost_connections: Vec<String>,
        #[serde(default)]
        replacements: Vec<Replacement>,
        #[serde(default)]
        clock_advances: Vec<ClockAdvance>,
    },
    Finish {
        processing_clock: ClockReading,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MotionSelection {
    authority: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputParts {
    maximum_files: usize,
    maximum_file_bytes: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockAdvance {
    after_delivery_count: usize,
    processing_clock: ClockReading,
}

#[derive(Default)]
struct SegmentSnapshots(Vec<(Metadata, Arc<AdmittedStationXmlSnapshot>)>);

impl SegmentSnapshots {
    fn load(&mut self, metadata: &[Metadata]) -> Result<Vec<Arc<AdmittedStationXmlSnapshot>>> {
        self.0.retain(|(pin, _)| metadata.contains(pin));
        let limits = StationXmlLimits::default();
        let mut total_bytes = 0;
        metadata
            .iter()
            .map(|pin| {
                let bytes = read_snapshot_bytes(pin, limits, &mut total_bytes)?;
                if let Some((_, snapshot)) = self.0.iter().find(|(candidate, _)| candidate == pin) {
                    // An exact byte match reuses the original verified digest and admission.
                    ensure!(
                        bytes == snapshot.raw_document(),
                        "metadata SHA-256 mismatch"
                    );
                    return Ok(Arc::clone(snapshot));
                }
                let snapshot = Arc::new(admit_snapshot(pin, limits, &bytes)?);
                self.0.push((pin.clone(), Arc::clone(&snapshot)));
                Ok(snapshot)
            })
            .collect()
    }
}

struct SeriesIndex<Input> {
    input: Input,
    digest: Sha256,
}

impl<Input: BufRead> SeriesIndex<Input> {
    fn next_entry(&mut self) -> Result<Option<IndexEntry>> {
        let mut bytes = Vec::new();
        if self
            .input
            .by_ref()
            .take(MAX_INDEX_LINE_BYTES + 1)
            .read_until(b'\n', &mut bytes)?
            == 0
        {
            return Ok(None);
        }
        ensure!(
            u64::try_from(bytes.len())? <= MAX_INDEX_LINE_BYTES && bytes.ends_with(b"\n"),
            "recorded series index row exceeds its byte ceiling or lacks a newline"
        );
        self.digest.update(&bytes);
        Ok(Some(serde_json::from_slice(&bytes)?))
    }
}

/// Locally consume a sequence of existing recorded descriptors. This checks
/// state continuity across file boundaries with authored processing clocks.
pub fn run_series(index: &Path, output: &Path, producer: ProducerIdentity) -> Result<Value> {
    run_series_from_reader(BufReader::new(File::open(index)?), output, producer)
}

/// Consume the same bounded index as it arrives on a local reader.
/// A finish row followed by EOF is required to finalize the output.
pub fn run_series_from_reader(
    index: impl BufRead,
    output: &Path,
    producer: ProducerIdentity,
) -> Result<Value> {
    let mut index = SeriesIndex {
        input: index,
        digest: Sha256::new(),
    };
    let Some(IndexEntry::Header {
        schema_version,
        maximum_segments,
        maximum_output_bytes,
        minimum_free_bytes,
        segment_output_parts,
        allow_cold_failover,
        native_station_diagnostics,
        native_station_displacement,
        native_station_displacement_startup,
        native_station_assembly,
        qualified_vertical_counts,
        native_source,
        native_source_work_budget,
        native_station_motion,
        native_direct_motion,
        native_observed_policy,
    }) = index.next_entry()?
    else {
        bail!("recorded series requires a first header row");
    };
    timing::mark("series_header_received", 0);
    ensure!(
        schema_version == SERIES_SCHEMA,
        "unsupported recorded series schema"
    );
    ensure!(
        maximum_segments > 0 && maximum_output_bytes > 0,
        "recorded series requires positive output bounds"
    );
    if let Some(parts) = segment_output_parts {
        ensure!(
            (1..=MAX_OUTPUT_PARTS).contains(&parts.maximum_files)
                && (1..=MAX_OUTPUT_FILE_BYTES).contains(&parts.maximum_file_bytes),
            "invalid recorded series output part bounds"
        );
    }
    ensure!(
        !native_station_displacement
            || (native_station_assembly.is_some() && native_station_diagnostics),
        "recorded displacement requires declared physical triplets and station diagnostics"
    );
    ensure!(
        native_station_displacement
            || native_station_displacement_startup == eew_core::DisplacementStartup::Fixed,
        "displacement startup requires selected native displacement"
    );
    let count_selection = qualified_vertical_counts.resolve()?;
    ensure!(
        native_source.is_some() || native_source_work_budget == source::WorkBudget::Finite,
        "recorded source work budget requires selected native source"
    );
    let source_config = native_source
        .map(|selected| {
            let bytes = selected.read()?;
            Ok::<_, anyhow::Error>((selected, bytes))
        })
        .transpose()?;
    let local_magnitude = source_config
        .as_ref()
        .is_some_and(|(selection, _)| selection.local_magnitude);
    ensure!(
        !local_magnitude
            || (native_station_assembly.is_some()
                && native_station_motion.is_some()
                && native_source_work_budget == source::WorkBudget::RegionalObservationWindow),
        "recorded local magnitude requires working declared triplets, station motion and regional source work"
    );
    ensure!(
        native_direct_motion.is_none() || native_station_motion.is_some(),
        "recorded direct motion requires selected station motion"
    );
    ensure!(
        native_observed_policy.is_none() || native_direct_motion.is_some(),
        "recorded observed policy requires selected direct motion"
    );
    let direct_config = native_direct_motion
        .map(|selected| {
            let bytes = selected.read()?;
            Ok::<_, anyhow::Error>((selected, bytes))
        })
        .transpose()?;
    let policy_config = native_observed_policy
        .map(|selected| {
            let bytes = selected.read()?;
            Ok::<_, anyhow::Error>((selected, bytes))
        })
        .transpose()?;
    let original_receipts = policy_config
        .as_ref()
        .is_some_and(|(selection, _)| selection.uses_original_receipts());
    let mut original_run = None;
    fs::create_dir(output).context("reserve a fresh recorded series output directory")?;
    let mut quota = Quota {
        root: output,
        maximum_output_bytes,
        minimum_free_bytes,
        bytes_written: 0,
        parts: segment_output_parts,
        part_digests: Vec::new(),
    };
    let mut host: Option<RecordedHost> = None;
    let mut segments = 0_u64;
    let mut closed_epoch_mode = None;
    let mut previous_epochs = BTreeMap::new();
    let mut stationxml = SegmentSnapshots::default();
    loop {
        match index
            .next_entry()?
            .context("recorded series ended without an explicit finish")?
        {
            IndexEntry::Header { .. } => bail!("unexpected second recorded series header"),
            IndexEntry::Segment {
                path,
                sha256,
                closed_capture_epochs,
                observed_loss_journal,
                mut lost_connections,
                replacements,
                clock_advances,
            } => {
                timing::mark("segment_received", segments);
                ensure!(
                    segments < maximum_segments,
                    "recorded series segment capacity"
                );
                ensure!(
                    path.is_absolute(),
                    "recorded series descriptor path must be absolute"
                );
                eew_domain::ContentHash::from_hex(&sha256)?;
                let bytes = read_bounded(&path, MAX_DESCRIPTOR_BYTES)?;
                ensure!(
                    hash(&bytes) == sha256,
                    "recorded series segment SHA-256 mismatch"
                );
                let cfg: RecordedRegionalConfig = serde_json::from_slice(&bytes)?;
                let topology = cfg.validate()?;
                let start = cfg
                    .deliveries
                    .first()
                    .context("validated segment is empty")?
                    .processing_clock;
                let sealed = !closed_capture_epochs.is_empty();
                ensure!(
                    *closed_epoch_mode.get_or_insert(sealed) == sealed,
                    "closed capture epoch pins must cover the entire recorded series"
                );
                ensure!(
                    observed_loss_journal.is_none() || sealed,
                    "observed loss journal requires closed capture epoch pins"
                );
                let loss_journal = observed_loss_journal
                    .map(|pin| loss_journal::OriginalLossJournal::open(pin, &cfg))
                    .transpose()?;
                if original_receipts {
                    ensure!(
                        lost_connections.is_empty()
                            && replacements.is_empty()
                            && clock_advances.is_empty(),
                        "original receipt policy cannot use authored loss, replacement or clock advances"
                    );
                    let run = loss_journal
                        .as_ref()
                        .context("original receipt policy requires a verified observed loss journal in every segment")?
                        .original_run();
                    ensure!(
                        *original_run.get_or_insert(run) == run,
                        "original receipt policy must use one stopped regional run"
                    );
                }
                let host = if let Some(running) = &mut host {
                    running.check_topology(&topology)?;
                    running
                } else {
                    if allow_cold_failover {
                        ColdFailover::admit_topology(&topology)?;
                    }
                    let mut new_host = RecordedHost::new(topology, producer.clone(), true)?;
                    if let Some(selection) = &native_station_assembly {
                        for (key, triplet) in selection.resolve()? {
                            new_host
                                .runtime
                                .configure_triplet(&key, producer.clone(), &triplet)?;
                        }
                    }
                    if allow_cold_failover {
                        new_host.runtime.enable_cold_failover();
                        new_host.failover = Some(ColdFailover::default());
                    }
                    if let Some(selection) = count_selection {
                        new_host.vertical_counts = Some(super::vertical_counts::Track::new(
                            &new_host.topology,
                            &producer,
                            selection,
                        )?);
                    }
                    if native_station_diagnostics {
                        new_host.runtime.enable_frame_observations();
                    }
                    if native_station_displacement {
                        new_host.runtime.enable_displacement_observations(
                            native_station_displacement_startup,
                        )?;
                    }
                    if let Some(selection) = &native_station_motion {
                        new_host
                            .runtime
                            .enable_recorded_motion(&selection.authority, start.utc.utc())?;
                    }
                    if local_magnitude {
                        new_host.runtime.enable_local_magnitude_waveforms()?;
                    }
                    if let Some((selection, bytes)) = &source_config {
                        new_host.source = Some(source::Track::new(
                            &new_host,
                            producer.clone(),
                            bytes,
                            selection,
                            start,
                            native_station_assembly.is_some(),
                            native_source_work_budget,
                        )?);
                    }
                    if let Some((selection, bytes)) = &direct_config {
                        new_host.direct_motion = Some(direct_motion::Track::new(
                            &new_host,
                            &producer,
                            selection,
                            bytes,
                            start,
                            native_station_assembly.is_some(),
                        )?);
                    }
                    if let Some((selection, bytes)) = &policy_config {
                        new_host.observed_policy = Some(policy::Track::new(
                            producer.clone(),
                            selection,
                            bytes,
                            start,
                            original_run,
                        )?);
                    }
                    host.insert(new_host)
                };
                host.advance_clock(start)?;
                validate_losses(host, &lost_connections)?;
                timing::mark("stationxml_started", segments);
                let snapshots = stationxml.load(&cfg.metadata)?;
                timing::mark("stationxml_ready", segments);
                let storages = cfg.capture_storages()?;
                let capture_epoch::VerifiedEpochs {
                    rows: epoch_rows,
                    changed: changed_sessions,
                    session_boundaries,
                    capture_order,
                } = if sealed {
                    capture_epoch::verify(
                        &cfg,
                        &storages,
                        &closed_capture_epochs,
                        &mut previous_epochs,
                        loss_journal.as_ref(),
                    )?
                } else {
                    capture_epoch::VerifiedEpochs::default()
                };
                ensure!(
                    !original_receipts || changed_sessions.is_empty(),
                    "original receipt policy requires observed loss clocks between sessions"
                );
                for connection in &changed_sessions {
                    if !lost_connections.contains(connection) {
                        lost_connections.push(connection.clone());
                    }
                }
                ensure!(
                    allow_cold_failover || replacements.is_empty(),
                    "recorded replacements require explicit cold failover selection"
                );
                ColdFailover::validate_controls(
                    &host.topology,
                    &host.runtime,
                    &lost_connections,
                    &replacements,
                )?;
                let mut file = quota.open_segment(segments)?;
                let mut header = json!({
                    "record_type": "segment_header", "schema_version": SERIES_SCHEMA, "segment": segments,
                    "execution_mode": super::RECORDED_MODE, "prospective_metrics_eligible": false,
                    "descriptor_sha256": sha256, "first_delivery_index": host.deliveries,
                    "index_prefix_sha256": format!("{:x}", index.digest.clone().finalize()),
                    "clock_boundary": "authored processing clocks; original transport stamps retained",
                    "warning_capability": false,
                });
                if segment_output_parts.is_some() {
                    header["segmented_output"] = json!(true);
                }
                if let Some(journal) = loss_journal {
                    header["clock_boundary"] = json!(
                        "original host receipt and observed transport-loss clocks, with unqualified UTC"
                    );
                    header["observed_loss_journal"] = journal.declaration;
                }
                if allow_cold_failover {
                    header["cold_failover_policy"] = json!("explicit_cold_replacement_v1");
                }
                if let Some(track) = &host.vertical_counts {
                    header["qualified_vertical_counts"] = track.declaration();
                }
                if let Some(selection) = &native_station_assembly {
                    header["native_station_assembly"] = serde_json::to_value(selection)?;
                }
                if native_station_diagnostics {
                    header["native_station_diagnostics"] = json!(true);
                }
                if native_station_displacement {
                    let method = native_station_displacement_startup.identity();
                    let warmup = eew_core::DEVELOPMENT_DISPLACEMENT_WARMUP_NANOS;
                    header["native_station_displacement"] =
                        match native_station_displacement_startup {
                            eew_core::DisplacementStartup::Fixed => json!({
                                "method": method,
                                "warmup_nanos": warmup,
                                "warning_capability": false,
                            }),
                            eew_core::DisplacementStartup::ResponseQualified => json!({
                                "method": method,
                                "startup": native_station_displacement_startup,
                                "maximum_warmup_nanos": warmup,
                                "warning_capability": false,
                            }),
                        };
                }
                if let Some(source) = &host.source {
                    header["native_source"] = source.declaration().clone();
                }
                if let Some(selection) = &native_station_motion {
                    header["native_station_motion"] = json!({"authority":selection.authority});
                }
                if let Some(track) = &host.direct_motion {
                    header["native_direct_motion"] = track.declaration();
                }
                if let Some(track) = &host.observed_policy {
                    header["native_observed_policy"] = track.declaration().clone();
                }
                file.record(&header)?;
                for row in epoch_rows {
                    file.record(&row)?;
                }
                let mut source_loss_stations = Vec::new();
                for connection in &lost_connections {
                    let cause = if changed_sessions.contains(connection) {
                        LossCause::BetweenClosedCaptures
                    } else {
                        LossCause::Declared
                    };
                    source_loss_stations.extend(record_connection_loss(
                        host,
                        connection,
                        start,
                        native_station_motion.is_some(),
                        cause,
                        &mut file,
                    )?);
                }
                if !source_loss_stations.is_empty()
                    && let Some(source) = &mut host.source
                {
                    source.withdraw_stations(
                        &source_loss_stations,
                        start,
                        host.deliveries,
                        "selected_connection_loss",
                        &mut file,
                    )?;
                }
                if let Some(failover) = &mut host.failover {
                    for request in &replacements {
                        let event =
                            failover.select(&host.topology, &mut host.runtime, request, start)?;
                        file.record(&event)?;
                        if let Some(track) = &mut host.vertical_counts {
                            let key = eew_ingest::SeedLinkStationKey::new(
                                &request.network,
                                &request.station,
                            )?;
                            if host.runtime.selected_connection(&key)
                                == Some(request.connection.as_str())
                            {
                                track.select(
                                    &key,
                                    &request.connection,
                                    start,
                                    host.deliveries,
                                    &mut file,
                                )?;
                            }
                        }
                    }
                }
                for connection in lost_connections {
                    invalidate_connection(host, &connection)?;
                }
                let mut advances = clock_advances.into_iter().peekable();
                for (index, delivery) in cfg.deliveries.iter().enumerate() {
                    for boundary in session_boundaries.get(&index).into_iter().flatten() {
                        apply_capture_boundary(
                            host,
                            boundary,
                            Some(delivery.processing_clock),
                            native_station_motion.is_some(),
                            &mut file,
                        )?;
                    }
                    host.deliver_one(
                        delivery,
                        &storages,
                        &snapshots[delivery.metadata_index],
                        capture_order.get(&index),
                        &mut file,
                    )?;
                    while let Some(advance) =
                        advances.next_if(|advance| advance.after_delivery_count <= index + 1)
                    {
                        ensure!(
                            advance.after_delivery_count == index + 1,
                            "recorded segment clock advance uses an invalid delivery count"
                        );
                        advance_stations(host, advance.processing_clock, &mut file)?;
                    }
                }
                ensure!(
                    advances.peek().is_none(),
                    "recorded segment clock advance uses an invalid delivery count"
                );
                for boundary in session_boundaries
                    .get(&cfg.deliveries.len())
                    .into_iter()
                    .flatten()
                {
                    apply_capture_boundary(
                        host,
                        boundary,
                        None,
                        native_station_motion.is_some(),
                        &mut file,
                    )?;
                }
                file.record(&json!({
                    "record_type": "segment_consumed", "deliveries": cfg.deliveries.len(),
                    "next_delivery_index": host.deliveries,
                }))?;
                timing::mark("segment_seal_started", segments);
                file.promote()?;
                timing::mark("segment_sealed", segments);
                segments += 1;
            }
            IndexEntry::Finish { processing_clock } => {
                timing::mark("finish_received", segments);
                ensure!(
                    index.next_entry()?.is_none(),
                    "extra recorded series entries follow finish"
                );
                let mut host = host.context("recorded series requires at least one segment")?;
                ensure!(
                    original_run.is_none_or(|run| processing_clock == run.completed),
                    "original receipt policy finish must match the stopped run clock"
                );
                host.advance_clock(processing_clock)?;
                let index_sha256 = format!("{:x}", index.digest.finalize());
                let bytes_before_finalization = quota.bytes_written;
                let part_digests = std::mem::take(&mut quota.part_digests);
                let mut file = quota.open("finalization.jsonl")?;
                let mut summary = host.finish(processing_clock, SERIES_SCHEMA, &mut file)?;
                summary["index_sha256"] = json!(index_sha256);
                summary["segments"] = json!(segments);
                summary["segment_output_bytes"] = json!(bytes_before_finalization);
                if segment_output_parts.is_some() {
                    summary["segment_output_part_sha256"] = json!(part_digests);
                }
                if let Some(selection) = &native_station_assembly {
                    summary["native_station_assembly"] = serde_json::to_value(selection)?;
                }
                if native_station_diagnostics {
                    summary["native_station_diagnostics"] = json!(true);
                }
                if native_station_displacement {
                    summary["native_station_displacement"] = json!(true);
                }
                if let Some(selection) = &native_station_motion {
                    summary["native_station_motion"] = json!({"authority":selection.authority});
                }
                file.record(&summary)?;
                timing::mark("final_seal_started", segments);
                file.promote()?;
                timing::mark("final_sealed", segments);
                return Ok(summary);
            }
        }
    }
}

enum LossCause<'a> {
    Declared,
    BetweenClosedCaptures,
    WithinClosedCapture(&'a capture_epoch::SessionBoundary),
}

fn apply_capture_boundary(
    host: &mut RecordedHost,
    boundary: &capture_epoch::SessionBoundary,
    delivery_clock: Option<ClockReading>,
    station_motion: bool,
    file: &mut impl RecordOutput,
) -> Result<()> {
    let reading = boundary
        .original_observation
        .map(|(reading, _)| reading)
        .or(delivery_clock)
        .context("missing recorded loss clock")?;
    host.advance_clock(reading)?;
    let affected = record_connection_loss(
        host,
        &boundary.connection,
        reading,
        station_motion,
        LossCause::WithinClosedCapture(boundary),
        file,
    )?;
    if !affected.is_empty()
        && let Some(source) = &mut host.source
    {
        source.withdraw_stations(
            &affected,
            reading,
            host.deliveries,
            "selected_connection_loss",
            file,
        )?;
    }
    invalidate_connection(host, &boundary.connection)
}

fn record_connection_loss(
    host: &mut RecordedHost,
    connection: &str,
    reading: ClockReading,
    station_motion: bool,
    cause: LossCause<'_>,
    file: &mut impl RecordOutput,
) -> Result<Vec<SeedLinkStationKey>> {
    if matches!(cause, LossCause::Declared) {
        let fault = eew_domain::EvidenceClass::SyntheticFaultInjection;
        host.evidence_class = Some(
            host.evidence_class
                .map_or(fault, |current| current.max(fault)),
        );
    }
    let stations: Vec<_> = host
        .runtime
        .selected_stations(connection)
        .cloned()
        .collect();
    let affected: Vec<_> = stations
        .iter()
        .map(|station| json!({"network":station.network(),"station":station.station()}))
        .collect();
    let mut loss = json!({
        "record_type": "connection_loss", "connection": connection, "processing_clock": reading,
        "affected_stations": affected, "closed_progress_preserved": true,
        "sample_loss": "unknown", "evidence_class": "authored",
    });
    let reason = match cause {
        LossCause::Declared => "declared_connection_loss",
        LossCause::WithinClosedCapture(boundary) if boundary.original_session.is_none() => {
            "original_transport_session_ended"
        }
        LossCause::BetweenClosedCaptures | LossCause::WithinClosedCapture(_) => {
            "original_transport_session_changed"
        }
    };
    if !matches!(cause, LossCause::Declared) {
        host.reset_recovery.end_transport(connection);
        loss["cause"] = json!(reason);
        loss["evidence_class"] = json!("component_only");
    }
    if let LossCause::WithinClosedCapture(boundary) = cause {
        if let Some((_, line)) = boundary.original_observation {
            loss["boundary_basis"] = json!("original_host_loss_observation");
            loss["original_journal_line"] = json!(line);
        } else {
            loss["boundary_basis"] = json!("first_verified_receipt_in_new_session");
        }
        loss["original_receipt_boundary"] = serde_json::to_value(boundary)?;
    }
    let terminal = if station_motion {
        let clock = ManualClock::new(reading.utc, reading.monotonic);
        let products = host.runtime.withdraw_recorded_motion(connection, &clock)?;
        loss["terminal_motion_products"] = json!(products);
        products
    } else {
        Vec::new()
    };
    file.record(&loss)?;
    if let Some(track) = &mut host.vertical_counts {
        track.loss(connection, reading, host.deliveries, reason, None, file)?;
    }
    host.observe_direct_motion(&terminal, reading, file)?;
    Ok(stations)
}

fn invalidate_connection(host: &mut RecordedHost, connection: &str) -> Result<()> {
    host.runtime.invalidate_connection(connection)?;
    if let Some(failover) = &mut host.failover {
        failover.clear_loss(&host.runtime, connection);
    }
    Ok(())
}

fn advance_stations(
    host: &mut RecordedHost,
    reading: ClockReading,
    file: &mut impl RecordOutput,
) -> Result<()> {
    host.advance_clock(reading)?;
    let clock = ManualClock::new(reading.utc, reading.monotonic);
    file.record(&json!({
        "record_type":"clock_advanced", "processing_clock":reading,
        "after_delivery_count":host.deliveries,
    }))?;
    for (key, update) in host.runtime.advance(&clock, false)? {
        for (retirement, discarded) in &update.retired_groups {
            file.record(&json!({
                "record_type":"metadata_group_retired", "closed_progress":retirement,
                "pending_refinements_discarded":discarded,
            }))?;
        }
        if update.frames_consumed > 0
            || !update.products.is_empty()
            || update.failure.is_some()
            || update.motion_failure.is_some()
        {
            let mut event = json!({
                "record_type":"station_advanced", "network":key.network(), "station":key.station(),
                "processing_clock":reading, "frames_consumed":update.frames_consumed,
                "products":update.products, "failure":update.failure,
            });
            if let Some(failure) = &update.motion_failure {
                event["motion_failure"] = json!(failure);
            }
            file.record(&event)?;
        }
        record_frame_observations(&update.frame_observations, reading, host.deliveries, file)?;
        host.observe_direct_motion(&update.products, reading, file)?;
        host.observe_source(&key, None, &update, reading, file)?;
    }
    if let Some(track) = &mut host.vertical_counts {
        track.advance(reading, host.deliveries, false, file)?;
    }
    Ok(())
}

fn validate_losses(host: &RecordedHost, connections: &[String]) -> Result<()> {
    ensure!(
        connections.len() <= MAX_CONNECTIONS,
        "recorded series connection loss count exceeds capacity"
    );
    let mut seen = BTreeSet::new();
    for connection in connections {
        ensure!(
            host.topology.connections.contains_key(connection),
            "unknown recorded series loss connection"
        );
        ensure!(
            seen.insert(connection),
            "duplicate recorded series loss connection"
        );
    }
    Ok(())
}

struct Quota<'a> {
    root: &'a Path,
    maximum_output_bytes: u64,
    minimum_free_bytes: u64,
    bytes_written: u64,
    parts: Option<OutputParts>,
    part_digests: Vec<String>,
}

impl<'root> Quota<'root> {
    fn open<'quota>(&'quota mut self, name: &str) -> Result<SegmentFile<'quota, 'root>> {
        self.ensure_capacity(1)?;
        let output = ImmutableObjectWriter::create(self.root, name)?;
        Ok(SegmentFile {
            quota: self,
            output: Some(output),
            position: None,
            digest: Sha256::new(),
        })
    }

    fn open_segment(&mut self, segment: u64) -> Result<SegmentFile<'_, 'root>> {
        let Some(parts) = self.parts else {
            return self.open(&format!("segment-{segment:08}.jsonl"));
        };
        let position = PartPosition {
            segment,
            part: 0,
            bounds: parts,
        };
        self.check_part_count(parts)?;
        let mut output = self.open(&position.name())?;
        output.position = Some(position);
        Ok(output)
    }

    fn check_part_count(&self, parts: OutputParts) -> Result<()> {
        ensure!(
            self.part_digests.len() < parts.maximum_files,
            "recorded series output part count capacity"
        );
        Ok(())
    }

    fn ensure_capacity(&self, bytes: u64) -> Result<()> {
        ensure!(
            bytes <= self.maximum_output_bytes - self.bytes_written,
            "recorded series total output byte capacity"
        );
        ensure!(
            fs4::available_space(self.root)? >= self.minimum_free_bytes.saturating_add(bytes),
            "recorded series output storage pressure"
        );
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct PartPosition {
    segment: u64,
    part: usize,
    bounds: OutputParts,
}

impl PartPosition {
    fn name(self) -> String {
        format!("segment-{:08}-part-{:04}.jsonl", self.segment, self.part)
    }
}

struct SegmentFile<'quota, 'root> {
    quota: &'quota mut Quota<'root>,
    output: Option<ImmutableObjectWriter>,
    position: Option<PartPosition>,
    digest: Sha256,
}

impl SegmentFile<'_, '_> {
    fn promote(mut self) -> Result<()> {
        self.finish_part()
    }

    fn finish_part(&mut self) -> Result<()> {
        self.output
            .take()
            .context("recorded series output is closed")?
            .promote()?;
        if self.position.is_some() {
            let digest = std::mem::take(&mut self.digest).finalize();
            self.quota.part_digests.push(format!("{digest:x}"));
        }
        Ok(())
    }

    fn rotate(&mut self) -> Result<()> {
        let mut position = self
            .position
            .context("recorded series output file capacity")?;
        self.finish_part()?;
        self.quota.check_part_count(position.bounds)?;
        position.part += 1;
        self.output = Some(ImmutableObjectWriter::create(
            self.quota.root,
            &position.name(),
        )?);
        self.position = Some(position);
        Ok(())
    }
}

impl RecordOutput for SegmentFile<'_, '_> {
    fn record(&mut self, value: &Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(value)?;
        bytes.push(b'\n');
        ensure!(
            bytes.len() <= MAX_OUTPUT_LINE_BYTES,
            "recorded series output line capacity"
        );
        let length = u64::try_from(bytes.len())?;
        let file_bound = self
            .position
            .map_or(MAX_OUTPUT_FILE_BYTES, |part| part.bounds.maximum_file_bytes);
        ensure!(length <= file_bound, "recorded series output file capacity");
        let next_file = self
            .output
            .as_ref()
            .context("recorded series output is closed")?
            .bytes_written()
            .saturating_add(length)
            > file_bound;
        ensure!(
            !next_file || self.position.is_some(),
            "recorded series output file capacity"
        );
        self.quota.ensure_capacity(length)?;
        if next_file {
            self.rotate()?;
        }
        self.output
            .as_mut()
            .context("recorded series output is closed")?
            .write(&bytes)?;
        if self.position.is_some() {
            self.digest.update(&bytes);
        }
        self.quota.bytes_written += length;
        Ok(())
    }
}
