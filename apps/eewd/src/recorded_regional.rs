//! Network-free adapter for existing durable SeedLink captures.
//!
//! Input order and processing clocks are authored explicitly. Original transport
//! clocks, raw receipts and metadata provenance are never rewritten. This finite
//! adapter establishes the regional consumer, not continuous or latency evidence.

mod direct_motion;
pub(crate) use direct_motion::Selection as DirectMotionSelection;
pub(crate) mod failover;
mod policy;
pub(crate) use policy::Selection as PolicySelection;
mod reset_order;
mod series;
mod source;
mod timing;
mod vertical_counts;
pub use series::{MAX_OUTPUT_PARTS, run_series, run_series_from_reader};
pub(crate) use source::Selection as SourceSelection;

use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use eew_capture::{CaptureStorage, verify_manifest_file};
use eew_core::{
    ClockReading, ManualClock, NormalizationError, SeedLinkIngressConnection, SeedLinkIngressError,
};
use eew_domain::{
    EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp,
    TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    AdmittedStationXmlSnapshot, FrameLimits, SeedLinkEndpoint, SeedLinkProtocol,
    SeedLinkSessionConfig, SeedLinkStationKey, SeedLinkStationSubscription,
    SeedLinkTransportSecurity, SequenceDisposition, StationXmlAdmissionProfile, StationXmlLimits,
    StationXmlSnapshotProvenance, WaveformSourceIdentity, admit_stationxml,
};
use eew_protocol::ProducerIdentity;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::regional_station::{
    MAX_REGIONAL_STATIONS, RegionalDeliveryDisposition, RegionalStationRuntime,
};

pub const RECORDED_REGIONAL_SCHEMA: &str = "eew.recorded-regional-ingress/1";
pub(crate) const RECORDED_MODE: &str = "recorded_replay";
const DECLARED_STATION_EPOCH_REFUSED: &str = "declared_station_epoch_refused";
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
#[derive(Clone, Deserialize, Eq, PartialEq)]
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

struct Topology {
    connections: BTreeMap<String, (String, SeedLinkIngressConnection)>,
    assignments: BTreeMap<SeedLinkStationKey, String>,
}

impl RecordedRegionalConfig {
    fn validate(&self) -> Result<Topology> {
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
                    .insert(
                        connection.id.clone(),
                        (connection.provider_id.clone(), connection.ingress()?),
                    )
                    .is_none(),
                "duplicate connection identity"
            );
        }
        let mut assignments = BTreeMap::new();
        for station in &self.stations {
            let key = SeedLinkStationKey::new(&station.network, &station.station)?;
            ensure!(
                assignments
                    .insert(key.clone(), station.selected_connection.clone())
                    .is_none(),
                "duplicate regional station assignment"
            );
            let (_, connection) = connections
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
        for (_, connection) in connections.values() {
            ensure!(
                connection
                    .session()
                    .subscriptions()
                    .iter()
                    .all(|s| assignments.contains_key(s.key())),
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
        Ok(Topology {
            connections,
            assignments,
        })
    }

    fn snapshots(&self) -> Result<Vec<AdmittedStationXmlSnapshot>> {
        load_snapshots(&self.metadata)
    }

    fn capture_storages(&self) -> Result<BTreeMap<String, Box<dyn CaptureStorage>>> {
        self.connections
            .iter()
            .map(|connection| {
                Ok((
                    connection.id.clone(),
                    crate::development_regional::raw_epochs::open_recorded(
                        &connection.capture_directory,
                    )?,
                ))
            })
            .collect()
    }
}

pub(crate) fn load_snapshots(metadata: &[Metadata]) -> Result<Vec<AdmittedStationXmlSnapshot>> {
    let limits = StationXmlLimits::default();
    let mut total_bytes = 0_usize;
    metadata
        .iter()
        .map(|pin| {
            let bytes = read_snapshot_bytes(pin, limits, &mut total_bytes)?;
            admit_snapshot(pin, limits, &bytes)
        })
        .collect()
}

fn read_snapshot_bytes(
    pin: &Metadata,
    limits: StationXmlLimits,
    total_bytes: &mut usize,
) -> Result<Vec<u8>> {
    let bytes = read_bounded(&pin.path, limits.config().max_document_bytes)?;
    *total_bytes = total_bytes
        .checked_add(bytes.len())
        .context("metadata byte accounting overflow")?;
    ensure!(
        *total_bytes <= MAX_METADATA_TOTAL_BYTES,
        "combined metadata exceeds 64 MiB"
    );
    Ok(bytes)
}

fn admit_snapshot(
    pin: &Metadata,
    limits: StationXmlLimits,
    bytes: &[u8],
) -> Result<AdmittedStationXmlSnapshot> {
    ensure!(hash(bytes) == pin.sha256, "metadata SHA-256 mismatch");
    let profile = StationXmlAdmissionProfile::from_parser_identity(&pin.parser_identity)?;
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new(&pin.provider_id)?,
        EndpointId::new(&pin.endpoint_id)?,
        TransportSessionId::new(&pin.session_id)?,
        pin.retrieved_at,
        &pin.source_url,
    )?
    .with_admission_profile(profile);
    Ok(admit_stationxml(bytes, provenance, limits)?)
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
    let topology = config.validate()?;
    let snapshots = config.snapshots()?;
    let storages = config.capture_storages()?;
    let mut host = RecordedHost::new(topology, producer, working_retirement)?;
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
    output.record(&json!({"record_type":"header", "schema_version":output_schema, "execution_mode":RECORDED_MODE, "prospective_metrics_eligible":false, "descriptor_sha256":hash(&descriptor), "clock_boundary":"authored processing clocks; original transport clocks retained; no captured-latency claim", "provider_contacted":false, "warning_capability":false, "experimental":true}))?;
    host.deliver(&config.deliveries, &storages, &snapshots, &mut output)?;
    let summary = host.finish(config.finish_clock, output_schema, &mut output)?;
    output.record(&summary)?;
    output.flush()?;
    output.get_ref().sync_all()?;
    Ok(summary)
}

struct RecordedHost {
    topology: Topology,
    runtime: RegionalStationRuntime,
    working_retirement: bool,
    evidence_class: Option<EvidenceClass>,
    last_clock: Option<MonotonicTimestamp>,
    deliveries: u64,
    refused: u64,
    redundant: u64,
    overlaps: u64,
    reset_recovery: reset_order::Recovery,
    failover: Option<failover::ColdFailover>,
    source: Option<source::Track>,
    direct_motion: Option<direct_motion::Track>,
    observed_policy: Option<policy::Track>,
    vertical_counts: Option<vertical_counts::Track>,
}

impl RecordedHost {
    fn new(
        topology: Topology,
        producer: ProducerIdentity,
        working_retirement: bool,
    ) -> Result<Self> {
        let assignments = topology.assignments.clone().into_iter().collect();
        let runtime = if working_retirement {
            RegionalStationRuntime::new_with_working_retirement(assignments, producer)?
        } else {
            RegionalStationRuntime::new(assignments, producer)?
        };
        Ok(Self {
            topology,
            runtime,
            working_retirement,
            evidence_class: None,
            last_clock: None,
            deliveries: 0,
            refused: 0,
            redundant: 0,
            overlaps: 0,
            reset_recovery: reset_order::Recovery::default(),
            failover: None,
            source: None,
            direct_motion: None,
            observed_policy: None,
            vertical_counts: None,
        })
    }

    fn check_topology(&self, topology: &Topology) -> Result<()> {
        ensure!(
            self.topology.assignments == topology.assignments,
            "recorded segment changed station assignments"
        );
        let current = &self.topology.connections;
        ensure!(
            current.len() == topology.connections.len()
                && topology
                    .connections
                    .iter()
                    .all(|(id, (provider, ingress))| {
                        current
                            .get(id)
                            .is_some_and(|(expected_provider, expected_ingress)| {
                                provider == expected_provider
                                    && ingress.session() == expected_ingress.session()
                            })
                    }),
            "recorded segment changed connection identity or subscriptions"
        );
        Ok(())
    }

    fn deliver(
        &mut self,
        deliveries: &[Delivery],
        storages: &BTreeMap<String, Box<dyn CaptureStorage>>,
        snapshots: &[AdmittedStationXmlSnapshot],
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        for delivery in deliveries {
            self.deliver_one(
                delivery,
                storages,
                &snapshots[delivery.metadata_index],
                None,
                output,
            )?;
        }
        Ok(())
    }

    fn deliver_one(
        &mut self,
        delivery: &Delivery,
        storages: &BTreeMap<String, Box<dyn CaptureStorage>>,
        snapshot: &AdmittedStationXmlSnapshot,
        original_order: Option<&reset_order::VerifiedOrder>,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        self.advance_clock(delivery.processing_clock)?;
        let index = self.deliveries;
        self.deliveries = index
            .checked_add(1)
            .context("recorded regional delivery count overflow")?;
        let (_, connection) = self
            .topology
            .connections
            .get_mut(&delivery.connection)
            .context("validated connection disappeared")?;
        let storage = storages
            .get(&delivery.connection)
            .context("validated capture root disappeared")?;
        let verified = verify_manifest_file(storage.as_ref(), &delivery.manifest_file)?;
        ensure!(
            verified.receipt().manifest_sha256 == delivery.manifest_sha256,
            "capture manifest SHA-256 differs from the descriptor"
        );
        timing::mark("capture_verified", index);
        let input_evidence = verified.record().metadata().evidence_class();
        self.evidence_class = Some(
            self.evidence_class
                .map_or(input_evidence, |current| current.max(input_evidence))
                .for_historical_replay(),
        );
        let receipt = verified.receipt().clone();
        let authorized_order = self.reset_recovery.sequence(
            &delivery.connection,
            connection.session(),
            &verified,
            original_order,
        )?;
        let admission = match &authorized_order {
            Some((station, sequence)) => connection.admit_verified_after_recorded_reset(
                &verified,
                &[snapshot],
                station,
                *sequence,
            ),
            None => connection.admit_verified(&verified, &[snapshot]),
        };
        match admission {
            Ok(admission) => {
                timing::mark("waveform_admitted", index);
                let normalization = admission.record.summary();
                let overlap = matches!(
                    admission.sequence,
                    SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }
                );
                if !overlap && authorized_order.is_some() {
                    self.reset_recovery
                        .recovered(&delivery.connection, &admission.station);
                }
                let withheld = if !overlap && let Some(failover) = &self.failover {
                    failover.withhold(
                        &self.runtime,
                        &admission.station,
                        &delivery.connection,
                        &admission.record,
                        &normalization,
                    )?
                } else {
                    None
                };
                let mut retained_record = None;
                let update = if overlap {
                    self.overlaps += 1;
                    None
                } else if withheld.is_some() {
                    self.refused += 1;
                    None
                } else {
                    let clock = ManualClock::new(
                        delivery.processing_clock.utc,
                        delivery.processing_clock.monotonic,
                    );
                    let record = Arc::new(admission.record);
                    retained_record = (self.source.is_some() || self.vertical_counts.is_some())
                        .then(|| record.clone());
                    let update = self.runtime.ingest(&delivery.connection, record, &clock)?;
                    timing::mark("station_processed", index);
                    if let Some(failover) = &mut self.failover {
                        failover.observe(
                            &self.runtime,
                            &admission.station,
                            &delivery.connection,
                            &normalization,
                            update.disposition,
                        );
                    }
                    Some(update)
                };
                if let Some(update) = &update {
                    match update.disposition {
                        RegionalDeliveryDisposition::Processed => {}
                        RegionalDeliveryDisposition::EquivalentRedundant => self.redundant += 1,
                        _ => self.refused += 1,
                    }
                    for (retirement, discarded) in &update.retired_groups {
                        output.record(&json!({"record_type":"metadata_group_retired","connection":delivery.connection,"closed_progress":retirement,"pending_refinements_discarded":discarded}))?;
                    }
                }
                let mut event = json!({"record_type":"delivery", "index":index, "connection":delivery.connection, "capture":receipt, "normalization":normalization, "sequence":admission.sequence, "processing_clock":delivery.processing_clock, "transport_overlap_withheld":overlap, "disposition":update.as_ref().map(|u|u.disposition), "failure":update.as_ref().and_then(|u|u.failure.as_ref()), "products":update.as_ref().map(|u|&u.products)});
                if self.working_retirement {
                    event["input_observation"] =
                        json!(update.as_ref().and_then(|u| u.input_observation.as_ref()));
                }
                if let Some(withheld) = withheld {
                    event["failover_withheld"] = withheld;
                }
                if let Some(failure) = update
                    .as_ref()
                    .and_then(|item| item.motion_failure.as_ref())
                {
                    event["motion_failure"] = json!(failure);
                }
                output.record(&event)?;
                if let Some(update) = &update {
                    record_frame_observations(
                        &update.frame_observations,
                        delivery.processing_clock,
                        self.deliveries,
                        output,
                    )?;
                    if self.runtime.selected_connection(&admission.station)
                        == Some(delivery.connection.as_str())
                        && let (Some(track), Some(record)) =
                            (&mut self.vertical_counts, retained_record.as_ref())
                    {
                        track.ingest(
                            &admission.station,
                            &delivery.connection,
                            record,
                            delivery.processing_clock,
                            self.deliveries,
                            output,
                        )?;
                    }
                    self.observe_direct_motion(
                        &update.products,
                        delivery.processing_clock,
                        output,
                    )?;
                    self.observe_source(
                        &admission.station,
                        retained_record.as_deref(),
                        update,
                        delivery.processing_clock,
                        output,
                    )?;
                }
            }
            Err(error) => {
                self.refused += 1;
                if let Some(failover) = &mut self.failover {
                    failover.clear_loss(&self.runtime, &delivery.connection);
                }
                let mut event = json!({"record_type":"delivery_refused", "index":index,
                    "connection":delivery.connection,"capture":receipt,
                    "processing_clock":delivery.processing_clock,"reason":error.to_string()});
                let mut affected = None;
                if let SeedLinkIngressError::Normalization(NormalizationError::MissingEpoch {
                    canonical_source,
                    end_unix_nanos,
                    ..
                }) = &error
                {
                    // MissingEpoch follows exact provider, station and subscription checks.
                    let source = WaveformSourceIdentity::from_fdsn_source_id(canonical_source)?;
                    let station = SeedLinkStationKey::new(source.network(), source.station())?;
                    let sequence = verified.record().metadata().identity().sequence().get();
                    let disposition =
                        authorized_order
                            .as_ref()
                            .map(|(_, order)| *order)
                            .or_else(|| {
                                connection.resume().cursor(&station).map(|last| {
                                    SequenceDisposition::following(
                                        connection.session().protocol(),
                                        last,
                                        sequence,
                                    )
                                })
                            });
                    if !matches!(
                        disposition,
                        Some(
                            SequenceDisposition::Duplicate { .. }
                                | SequenceDisposition::Reordered { .. }
                        )
                    ) {
                        let clock = ManualClock::new(
                            delivery.processing_clock.utc,
                            delivery.processing_clock.monotonic,
                        );
                        if let Some(terminal) = self.runtime.refuse_recorded_station_epoch(
                            &station,
                            &delivery.connection,
                            canonical_source,
                            UtcTimestamp::from_unix_nanos(*end_unix_nanos)?,
                            &clock,
                            DECLARED_STATION_EPOCH_REFUSED,
                        )? {
                            self.reset_recovery.refused(
                                &delivery.connection,
                                &station,
                                original_order,
                            );
                            event["scope"] = json!(DECLARED_STATION_EPOCH_REFUSED);
                            event["terminal_motion_products"] = json!(terminal);
                            affected = Some((station, terminal));
                        }
                    }
                }
                output.record(&event)?;
                if let Some(track) = &mut self.vertical_counts {
                    let frame = eew_ingest::parse_exact_frame(
                        connection.session().protocol(),
                        verified.record().payload(),
                        connection.session().frame_limits(),
                    )
                    .ok();
                    track.refused(
                        &delivery.connection,
                        frame.as_ref(),
                        delivery.processing_clock,
                        self.deliveries,
                        output,
                    )?;
                }
                if let Some((station, products)) = affected {
                    self.observe_direct_motion(&products, delivery.processing_clock, output)?;
                    if let Some(source) = &mut self.source {
                        source.withdraw_stations(
                            &[station],
                            delivery.processing_clock,
                            self.deliveries,
                            DECLARED_STATION_EPOCH_REFUSED,
                            output,
                        )?;
                    }
                }
            }
        }
        if let (Some(policy), Some(direct)) = (&mut self.observed_policy, &self.direct_motion)
            && policy.uses_original_receipts()
            && policy.expiry_due(delivery.processing_clock)
        {
            policy.observe(
                direct.current_products(),
                delivery.processing_clock,
                self.deliveries,
                output,
            )?;
        }
        Ok(())
    }

    fn advance_clock(&mut self, reading: ClockReading) -> Result<()> {
        ensure!(
            self.last_clock.is_none_or(|last| reading.monotonic >= last),
            "processing clock regressed across recorded deliveries"
        );
        if let Some(policy) = &mut self.observed_policy {
            policy.advance_clock(reading)?;
        }
        self.last_clock = Some(reading.monotonic);
        Ok(())
    }

    fn observe_source(
        &mut self,
        station: &SeedLinkStationKey,
        record: Option<&eew_core::NormalizedWaveformRecord>,
        update: &crate::regional_station::RegionalStationUpdate,
        reading: ClockReading,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let Some(source) = &mut self.source else {
            return Ok(());
        };
        if source.local_magnitude_enabled() {
            let mut windows = self.runtime.take_local_magnitude_waveforms(station);
            if let Some(failure) = update.failure.as_ref().or(update.motion_failure.as_ref()) {
                windows = Err(failure.clone());
            }
            source.admit_magnitude(station, windows, reading, self.deliveries, output)?;
        }
        source.observe(station, record, update, reading, self.deliveries, output)
    }

    fn observe_direct_motion(
        &mut self,
        parents: &[eew_protocol::ProductEnvelope],
        reading: ClockReading,
        output: &mut impl RecordOutput,
    ) -> Result<()> {
        let Some(track) = &mut self.direct_motion else {
            return Ok(());
        };
        let changed = track.observe(parents, reading, self.deliveries, output)?;
        if let Some(policy) = &mut self.observed_policy
            && (changed || policy.expiry_due(reading))
        {
            policy.observe(track.current_products(), reading, self.deliveries, output)?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        finish_clock: ClockReading,
        output_schema: &str,
        output: &mut impl RecordOutput,
    ) -> Result<Value> {
        self.advance_clock(finish_clock)?;
        let clock = ManualClock::new(finish_clock.utc, finish_clock.monotonic);
        for (station, update) in self.runtime.advance(&clock, true)? {
            if update.failure.is_some() {
                self.refused += 1;
            }
            for (retirement, discarded) in &update.retired_groups {
                output.record(&json!({"record_type":"metadata_group_retired","closed_progress":retirement,"pending_refinements_discarded":discarded}))?;
            }
            let mut event = json!({"record_type":"station_finished", "network":station.network(), "station":station.station(), "processing_clock":finish_clock, "failure":update.failure, "products":update.products});
            if let Some(failure) = &update.motion_failure {
                event["motion_failure"] = json!(failure);
            }
            output.record(&event)?;
            record_frame_observations(
                &update.frame_observations,
                finish_clock,
                self.deliveries,
                output,
            )?;
            self.observe_direct_motion(&update.products, finish_clock, output)?;
            self.observe_source(&station, None, &update, finish_clock, output)?;
        }
        if let Some(source) = &mut self.source {
            source.withdraw(
                finish_clock,
                self.deliveries,
                "end_of_recorded_input",
                output,
            )?;
        }
        if let Some(track) = &mut self.direct_motion {
            track.finish(finish_clock, self.deliveries, output)?;
        }
        if let Some(track) = &mut self.observed_policy {
            track.observe([], finish_clock, self.deliveries, output)?;
        }
        if let Some(track) = &mut self.vertical_counts {
            track.advance(finish_clock, self.deliveries, true, output)?;
        }
        let cursors: Vec<_> = self.topology.connections.iter().flat_map(|(id, (_, connection))| {
            connection.session().subscriptions().iter().map(|s| json!({"connection":id, "network":s.key().network(), "station":s.key().station(), "durable_resume_sequence":connection.resume().cursor(s.key())})).collect::<Vec<_>>()
        }).collect();
        let mut result = json!({"record_type":"finalization", "schema_version":output_schema, "execution_mode":RECORDED_MODE, "evidence_class":self.evidence_class.unwrap_or(EvidenceClass::ComponentOnly), "prospective_metrics_eligible":false, "complete_exposure":false, "deliveries":self.deliveries, "refused":self.refused, "equivalent_redundant":self.redundant, "transport_overlaps_withheld":self.overlaps, "stations":self.runtime.summaries(), "cursors":cursors, "provider_contacted":false, "warning_capability":false, "experimental":true, "continuous_runtime":false});
        if let Some(source) = &self.source {
            result["native_source"] = json!(source.summary());
        }
        if let Some(track) = &self.direct_motion {
            result["native_direct_motion"] = track.summary();
        }
        if let Some(track) = &self.observed_policy {
            result["native_observed_policy"] = track.summary();
        }
        if let Some(track) = &self.vertical_counts {
            result["qualified_vertical_counts"] = track.summary();
        }
        Ok(result)
    }
}

pub(crate) fn read_track_configuration(
    path: &Path,
    sha256: &str,
    bound: usize,
    track: &str,
) -> Result<Vec<u8>> {
    ensure!(
        path.is_absolute(),
        "recorded {track} configuration path must be absolute"
    );
    eew_protocol::Sha256Hex::parse(sha256).map_err(anyhow::Error::msg)?;
    let bytes = read_bounded(path, bound)?;
    ensure!(
        hash(&bytes) == sha256,
        "recorded {track} configuration SHA-256 differs"
    );
    Ok(bytes)
}

fn record_frame_observations(
    observations: &[eew_backend::live_station::StationFrameObservation],
    clock: ClockReading,
    deliveries: u64,
    output: &mut impl RecordOutput,
) -> Result<()> {
    for observation in observations {
        output.record(&json!({
            "record_type":"station_frame_observed", "after_delivery_count":deliveries,
            "processing_clock":clock, "observation":observation,
        }))?;
    }
    Ok(())
}

trait RecordOutput {
    fn record(&mut self, value: &Value) -> Result<()>;
}

impl RecordOutput for BufWriter<std::fs::File> {
    fn record(&mut self, value: &Value) -> Result<()> {
        serde_json::to_writer(&mut *self, value)?;
        self.write_all(b"\n")?;
        Ok(())
    }
}
