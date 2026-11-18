//! Run one recorded regional host across independently pinned, bounded files.

use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use eew_capture::ImmutableObjectWriter;
use eew_core::{ClockReading, ManualClock};
use eew_protocol::ProducerIdentity;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::failover::{ColdFailover, Replacement};
use super::{
    MAX_CONNECTIONS, MAX_DESCRIPTOR_BYTES, RecordOutput, RecordedHost, RecordedRegionalConfig,
    direct_motion, hash, policy, read_bounded, record_frame_observations, source,
};

const SERIES_SCHEMA: &str = "eew.recorded-regional-series/1";
const MAX_INDEX_LINE_BYTES: u64 = 64 * 1024;
const MAX_OUTPUT_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_OUTPUT_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct PhysicalAssembly {
    maximum_wait_nanos: u64,
    release: eew_core::TripletRelease,
    triplets: Vec<PhysicalTriplet>,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(untagged, deny_unknown_fields)]
enum PhysicalTriplet {
    Sources([String; 3]),
    Profiled {
        sources: [String; 3],
        response_profile: eew_backend::live_station::RecordedTripletResponse,
    },
}

impl PhysicalAssembly {
    fn apply(&self, host: &mut RecordedHost, producer: &ProducerIdentity) -> Result<()> {
        ensure!(
            !self.triplets.is_empty() && self.triplets.len() <= super::MAX_REGIONAL_STATIONS,
            "physical assembly requires a bounded nonempty triplet selection"
        );
        let mut stations = BTreeSet::new();
        for selected in &self.triplets {
            let (sources, response) = match selected {
                PhysicalTriplet::Sources(sources) => (
                    sources,
                    eew_backend::live_station::RecordedTripletResponse::default(),
                ),
                PhysicalTriplet::Profiled {
                    sources,
                    response_profile,
                } => (sources, *response_profile),
            };
            let triplet = eew_core::DeclaredComponentTriplet::new(sources.clone())?;
            let first =
                eew_ingest::WaveformSourceIdentity::from_fdsn_source_id(&triplet.sources()[0])?;
            let station = eew_ingest::SeedLinkStationKey::new(first.network(), first.station())?;
            ensure!(
                stations.insert(station.clone()),
                "duplicate physical triplet station"
            );
            host.runtime.configure_recorded_triplet(
                &station,
                producer.clone(),
                triplet,
                self.release,
                self.maximum_wait_nanos,
                response,
            )?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "record_type", rename_all = "snake_case", deny_unknown_fields)]
enum IndexEntry {
    Header {
        schema_version: String,
        maximum_segments: u64,
        maximum_output_bytes: u64,
        minimum_free_bytes: u64,
        #[serde(default)]
        allow_cold_failover: bool,
        #[serde(default)]
        native_station_diagnostics: bool,
        #[serde(default)]
        native_station_assembly: Option<Box<PhysicalAssembly>>,
        #[serde(default)]
        qualified_vertical_counts: super::vertical_counts::Selection,
        #[serde(default)]
        native_source: Option<source::Selection>,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClockAdvance {
    after_delivery_count: usize,
    processing_clock: ClockReading,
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
        allow_cold_failover,
        native_station_diagnostics,
        native_station_assembly,
        qualified_vertical_counts,
        native_source,
        native_station_motion,
        native_direct_motion,
        native_observed_policy,
    }) = index.next_entry()?
    else {
        bail!("recorded series requires a first header row");
    };
    ensure!(
        schema_version == SERIES_SCHEMA,
        "unsupported recorded series schema"
    );
    ensure!(
        maximum_segments > 0 && maximum_output_bytes > 0,
        "recorded series requires positive output bounds"
    );
    let count_selection = qualified_vertical_counts.resolve()?;
    let source_config = native_source
        .map(|selected| {
            let bytes = selected.read()?;
            Ok::<_, anyhow::Error>((selected.authority, bytes))
        })
        .transpose()?;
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
    fs::create_dir(output).context("reserve a fresh recorded series output directory")?;
    let mut quota = Quota {
        root: output,
        maximum_output_bytes,
        minimum_free_bytes,
        bytes_written: 0,
    };
    let mut host: Option<RecordedHost> = None;
    let mut segments = 0_u64;
    loop {
        match index
            .next_entry()?
            .context("recorded series ended without an explicit finish")?
        {
            IndexEntry::Header { .. } => bail!("unexpected second recorded series header"),
            IndexEntry::Segment {
                path,
                sha256,
                lost_connections,
                replacements,
                clock_advances,
            } => {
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
                let host = if let Some(running) = &mut host {
                    running.check_topology(&topology)?;
                    running
                } else {
                    if allow_cold_failover {
                        ColdFailover::admit_topology(&topology)?;
                    }
                    let mut new_host = RecordedHost::new(topology, producer.clone(), true)?;
                    if let Some(selection) = &native_station_assembly {
                        selection.apply(&mut new_host, &producer)?;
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
                    if let Some(selection) = &native_station_motion {
                        new_host
                            .runtime
                            .enable_recorded_motion(&selection.authority, start.utc.utc())?;
                    }
                    if let Some((authority, bytes)) = &source_config {
                        new_host.source = Some(source::Track::new(
                            &new_host,
                            producer.clone(),
                            bytes,
                            authority,
                            start,
                        )?);
                    }
                    if let Some((selection, bytes)) = &direct_config {
                        new_host.direct_motion = Some(direct_motion::Track::new(
                            &new_host, &producer, selection, bytes, start,
                        )?);
                    }
                    if let Some((selection, bytes)) = &policy_config {
                        new_host.observed_policy = Some(policy::Track::new(
                            producer.clone(),
                            selection,
                            bytes,
                            start,
                        )?);
                    }
                    host.insert(new_host)
                };
                host.advance_clock(start.monotonic)?;
                validate_losses(host, &lost_connections)?;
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
                let snapshots = cfg.snapshots()?;
                let storages = cfg.capture_storages()?;
                let mut file = quota.open(&format!("segment-{segments:08}.jsonl"))?;
                let mut header = json!({
                    "record_type": "segment_header", "schema_version": SERIES_SCHEMA, "segment": segments,
                    "descriptor_sha256": sha256, "first_delivery_index": host.deliveries,
                    "index_prefix_sha256": format!("{:x}", index.digest.clone().finalize()),
                    "clock_boundary": "authored processing clocks; original transport stamps retained",
                    "warning_capability": false,
                });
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
                if let Some(source) = &host.source {
                    header["native_source"] = json!({
                        "authority":source.authority,
                        "original_config_sha256":source.summary().original_config_sha256,
                        "configuration_sha256":source.summary().configuration_sha256,
                    });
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
                let mut source_loss_stations = Vec::new();
                for connection in &lost_connections {
                    let stations: Vec<_> = host
                        .runtime
                        .selected_stations(connection)
                        .cloned()
                        .collect();
                    let affected: Vec<_> = stations
                        .iter()
                        .map(|station| json!({"network":station.network(),"station":station.station()}))
                        .collect();
                    source_loss_stations.extend(stations);
                    let mut loss = json!({
                        "record_type": "connection_loss", "connection": connection, "processing_clock": start,
                        "affected_stations": affected, "closed_progress_preserved": true,
                        "sample_loss": "unknown", "evidence_class": "authored",
                    });
                    let terminal = if native_station_motion.is_some() {
                        let clock = ManualClock::new(start.utc, start.monotonic);
                        let products = host.runtime.withdraw_recorded_motion(connection, &clock)?;
                        loss["terminal_motion_products"] = json!(products);
                        products
                    } else {
                        Vec::new()
                    };
                    file.record(&loss)?;
                    if let Some(track) = &mut host.vertical_counts {
                        track.loss(
                            connection,
                            start,
                            host.deliveries,
                            "declared_connection_loss",
                            None,
                            &mut file,
                        )?;
                    }

                    host.observe_direct_motion(&terminal, start, &mut file)?;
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
                    host.runtime.invalidate_connection(&connection)?;
                    if let Some(failover) = &mut host.failover {
                        failover.clear_loss(&host.runtime, &connection);
                    }
                }
                let mut delivered = 0;
                for advance in clock_advances {
                    let next = advance.after_delivery_count;
                    ensure!(
                        next > 0 && next >= delivered && next <= cfg.deliveries.len(),
                        "recorded segment clock advance uses an invalid delivery count"
                    );
                    host.deliver(
                        &cfg.deliveries[delivered..next],
                        &storages,
                        &snapshots,
                        &mut file,
                    )?;
                    advance_stations(host, advance.processing_clock, &mut file)?;
                    delivered = next;
                }
                host.deliver(
                    &cfg.deliveries[delivered..],
                    &storages,
                    &snapshots,
                    &mut file,
                )?;
                file.record(&json!({
                    "record_type": "segment_consumed", "deliveries": cfg.deliveries.len(),
                    "next_delivery_index": host.deliveries,
                }))?;
                file.promote()?;
                segments += 1;
            }
            IndexEntry::Finish { processing_clock } => {
                ensure!(
                    index.next_entry()?.is_none(),
                    "extra recorded series entries follow finish"
                );
                let mut host = host.context("recorded series requires at least one segment")?;
                host.advance_clock(processing_clock.monotonic)?;
                let index_sha256 = format!("{:x}", index.digest.finalize());
                let bytes_before_finalization = quota.bytes_written;
                let mut file = quota.open("finalization.jsonl")?;
                let mut summary = host.finish(processing_clock, SERIES_SCHEMA, &mut file)?;
                summary["index_sha256"] = json!(index_sha256);
                summary["segments"] = json!(segments);
                summary["segment_output_bytes"] = json!(bytes_before_finalization);
                if let Some(selection) = &native_station_assembly {
                    summary["native_station_assembly"] = serde_json::to_value(selection)?;
                }
                if native_station_diagnostics {
                    summary["native_station_diagnostics"] = json!(true);
                }
                if let Some(selection) = &native_station_motion {
                    summary["native_station_motion"] = json!({"authority":selection.authority});
                }
                file.record(&summary)?;
                file.promote()?;
                return Ok(summary);
            }
        }
    }
}

fn advance_stations(
    host: &mut RecordedHost,
    reading: ClockReading,
    file: &mut impl RecordOutput,
) -> Result<()> {
    host.advance_clock(reading.monotonic)?;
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
}

impl<'root> Quota<'root> {
    fn open<'quota>(&'quota mut self, name: &str) -> Result<SegmentFile<'quota, 'root>> {
        self.ensure_capacity(1)?;
        let output = ImmutableObjectWriter::create(self.root, name)?;
        Ok(SegmentFile {
            quota: self,
            output,
        })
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

struct SegmentFile<'quota, 'root> {
    quota: &'quota mut Quota<'root>,
    output: ImmutableObjectWriter,
}

impl SegmentFile<'_, '_> {
    fn promote(self) -> Result<()> {
        self.output.promote()?;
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
        ensure!(
            self.output.bytes_written().saturating_add(length) <= MAX_OUTPUT_FILE_BYTES,
            "recorded series output file capacity"
        );
        self.quota.ensure_capacity(length)?;
        self.output.write(&bytes)?;
        self.quota.bytes_written += length;
        Ok(())
    }
}
