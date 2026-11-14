//! Network-free adapter for existing durable SeedLink captures.
//!
//! Input order and processing clocks are authored explicitly. Original transport
//! clocks, raw receipts and metadata provenance are never rewritten. This finite
//! adapter establishes the regional consumer, not continuous or latency evidence.

use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use eew_capture::{FilesystemCaptureStorage, verify_manifest_file};
use eew_core::{ClockReading, ManualClock, SeedLinkIngressConnection};
use eew_domain::{EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId};
use eew_ingest::{
    AdmittedStationXmlSnapshot, FrameLimits, SeedLinkEndpoint, SeedLinkProtocol,
    SeedLinkSessionConfig, SeedLinkStationKey, SeedLinkStationSubscription,
    SeedLinkTransportSecurity, SequenceDisposition, StationXmlAdmissionProfile, StationXmlLimits,
    StationXmlSnapshotProvenance, admit_stationxml,
};
use eew_protocol::ProducerIdentity;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::regional_station::{
    MAX_REGIONAL_STATIONS, RegionalDeliveryDisposition, RegionalStationRuntime,
};

pub const RECORDED_REGIONAL_SCHEMA: &str = "eew.recorded-regional-ingress/1";
const MAX_DESCRIPTOR_BYTES: usize = 1024 * 1024;
const MAX_CONNECTIONS: usize = 8;
const MAX_METADATA: usize = 64;
const MAX_METADATA_TOTAL_BYTES: usize = 64 * 1024 * 1024;
const MAX_DELIVERIES: usize = 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedRegionalConfig {
    pub schema_version: String,
    pub connections: Vec<Connection>,
    pub stations: Vec<Station>,
    pub metadata: Vec<Metadata>,
    pub deliveries: Vec<Delivery>,
    pub finish_clock: ClockReading,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub id: String,
    pub provider_id: String,
    pub host: String,
    pub port: u16,
    pub protocol: Protocol,
    pub security: Security,
    pub capture_directory: PathBuf,
    pub subscriptions: Vec<Subscription>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    V3,
    V4,
}
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    Tls,
    Plaintext,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscription {
    pub network: String,
    pub station: String,
    pub selectors: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Station {
    pub network: String,
    pub station: String,
    pub selected_connection: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Metadata {
    pub path: PathBuf,
    pub sha256: String,
    pub provider_id: String,
    pub endpoint_id: String,
    pub session_id: String,
    pub retrieved_at: ServerReceiptTimestamp,
    pub source_url: String,
    pub parser_identity: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delivery {
    pub connection: String,
    pub manifest_file: String,
    pub manifest_sha256: String,
    pub metadata_index: usize,
    pub processing_clock: ClockReading,
}

impl Connection {
    pub fn ingress(&self) -> Result<SeedLinkIngressConnection> {
        let protocol = match self.protocol {
            Protocol::V3 => SeedLinkProtocol::V3,
            Protocol::V4 => SeedLinkProtocol::V4,
        };
        let (security, label) = match self.security {
            Security::Tls => (SeedLinkTransportSecurity::Tls, "tls"),
            Security::Plaintext => (SeedLinkTransportSecurity::Plaintext, "plaintext"),
        };
        let subscriptions = self
            .subscriptions
            .iter()
            .map(|s| {
                SeedLinkStationSubscription::new(
                    SeedLinkStationKey::new(&s.network, &s.station)?,
                    s.selectors.clone(),
                )
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let endpoint_id = EndpointId::new(format!(
            "seedlink{}+{label}://{}:{}",
            protocol.as_str(),
            self.host,
            self.port
        ))?;
        let session = SeedLinkSessionConfig::new(
            SeedLinkEndpoint::new(&self.host, self.port, security)?,
            protocol,
            subscriptions,
            (protocol == SeedLinkProtocol::V4).then(|| "ShakeMon-recorded-ingress/1".to_owned()),
            Duration::from_secs(2),
            Duration::from_secs(2),
            FrameLimits::default(),
        )?;
        Ok(SeedLinkIngressConnection::new(
            ProviderId::new(&self.provider_id)?,
            endpoint_id,
            session,
        )?)
    }
}

pub(crate) fn read_bounded(path: &Path, maximum: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(u64::try_from(maximum)? + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= maximum, "input exceeds its byte ceiling");
    Ok(bytes)
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

impl RecordedRegionalConfig {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == RECORDED_REGIONAL_SCHEMA,
            "unsupported recorded regional schema"
        );
        ensure!(
            !self.connections.is_empty() && self.connections.len() <= MAX_CONNECTIONS,
            "connection count outside 1..={MAX_CONNECTIONS}"
        );
        ensure!(
            !self.stations.is_empty() && self.stations.len() <= MAX_REGIONAL_STATIONS,
            "station count outside regional bound"
        );
        ensure!(
            !self.metadata.is_empty() && self.metadata.len() <= MAX_METADATA,
            "metadata count outside 1..={MAX_METADATA}"
        );
        ensure!(
            !self.deliveries.is_empty() && self.deliveries.len() <= MAX_DELIVERIES,
            "delivery count outside 1..={MAX_DELIVERIES}"
        );
        let mut connections = BTreeMap::new();
        for connection in &self.connections {
            eew_protocol::OpaqueId::new("connection", &connection.id)?;
            ensure!(
                connection.subscriptions.len() <= MAX_REGIONAL_STATIONS,
                "subscription count exceeds regional bound"
            );
            ensure!(
                connections
                    .insert(connection.id.as_str(), connection.ingress()?)
                    .is_none(),
                "duplicate connection identity"
            );
        }
        let mut assigned = std::collections::BTreeSet::new();
        for station in &self.stations {
            let key = SeedLinkStationKey::new(&station.network, &station.station)?;
            ensure!(
                assigned.insert(key.clone()),
                "duplicate regional station assignment"
            );
            let connection = connections
                .get(station.selected_connection.as_str())
                .context("unknown selected connection")?;
            ensure!(
                connection
                    .session()
                    .subscriptions()
                    .iter()
                    .any(|s| s.key() == &key),
                "selected connection does not subscribe to its assigned station"
            );
        }
        for connection in connections.values() {
            ensure!(
                connection
                    .session()
                    .subscriptions()
                    .iter()
                    .all(|s| assigned.contains(s.key())),
                "subscription has no regional station assignment"
            );
        }
        let mut previous = None;
        for delivery in &self.deliveries {
            ensure!(
                connections.contains_key(delivery.connection.as_str()),
                "unknown delivery connection"
            );
            ensure!(
                delivery.metadata_index < self.metadata.len(),
                "unknown delivery metadata"
            );
            eew_domain::ContentHash::from_hex(&delivery.manifest_sha256)?;
            ensure!(
                previous.is_none_or(|last| delivery.processing_clock.monotonic >= last),
                "processing clocks are out of order"
            );
            previous = Some(delivery.processing_clock.monotonic);
        }
        ensure!(
            previous.is_none_or(|last| self.finish_clock.monotonic >= last),
            "finish clock precedes a delivery"
        );
        Ok(())
    }

    fn snapshots(&self) -> Result<Vec<AdmittedStationXmlSnapshot>> {
        load_snapshots(&self.metadata)
    }
}

pub(crate) fn load_snapshots(metadata: &[Metadata]) -> Result<Vec<AdmittedStationXmlSnapshot>> {
    let limits = StationXmlLimits::default();
    let mut total_bytes = 0_usize;
    metadata
        .iter()
        .map(|metadata| {
            let bytes = read_bounded(&metadata.path, limits.config().max_document_bytes)?;
            total_bytes = total_bytes
                .checked_add(bytes.len())
                .context("metadata byte accounting overflow")?;
            ensure!(
                total_bytes <= MAX_METADATA_TOTAL_BYTES,
                "combined metadata exceeds 64 MiB"
            );
            ensure!(hash(&bytes) == metadata.sha256, "metadata SHA-256 mismatch");
            let profile =
                StationXmlAdmissionProfile::from_parser_identity(&metadata.parser_identity)?;
            let provenance = StationXmlSnapshotProvenance::new(
                ProviderId::new(&metadata.provider_id)?,
                EndpointId::new(&metadata.endpoint_id)?,
                TransportSessionId::new(&metadata.session_id)?,
                metadata.retrieved_at,
                &metadata.source_url,
            )?
            .with_admission_profile(profile);
            Ok(admit_stationxml(&bytes, provenance, limits)?)
        })
        .collect()
}

/// Produces a fresh JSONL file, retaining each original normalization and native
/// output. Missing finalization means incomplete processing. No provider is opened.
pub fn run(path: &Path, output: &Path, producer: ProducerIdentity) -> Result<serde_json::Value> {
    run_selected(path, output, producer, false)
}

/// Opt-in native retirement; still finite and without restart authority.
pub fn run_selected(
    path: &Path,
    output: &Path,
    producer: ProducerIdentity,
    working_retirement: bool,
) -> Result<serde_json::Value> {
    let descriptor = read_bounded(path, MAX_DESCRIPTOR_BYTES)?;
    let config: RecordedRegionalConfig = serde_json::from_slice(&descriptor)?;
    config.validate()?;
    let snapshots = config.snapshots()?;
    let mut connections = config
        .connections
        .iter()
        .map(|connection| {
            Ok((
                connection.id.clone(),
                (
                    connection.ingress()?,
                    FilesystemCaptureStorage::open_existing(&connection.capture_directory)?,
                ),
            ))
        })
        .collect::<Result<BTreeMap<_, _>>>()?;
    let assignments = config
        .stations
        .iter()
        .map(|s| {
            Ok((
                SeedLinkStationKey::new(&s.network, &s.station)?,
                s.selected_connection.clone(),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut runtime = if working_retirement {
        RegionalStationRuntime::new_with_working_retirement(assignments, producer)?
    } else {
        RegionalStationRuntime::new(assignments, producer)?
    };
    let output_schema = if working_retirement {
        "eew.recorded-regional-ingress/2"
    } else {
        RECORDED_REGIONAL_SCHEMA
    };
    let mut output = BufWriter::new(
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(output)?,
    );
    write_line(
        &mut output,
        &json!({"record_type":"header", "schema_version":output_schema, "descriptor_sha256":hash(&descriptor), "clock_boundary":"authored processing clocks; original transport clocks retained; no captured-latency claim", "provider_contacted":false, "warning_capability":false, "experimental":true}),
    )?;
    let mut refused = 0_u64;
    let mut redundant = 0_u64;
    let mut overlaps = 0_u64;
    for (index, delivery) in config.deliveries.iter().enumerate() {
        let (connection, storage) = connections
            .get_mut(&delivery.connection)
            .context("validated connection disappeared")?;
        let verified = verify_manifest_file(storage, &delivery.manifest_file)?;
        ensure!(
            verified.receipt().manifest_sha256 == delivery.manifest_sha256,
            "capture manifest SHA-256 differs from the descriptor"
        );
        let receipt = verified.receipt().clone();
        match connection.admit_verified(&verified, &[&snapshots[delivery.metadata_index]]) {
            Ok(admission) => {
                let normalization = admission.record.summary();
                let overlap = matches!(
                    admission.sequence,
                    SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }
                );
                let update = if overlap {
                    overlaps += 1;
                    None
                } else {
                    let clock = ManualClock::new(
                        delivery.processing_clock.utc,
                        delivery.processing_clock.monotonic,
                    );
                    Some(runtime.ingest(
                        &delivery.connection,
                        Arc::new(admission.record),
                        &clock,
                    )?)
                };
                if let Some(update) = &update {
                    match update.disposition {
                        RegionalDeliveryDisposition::Processed => {}
                        RegionalDeliveryDisposition::EquivalentRedundant => redundant += 1,
                        _ => refused += 1,
                    }
                    for (retirement, discarded) in &update.retired_groups {
                        write_line(
                            &mut output,
                            &json!({"record_type":"metadata_group_retired","connection":delivery.connection,"closed_progress":retirement,"pending_refinements_discarded":discarded}),
                        )?;
                    }
                }
                let mut event = json!({"record_type":"delivery", "index":index, "connection":delivery.connection, "capture":receipt, "normalization":normalization, "sequence":admission.sequence, "processing_clock":delivery.processing_clock, "transport_overlap_withheld":overlap, "disposition":update.as_ref().map(|u|u.disposition), "failure":update.as_ref().and_then(|u|u.failure.as_ref()), "products":update.as_ref().map(|u|&u.products)});
                if working_retirement {
                    event["input_observation"] =
                        json!(update.as_ref().and_then(|u| u.input_observation.as_ref()));
                }
                write_line(&mut output, &event)?;
            }
            Err(error) => {
                refused += 1;
                write_line(
                    &mut output,
                    &json!({"record_type":"delivery_refused", "index":index, "connection":delivery.connection, "capture":receipt, "processing_clock":delivery.processing_clock, "reason":error.to_string()}),
                )?;
            }
        }
    }
    let clock = ManualClock::new(config.finish_clock.utc, config.finish_clock.monotonic);
    for (station, update) in runtime.advance(&clock, true)? {
        if update.failure.is_some() {
            refused += 1;
        }
        for (retirement, discarded) in &update.retired_groups {
            write_line(
                &mut output,
                &json!({"record_type":"metadata_group_retired","closed_progress":retirement,"pending_refinements_discarded":discarded}),
            )?;
        }
        write_line(
            &mut output,
            &json!({"record_type":"station_finished", "network":station.network(), "station":station.station(), "processing_clock":config.finish_clock, "failure":update.failure, "products":update.products}),
        )?;
    }
    let cursors: Vec<_> = connections.iter().flat_map(|(id, (connection, _))| {
        connection.session().subscriptions().iter().map(|s| json!({"connection":id, "network":s.key().network(), "station":s.key().station(), "durable_resume_sequence":connection.resume().cursor(s.key())})).collect::<Vec<_>>()
    }).collect();
    let summary = json!({"record_type":"finalization", "schema_version":output_schema, "deliveries":config.deliveries.len(), "refused":refused, "equivalent_redundant":redundant, "transport_overlaps_withheld":overlaps, "stations":runtime.summaries(), "cursors":cursors, "provider_contacted":false, "warning_capability":false, "experimental":true, "continuous_runtime":false});
    write_line(&mut output, &summary)?;
    output.flush()?;
    output.get_ref().sync_all()?;
    Ok(summary)
}

fn write_line(output: &mut impl Write, value: &serde_json::Value) -> Result<()> {
    serde_json::to_writer(&mut *output, value)?;
    output.write_all(b"\n")?;
    Ok(())
}
