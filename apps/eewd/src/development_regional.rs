//! Explicit finite regional development ingress. Original enabled station
//! profiles retain their provider/rights/storage limits; compatible subscriptions
//! share one v4 connection. Durable capture precedes bounded station dispatch.
//! Default runs remain finite. Explicit cold recovery accepts only a pinned,
//! finalized predecessor; crash-tail and continuous qualification remain open.

mod capture_grants;
mod checkpoint;
mod conditional_decisions;
mod conditional_policy;
mod derived;
mod grant_handoff;
mod journal_segments;
mod nowcast;
mod observed_policy;
mod site_arrivals;
mod source_prediction;
pub use observed_policy::replay_observed_policy;
mod predecessor;
pub(crate) mod raw_epochs;
#[cfg(test)]
#[path = "../tests/common/regional.rs"]
mod regional_fixture;
pub mod rolling;
mod shadow;
mod source;
mod source_archive;
mod standby;
mod station_view;
mod vertical_counts;
mod vertical_motion;
pub use predecessor::PredecessorInput;
pub use rolling::{RollingConfig, RollingRunOptions, run_rolling, run_rolling_with};
pub use source::SourceSignature;
pub use source_archive::inspect_regional_event_archive;
pub use station_view::{RegionalSourceViews, StationViewRequest};

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{BufWriter, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc as synchronous,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use eew_capture::{
    CaptureError, CaptureReceipt, CaptureStorage,
    verify_capture_directory_count_concurrent_with_progress, verify_manifest_file,
};
use eew_core::{
    Clock, ClockError, ClockReading, ComponentInputDisposition, ConfigValidationContext,
    DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, DevelopmentCaptureObservations, DevelopmentSeedLinkFormat,
    GroundworkPipeline, MAX_CONFIGURATION_BYTES, NormalizationError, ResponsePreparationCache,
    SeedLinkCaptureEvent, SeedLinkCarryover, SeedLinkIngressConnection, SeedLinkIngressError,
    ValidatedConfig, ValidatedSeedLinkProvider, run_development_regional_seedlink_capture,
    run_development_regional_seedlink_capture_buffered_with_carryover,
    run_development_regional_seedlink_capture_with_shadow,
};
use eew_domain::UtcTimestamp;
use eew_ingest::{
    AdmittedStationXmlSnapshot, SeedLinkSessionConfig, SeedLinkStationKey, SequenceDisposition,
};
use eew_protocol::{ProducerIdentity, ProductEnvelope};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch};

use crate::{
    recorded_regional::{
        DirectMotionSelection, Metadata, SourceSelection, Station,
        failover::{self, ColdFailover},
        load_snapshots, read_bounded,
    },
    regional_station::{
        RegionalDeliveryDisposition, RegionalStationRuntime, RegionalStationUpdate,
        assembly::{PhysicalAssembly, StationTriplet},
    },
};

pub const DEVELOPMENT_REGIONAL_SCHEMA: &str = "eew.development-regional/1";
const MAX_CONNECTIONS: usize = 8;
const MAX_PROFILES: usize = 128;
const MAX_DESCRIPTOR_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;
// A run starts with one large product per station within about a second; a
// two-core host needed over 1.6 s to write that burst. A writer that stays
// behind still fills the queue and stops the run.
const JOURNAL_QUEUE_CAPACITY: usize = 1024;
pub(crate) const MAX_JOURNAL_BYTES: usize = 64 * 1024 * 1024;
pub(crate) const MAX_JOURNAL_LINE_BYTES: usize = 8 * 1024 * 1024;
const SCIENTIFIC_WORKERS: usize = 2;
const RESPONSE_PREPARATION_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegionalConfig {
    pub schema_version: String,
    pub format: DevelopmentSeedLinkFormat,
    pub connections: Vec<Connection>,
    pub stations: Vec<Station>,
    pub metadata: Vec<Metadata>,
    pub metadata_rights_reference: String,
    pub station_queue_capacity: usize,
    #[serde(default)]
    verified_buffered_capture: bool,
    #[serde(default)]
    verified_capture_handoff_wait_millis: Option<u64>,
    #[serde(default)]
    verified_direct_motion: Option<DirectMotionSelection>,
    #[serde(default)]
    verified_direct_motion_interval_millis: Option<u64>,
    #[serde(default)]
    verified_direct_motion_journal_maximum_epochs: Option<u8>,
    #[serde(default)]
    verified_observed_policy: Option<crate::recorded_regional::PolicySelection>,
    #[serde(default)]
    verified_observed_policy_publication_epochs:
        Option<crate::regional_policy_publication::PublicationEpochs>,
    #[serde(default)]
    verified_station_assembly: Option<PhysicalAssembly>,
    #[serde(default)]
    verified_station_response_preparation_utc_nanos: Option<UtcTimestamp>,
    #[serde(default)]
    verified_station_diagnostics: bool,
    #[serde(default)]
    verified_station_displacement: Option<eew_core::DisplacementStartup>,
    #[serde(default)]
    verified_vertical_counts: Option<vertical_counts::Selection>,
    #[serde(default)]
    verified_vertical_motion: Option<vertical_motion::Selection>,
    #[serde(default)]
    verified_journal_encoding: journal_segments::Encoding,
    #[serde(default)]
    verified_journal_maximum_epochs: Option<u8>,
    #[serde(default)]
    verified_raw_capture_epochs: Option<raw_epochs::Layout>,
    #[serde(default)]
    verified_source: Option<SourceSelection>,
    #[serde(default)]
    verified_source_sites: Option<site_arrivals::Selection>,
    #[serde(default)]
    verified_source_prediction: Option<source_prediction::Selection>,
    #[serde(default)]
    verified_conditional_source_policy: Option<crate::recorded_regional::PolicySelection>,
    #[serde(default)]
    verified_standbys: Vec<failover::Replacement>,
}

/// Returns `true` only when the regional descriptor parses cleanly, contains at
/// least one connection profile, and every configured SeedLink host is a local
/// loopback address (`127.0.0.1`, `::1`, or `localhost`).
///
/// Local loopback fixtures stamp synthetic data from the host clock and should
/// not contact public internet NTP servers or skew against host-clock fixtures.
pub fn descriptor_uses_only_loopback_endpoints(path: &Path) -> bool {
    let Ok(bytes) = read_bounded(path, MAX_DESCRIPTOR_BYTES) else {
        return false;
    };
    let Ok(config) = serde_json::from_slice::<RegionalConfig>(&bytes) else {
        return false;
    };
    if config.connections.is_empty() {
        return false;
    }
    for connection in &config.connections {
        if connection.profiles.is_empty() {
            return false;
        }
        for profile in &connection.profiles {
            let Ok(raw) = read_bounded(&profile.path, MAX_CONFIGURATION_BYTES) else {
                return false;
            };
            let Ok(text) = std::str::from_utf8(&raw) else {
                return false;
            };
            let Ok(doc) = text.parse::<toml::Table>() else {
                return false;
            };
            let Some(host) = doc
                .get("provider")
                .and_then(toml::Value::as_table)
                .and_then(|provider| provider.get("seedlink"))
                .and_then(toml::Value::as_table)
                .and_then(|seedlink| seedlink.get("host"))
                .and_then(toml::Value::as_str)
            else {
                return false;
            };
            let is_loopback = host.eq_ignore_ascii_case("localhost")
                || host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback());
            if !is_loopback {
                return false;
            }
        }
    }
    true
}

fn displacement_declaration(startup: eew_core::DisplacementStartup) -> Value {
    json!({
        "method": startup.identity(),
        "startup": startup,
        "response_epoch_preparation": "pinned_before_intake",
        "warning_capability": false,
    })
}

impl RegionalConfig {
    fn vertical_count_sources(
        &self,
    ) -> Result<BTreeMap<SeedLinkStationKey, vertical_counts::ResolvedSource>> {
        self.verified_vertical_counts
            .as_ref()
            .map(|selection| selection.resolve(self.format))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn vertical_motion_sources(
        &self,
    ) -> Result<BTreeMap<SeedLinkStationKey, vertical_motion::ResolvedSource>> {
        self.verified_vertical_motion
            .as_ref()
            .map(vertical_motion::Selection::resolve)
            .transpose()
            .map(Option::unwrap_or_default)
    }

    fn triplets(&self) -> Result<BTreeMap<SeedLinkStationKey, StationTriplet>> {
        self.verified_station_assembly
            .as_ref()
            .map(PhysicalAssembly::resolve)
            .transpose()
            .map(Option::unwrap_or_default)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    pub id: String,
    pub profiles: Vec<Profile>,
    #[serde(default)]
    verified_capture_successors: Vec<capture_grants::Successor>,
}

pub use eew_protocol::signed::capture_grant::ProfilePin as Profile;

struct PreparedConnection {
    id: String,
    configs: Vec<ValidatedConfig>,
    verified_buffered_capture: bool,
    profile: ValidatedSeedLinkProvider,
    original_profiles: usize,
    diagnostics: Arc<checkpoint::OwnedStorage>,
    storage: Arc<checkpoint::OwnedStorage>,
    grant: Option<capture_grants::Identity>,
    continuation: Option<capture_grants::Continuation>,
}

impl PreparedConnection {
    fn capture_registrations(
        &self,
    ) -> impl Iterator<Item = Result<capture_grants::StorageRegistration>> {
        std::iter::once(capture_grants::StorageRegistration::from_config(
            &self.configs[0],
        ))
        .chain(self.continuation.iter().flat_map(|plan| {
            plan.successors
                .iter()
                .map(capture_grants::SuccessorPlan::storage)
        }))
    }
}

struct AuthorityFailure {
    diagnostic: String,
    station_category: Option<&'static str>,
}

#[derive(Debug, thiserror::Error)]
#[error("{detail}")]
struct JournalPressure {
    detail: &'static str,
    station_category: &'static str,
}

impl JournalPressure {
    const fn byte_limit(detail: &'static str) -> Self {
        Self {
            detail,
            station_category: eew_backend::live_station::view::REGIONAL_JOURNAL_BYTE_LIMIT,
        }
    }

    const fn free_space(detail: &'static str) -> Self {
        Self {
            detail,
            station_category: eew_backend::live_station::view::REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
        }
    }
}

struct Authority {
    failure: Mutex<Option<AuthorityFailure>>,
    stop: watch::Sender<bool>,
    leases: Mutex<Vec<Arc<fs::File>>>,
}

impl Authority {
    fn fail(&self, reason: impl Into<String>) {
        self.record_failure(reason, None);
    }

    fn fail_journal(&self, reason: &'static str, error: &anyhow::Error) {
        let category = error
            .downcast_ref::<JournalPressure>()
            .map(|pressure| pressure.station_category);
        self.record_failure(reason, category);
    }

    fn record_failure(&self, reason: impl Into<String>, station_category: Option<&'static str>) {
        if let Ok(mut failure) = self.failure.lock() {
            failure.get_or_insert_with(|| AuthorityFailure {
                diagnostic: reason.into(),
                station_category,
            });
        }
        self.stop.send_replace(true);
    }

    fn failure(&self) -> Option<String> {
        self.failure.lock().map_or_else(
            |_| Some("regional authority state poisoned".to_owned()),
            |failure| failure.as_ref().map(|fault| fault.diagnostic.clone()),
        )
    }

    fn station_failure_category(&self) -> Option<&'static str> {
        self.failure.lock().map_or_else(
            |_| Some(station_view::PROCESSING_FAILURE),
            |failure| {
                failure.as_ref().map(|fault| {
                    fault
                        .station_category
                        .unwrap_or(station_view::PROCESSING_FAILURE)
                })
            },
        )
    }
}

/// Serialize clock reads across station workers before observing their order.
/// Locking after a read could mistake scheduling order for a clock regression.
struct AuthorityClock {
    inner: Arc<dyn Clock>,
    last: Mutex<Option<eew_domain::MonotonicTimestamp>>,
    authority: Arc<Authority>,
}

impl Clock for AuthorityClock {
    fn now(&self) -> std::result::Result<ClockReading, ClockError> {
        let mut last = self.last.lock().map_err(|_| {
            self.authority.fail("regional clock state poisoned");
            ClockError::Poisoned
        })?;
        let reading = self.inner.now().inspect_err(|error| {
            self.authority.fail(format!("regional clock: {error}"));
        })?;
        if last.is_some_and(|last| reading.monotonic < last) {
            self.authority
                .fail("regional authority monotonic clock moved backwards");
            return Err(ClockError::MonotonicMovedBackwards);
        }
        *last = Some(reading.monotonic);
        Ok(reading)
    }
}

#[derive(Clone)]
struct Journal {
    sender: synchronous::SyncSender<JournalWork>,
    sealed: Arc<AtomicBool>,
    authority: Arc<Authority>,
    terminal: Option<Arc<Mutex<Option<Value>>>>,
}

impl Journal {
    fn emit(&self, value: Value) {
        self.try_emit(value);
    }

    fn try_emit(&self, value: Value) -> bool {
        // Keep the reserved seal and further queue admission ordered, with no
        // storage calls while holding the lock.
        let _guard = match &self.terminal {
            Some(terminal) => match terminal.lock() {
                Ok(slot) => Some(slot),
                Err(_) => {
                    self.authority
                        .fail("regional journal terminal state poisoned");
                    return false;
                }
            },
            None => None,
        };
        if self.sealed.load(Ordering::Acquire) {
            self.authority
                .fail("regional journal finalized; late result withheld");
            return false;
        }
        if self
            .sender
            .try_send(JournalWork::Event {
                value,
                queued_at: Instant::now(),
            })
            .is_err()
        {
            self.authority
                .fail("regional journal unavailable or queue capacity exhausted");
            return false;
        }
        true
    }

    fn seal(&self, value: Value) -> bool {
        if let Some(terminal) = &self.terminal {
            match terminal.lock() {
                Ok(mut slot) if !self.sealed.load(Ordering::Acquire) => {
                    *slot = Some(value);
                    self.sealed.store(true, Ordering::Release);
                    true
                }
                _ => {
                    self.authority
                        .fail("regional journal terminal state unavailable");
                    false
                }
            }
        } else {
            let admitted = self.try_emit(value);
            self.sealed.store(true, Ordering::Release);
            admitted
        }
    }

    async fn confirm_checkpoint(&self, deadline: Duration) -> Result<()> {
        let result = async {
            let (acknowledge, confirmed) = oneshot::channel();
            self.sender
                .try_send(JournalWork::Confirm(acknowledge))
                .map_err(|_| anyhow::anyhow!("checkpoint initialization queue unavailable"))?;
            tokio::time::timeout(deadline, confirmed)
                .await
                .context("checkpoint initialization deadline")?
                .context("checkpoint initialization outcome unknown")?;
            ensure!(
                self.authority.failure().is_none(),
                "checkpoint initialization failed"
            );
            Ok(())
        }
        .await;
        if result.is_err() {
            self.authority
                .fail("regional checkpoint initialization outcome unknown");
        }
        result
    }
}

enum JournalWork {
    Event { value: Value, queued_at: Instant },
    Confirm(oneshot::Sender<()>),
}

fn observe_event_queue_age(peak: &mut Option<u64>, queued_at: Instant) {
    let age_nanos = u64::try_from(queued_at.elapsed().as_nanos()).unwrap_or(u64::MAX);
    *peak = (*peak).max(Some(age_nanos));
}

#[derive(Deserialize, Serialize)]
struct JournalSummary {
    lines_written: u64,
    bytes_written: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    peak_event_queue_age_nanos: Option<u64>,
    failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    segments: Option<journal_segments::Summary>,
}

#[derive(Clone, Copy)]
struct JournalStoragePolicy {
    encoding: journal_segments::Encoding,
    maximum_epochs: Option<u8>,
    minimum_free_bytes: u64,
    segment_bytes: Option<usize>,
}

fn start_selected_journal(
    path: &Path,
    storage: JournalStoragePolicy,
    authority: Arc<Authority>,
    checkpoint: Option<checkpoint::Writer>,
) -> Result<(Journal, oneshot::Receiver<JournalSummary>)> {
    if let Some(segment_bytes) = storage.segment_bytes {
        journal_segments::start(
            &journal_segments::directory(path),
            storage.minimum_free_bytes,
            segment_bytes,
            storage.encoding,
            storage.maximum_epochs,
            authority,
            checkpoint,
        )
    } else {
        start_journal(
            path,
            storage.minimum_free_bytes,
            MAX_JOURNAL_BYTES,
            authority,
            checkpoint,
        )
    }
}

fn spawn_journal_writer(
    operation: impl FnOnce() -> JournalSummary + Send + 'static,
) -> std::io::Result<oneshot::Receiver<JournalSummary>> {
    spawn_owned_io("eew-regional-journal", operation)
}

fn spawn_owned_io<T: Send + 'static>(
    name: &str,
    operation: impl FnOnce() -> T + Send + 'static,
) -> std::io::Result<oneshot::Receiver<T>> {
    let (completed, completion) = oneshot::channel();
    let worker = thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            // A deadline can discard this receiver while the worker still owns
            // its storage. A late completion cannot acknowledge that deadline.
            let result = operation();
            completed.send(result).unwrap_or(());
        })?;
    // Waiting for this OS thread in Tokio's blocking pool would make runtime
    // shutdown wait for it even after the asynchronous drain deadline expired.
    drop(worker);
    Ok(completion)
}

async fn observe_owned_io<T: Send + 'static>(
    name: &str,
    deadline: Duration,
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let completion = spawn_owned_io(name, operation)?;
    tokio::time::timeout(deadline, completion)
        .await
        .with_context(|| format!("{name} deadline expired; outcome unknown"))?
        .with_context(|| format!("{name} outcome unknown"))?
}

#[derive(Debug, thiserror::Error)]
enum RawReadBackError {
    #[error("regional raw read-back stalled; outcome unknown")]
    Stalled,
    #[error("regional raw read-back worker could not start: {0}")]
    WorkerStart(#[source] std::io::Error),
    #[error("regional raw read-back worker ended without an outcome")]
    WorkerLost,
    #[error("regional raw read-back storage unavailable: {0}")]
    Storage(#[source] CaptureError),
    #[error(transparent)]
    Invalid(CaptureError),
}

impl From<CaptureError> for RawReadBackError {
    fn from(error: CaptureError) -> Self {
        match &error {
            CaptureError::Io { source, .. } if source.kind() != std::io::ErrorKind::NotFound => {
                Self::Storage(error)
            }
            CaptureError::StorageFailure { .. } => Self::Storage(error),
            _ => Self::Invalid(error),
        }
    }
}

impl RawReadBackError {
    fn unconfirmed_reason(&self) -> Option<&'static str> {
        match self {
            Self::Stalled => Some("no_verified_progress"),
            Self::WorkerStart(_) | Self::WorkerLost => Some("worker_unavailable"),
            Self::Storage(_) => Some("storage_unavailable"),
            Self::Invalid(_) => None,
        }
    }
}

async fn reconcile_raw_capture(
    storage: Arc<dyn CaptureStorage>,
    limit: usize,
    stall_timeout: Duration,
) -> Result<usize, RawReadBackError> {
    let (verified, progress) = watch::channel(());
    let completion = spawn_owned_io("regional raw read-back", move || {
        verify_capture_directory_count_concurrent_with_progress(storage.as_ref(), limit, || {
            verified.send(()).unwrap_or(());
        })
    })
    .map_err(RawReadBackError::WorkerStart)?;
    wait_for_raw_progress(completion, progress, stall_timeout)
        .await?
        .map_err(Into::into)
}

async fn wait_for_raw_progress<T>(
    mut completion: oneshot::Receiver<T>,
    mut progress: watch::Receiver<()>,
    stall_timeout: Duration,
) -> Result<T, RawReadBackError> {
    // Verified work renews the wait when a healthy scan exceeds one interval.
    // A confirmed result requires the worker's complete output.
    let deadline = tokio::time::sleep(stall_timeout);
    tokio::pin!(deadline);
    let mut progress_open = true;
    loop {
        tokio::select! {
            biased;
            () = &mut deadline => return Err(RawReadBackError::Stalled),
            result = &mut completion => {
                return result.map_err(|_| RawReadBackError::WorkerLost);
            }
            advanced = progress.changed(), if progress_open => {
                if advanced.is_ok() {
                    deadline.as_mut().reset(tokio::time::Instant::now() + stall_timeout);
                } else {
                    progress_open = false;
                }
            }
        }
    }
}

async fn observe_predecessor<T: Send + 'static>(
    stall_timeout: Duration,
    operation: impl FnOnce(&dyn Fn()) -> Result<T> + Send + 'static,
) -> Result<T> {
    let (verified, progress) = watch::channel(());
    let completion = spawn_owned_io("regional predecessor verification", move || {
        operation(&|| verified.send(()).unwrap_or(()))
    })
    .map_err(RawReadBackError::WorkerStart);
    let result = async { wait_for_raw_progress(completion?, progress, stall_timeout).await };
    result
        .await
        .map_err(|error| anyhow::anyhow!("regional predecessor verification: {error}"))?
}

async fn observe_closed_progress_witnesses<T: Send + 'static>(
    authority: &Arc<Authority>,
    stall_timeout: Duration,
    operation: impl FnOnce(&dyn Fn()) -> Result<T> + Send + 'static,
) -> Option<T> {
    let lease = authority.clone();
    let (verified, progress) = watch::channel(());
    let result = async {
        let completion = spawn_owned_io("regional closed progress witness", move || {
            // The current and predecessor leases must outlive detached reads.
            let _lease = lease;
            operation(&|| verified.send(()).unwrap_or(()))
        })
        .map_err(RawReadBackError::WorkerStart)?;
        wait_for_raw_progress(completion, progress, stall_timeout).await?
    }
    .await;
    match result {
        Ok(witnesses) => Some(witnesses),
        Err(error) => {
            authority.fail(format!("regional closed progress witness: {error}"));
            None
        }
    }
}

fn start_journal(
    path: &Path,
    minimum_free_bytes: u64,
    maximum_bytes: usize,
    authority: Arc<Authority>,
    mut checkpoint: Option<checkpoint::Writer>,
) -> Result<(Journal, oneshot::Receiver<JournalSummary>)> {
    let file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let directory = path
        .parent()
        .context("regional journal directory")?
        .to_path_buf();
    let (sender, receiver) = synchronous::sync_channel::<JournalWork>(JOURNAL_QUEUE_CAPACITY);
    let sealed = Arc::new(AtomicBool::new(false));
    let journal = Journal {
        sender,
        sealed: sealed.clone(),
        authority: authority.clone(),
        terminal: None,
    };
    // A dedicated writer never occupies an async executor or a scientific slot.
    let worker = spawn_journal_writer(move || {
        let mut output = BufWriter::new(file);
        let mut summary = JournalSummary {
            lines_written: 0,
            bytes_written: 0,
            peak_event_queue_age_nanos: None,
            failure: None,
            sha256: None,
            segments: None,
        };
        let mut digest = Sha256::new();
        let mut last_checkpoint = std::time::Instant::now();
        let outcome = (|| -> Result<()> {
            loop {
                let work = match receiver.recv_timeout(Duration::from_millis(100)) {
                    Ok(work) => Some(work),
                    Err(synchronous::RecvTimeoutError::Timeout)
                        if !sealed.load(Ordering::Acquire) =>
                    {
                        None
                    }
                    Err(_) => break,
                };
                let (value, acknowledge) = match work {
                    Some(JournalWork::Event { value, queued_at }) => {
                        observe_event_queue_age(&mut summary.peak_event_queue_age_nanos, queued_at);
                        (Some(value), None)
                    }
                    Some(JournalWork::Confirm(acknowledge)) => (None, Some(acknowledge)),
                    None => (None, None),
                };
                if let Some(value) = value {
                    if let Some(checkpoint) = &mut checkpoint {
                        checkpoint.observe(&value)?;
                    }
                    let mut bytes = serde_json::to_vec(&value)?;
                    bytes.push(b'\n');
                    ensure!(
                        bytes.len() <= MAX_JOURNAL_LINE_BYTES,
                        JournalPressure::byte_limit("regional journal line capacity")
                    );
                    ensure!(
                        summary.bytes_written.saturating_add(bytes.len()) <= maximum_bytes,
                        JournalPressure::byte_limit("regional journal byte capacity")
                    );
                    ensure!(
                        fs4::available_space(&directory)?
                            >= minimum_free_bytes.saturating_add(bytes.len() as u64),
                        JournalPressure::free_space("regional journal storage pressure")
                    );
                    output.write_all(&bytes)?;
                    output.flush()?;
                    digest.update(&bytes);
                    summary.bytes_written += bytes.len();
                    summary.lines_written += 1;
                }
                if let Some(checkpoint) = &mut checkpoint
                    && (acknowledge.is_some()
                        || (checkpoint.ready_for_periodic_publish()
                            && last_checkpoint.elapsed() >= checkpoint::INTERVAL))
                {
                    ensure!(authority.failure().is_none(), "checkpoint authority failed");
                    output.flush()?;
                    output.get_ref().sync_all()?;
                    checkpoint.publish(checkpoint::Prefix {
                        bytes_written: summary.bytes_written,
                        lines_written: summary.lines_written,
                        sha256: format!("{:x}", digest.clone().finalize()),
                    })?;
                    last_checkpoint = std::time::Instant::now();
                }
                if let Some(acknowledge) = acknowledge {
                    acknowledge.send(()).unwrap_or(());
                }
            }
            output.flush()?;
            output.get_ref().sync_all()?;
            Ok(())
        })();
        if let Err(error) = outcome {
            summary.failure = Some(error.to_string());
            authority.fail_journal("regional journal write failed", &error);
        } else {
            summary.sha256 = Some(format!("{:x}", digest.finalize()));
        }
        summary
    })?;
    Ok((journal, worker))
}

#[derive(Clone)]
struct StationRoute {
    grant_handoff: bool,
    sender: mpsc::Sender<StationMessage>,
    queue_slots: Arc<Semaphore>,
    queue_drops: Arc<AtomicU64>,
    continuity: StationContinuity,
}

enum StationDispatchError {
    Full,
    Closed,
}

impl StationRoute {
    fn for_station<'a>(
        connections: impl ExactSizeIterator<Item = &'a String>,
        continuity: StationContinuity,
        queue_drops: Arc<AtomicU64>,
        capacity: usize,
        grant_handoff: bool,
    ) -> (BTreeMap<String, Self>, mpsc::Receiver<StationMessage>) {
        let mut dedicated = BTreeMap::from([(
            continuity.selected_connection.as_str(),
            Arc::new(Semaphore::new(capacity)),
        )]);
        if let Some(standby) = &continuity.standby {
            dedicated.insert(
                standby.connection.as_str(),
                Arc::new(Semaphore::new(capacity)),
            );
        }
        let redundant = Arc::new(Semaphore::new(capacity));
        let lanes = dedicated.len() + usize::from(connections.len() > dedicated.len());
        // A capture grant can have one outstanding drain or fence per station.
        // Keep that space separate from delivery slots within the same FIFO.
        let (sender, receiver) = mpsc::channel(lanes * capacity + connections.len());
        let routes = connections
            .map(|connection| {
                let queue_slots = dedicated
                    .get(connection.as_str())
                    .unwrap_or(&redundant)
                    .clone();
                (
                    connection.clone(),
                    Self {
                        grant_handoff,
                        sender: sender.clone(),
                        queue_slots,
                        queue_drops: queue_drops.clone(),
                        continuity: continuity.clone(),
                    },
                )
            })
            .collect();
        (routes, receiver)
    }

    fn enqueue(&self, delivery: Delivery) -> Result<(), StationDispatchError> {
        let slot = self.queue_slots.clone().try_acquire_owned().map_err(|_| {
            if self.sender.is_closed() {
                StationDispatchError::Closed
            } else {
                StationDispatchError::Full
            }
        })?;
        self.sender
            .try_send(StationMessage::Delivery(Box::new(delivery), slot))
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => StationDispatchError::Full,
                mpsc::error::TrySendError::Closed(_) => StationDispatchError::Closed,
            })
    }
}

#[derive(Clone)]
struct StationContinuity {
    generation: Arc<AtomicU64>,
    selected_connection: String,
    standby: Option<Arc<standby::Route>>,
    view: Option<station_view::Publisher>,
}

impl StationContinuity {
    fn break_continuity(&self, connection: &str, transport_loss: bool, authority: &Authority) {
        if let Some(standby) = &self.standby {
            if let Err(error) = standby.break_continuity(
                &self.selected_connection,
                connection,
                transport_loss,
                &self.generation,
            ) {
                authority.fail(error.to_string());
            }
        } else if self.selected_connection == connection {
            self.generation.fetch_add(1, Ordering::AcqRel);
        }
    }
}

struct Delivery {
    connection: String,
    grant: Option<usize>,
    receipt: CaptureReceipt,
    /// Relative manifest and chunk names stay bound to their original owner.
    capture_storage: Arc<checkpoint::OwnedStorage>,
    enqueued_at: ClockReading,
    generation: u64,
    standby_generation: Option<u64>,
    transport_sequence: SequenceDisposition,
}

struct StationStandby {
    route: Arc<standby::Route>,
    proof: ColdFailover,
    observed_generation: u64,
    proved_generation: Option<standby::ProofGeneration>,
    recovery_blocked: bool,
}

struct StationIngress {
    connection: SeedLinkIngressConnection,
}

#[derive(Default, Serialize)]
struct StationCounters {
    deliveries_dequeued: u64,
    processed_records: u64,
    refused_normalizations: u64,
    equivalent_redundant: u64,
    withheld_redundant: u64,
    native_products: u64,
    generation_resets: u64,
    stale_generation_withheld: u64,
    queue_drops: u64,
    maximum_queue_residence_nanos: u64,
    maximum_receipt_to_processing_nanos: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    maximum_receipt_to_verified_dispatch_nanos: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    journal_admitted_assembly_dispositions: Option<AssemblyDispositions>,
    #[serde(skip_serializing_if = "is_zero")]
    unknown_tail_withheld: u64,
}

impl StationCounters {
    fn observe_verified_dispatch(&mut self, receipt_to_processing: u64, queue_residence: u64) {
        // Both intervals belong to the same receipt. Removing queue residence
        // gives the host interval through verified raw dispatch.
        self.maximum_receipt_to_verified_dispatch_nanos = self
            .maximum_receipt_to_verified_dispatch_nanos
            .max(receipt_to_processing.checked_sub(queue_residence));
    }

    fn observe_assembly_disposition(&mut self, disposition: &ComponentInputDisposition) {
        let counts = self
            .journal_admitted_assembly_dispositions
            .get_or_insert_with(AssemblyDispositions::default);
        let count = match disposition {
            ComponentInputDisposition::AcceptedPending => &mut counts.accepted_pending,
            ComponentInputDisposition::Late { .. } => &mut counts.late,
            ComponentInputDisposition::Duplicate => &mut counts.duplicate,
            ComponentInputDisposition::OutsideDeclaredTriplet => {
                &mut counts.outside_declared_triplet
            }
        };
        *count = count.saturating_add(1);
    }
}

#[derive(Default, Serialize)]
struct AssemblyDispositions {
    accepted_pending: u64,
    late: u64,
    duplicate: u64,
    outside_declared_triplet: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

struct StationWorker {
    view: Option<station_view::Publisher>,
    key: SeedLinkStationKey,
    selected: String,
    runtime: RegionalStationRuntime,
    ingress: BTreeMap<String, StationIngress>,
    metadata: Arc<[AdmittedStationXmlSnapshot]>,
    generation: Arc<AtomicU64>,
    observed_generation: u64,
    queue_drops: Arc<AtomicU64>,
    counters: StationCounters,
    clock: Arc<AuthorityClock>,
    journal: Journal,
    authority: Arc<Authority>,
    working_retirement: bool,
    station_motion: bool,
    vertical_counts: Option<Box<vertical_counts::Lane>>,
    vertical_motion: Option<Box<vertical_motion::Lane>>,
    direct_motion: Option<nowcast::Dispatch>,
    source: Option<source::Dispatch>,
    source_local_magnitude: bool,
    full_frame_diagnostics: bool,
    offered_receiver_epochs: BTreeMap<String, (eew_domain::ContentHash, eew_domain::ContentHash)>,
    receiver_reoffer_cut: Option<eew_domain::MonotonicTimestamp>,
    reported_motion_failure: bool,
    checkpoint_progress: Option<Value>,
    unknown_tail: Vec<predecessor::UnknownTailFloor>,
    standby: Option<StationStandby>,
    grant_handoff: Option<grant_handoff::StationHandoff>,
    activity: Arc<StationActivity>,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum StationStage {
    WaitingForInput,
    WaitingForWorker,
    Resetting,
    VerifyingCapture,
    Normalizing,
    ProcessingInput,
    Advancing,
    Finishing,
    Publishing,
}

struct StationActivity(Mutex<(StationStage, Instant)>);

impl StationActivity {
    fn new() -> Self {
        Self(Mutex::new((StationStage::WaitingForInput, Instant::now())))
    }

    fn enter(&self, stage: StationStage) {
        if let Ok(mut current) = self.0.lock() {
            *current = (stage, Instant::now());
        }
    }

    fn snapshot(&self) -> Option<Value> {
        let (stage, entered) = *self.0.lock().ok()?;
        Some(json!({
            "stage": stage,
            "host_elapsed_nanos": u64::try_from(entered.elapsed().as_nanos()).unwrap_or(u64::MAX),
        }))
    }
}

impl StationWorker {
    fn checkpoint_identity(snapshot: &Value) -> Value {
        let progress = &snapshot["runtime"]["working_state"]["closed_progress"];
        if let Some(selection) = snapshot.get("checkpoint_standby_selection") {
            json!([
                progress,
                snapshot["selected_connection"],
                selection["proved_generation"],
                selection["channels"][0]["transport_session"]
            ])
        } else {
            progress.clone()
        }
    }

    fn add_frame_observations(
        &self,
        event: &mut Value,
        frames: &[eew_backend::live_station::StationFrameObservation],
    ) -> Result<()> {
        if frames.is_empty() {
            return Ok(());
        }
        if self.full_frame_diagnostics {
            event["frame_observations"] = json!(frames);
        } else {
            let displacement = frames
                .iter()
                .filter_map(|frame| {
                    frame.displacement.as_ref().map(|observation| {
                        json!({
                            "sample_start_utc": frame.components.record_start_utc,
                            "sample_end_exclusive_utc": frame.components.record_end_exclusive_utc,
                            "displacement": observation,
                        })
                    })
                })
                .collect::<Vec<_>>();
            if displacement.is_empty() {
                return Ok(());
            }
            event["displacement_observations"] = json!(displacement);
        }
        event["frame_observations_completed_at"] = json!(self.clock.now()?);
        Ok(())
    }

    fn checkpoint_snapshot(&mut self) -> Option<Value> {
        self.checkpoint_progress.as_ref()?;
        let mut snapshot = self.summary();
        // This checkpoint attests only to the native scientific frontier.
        // Journal admission happens after this snapshot is attached to the row.
        if let Some(station) = snapshot.as_object_mut() {
            station.remove("qualified_vertical_counts");
            station.remove("vertical_motion");
        }
        if self.station_motion {
            if let Some(station) = snapshot.as_object_mut() {
                station.remove("journal_admitted_motion_heads");
            }
            if let Some(runtime) = snapshot["runtime"].as_object_mut() {
                runtime.remove("motion");
            }
        }
        let progress = Self::checkpoint_identity(&snapshot);
        if self.checkpoint_progress.as_ref() == Some(&progress) {
            return None;
        }
        self.checkpoint_progress = Some(progress);
        Some(snapshot)
    }
    fn publish(&mut self, row: Value, products: &[ProductEnvelope]) -> Result<bool> {
        self.activity.enter(StationStage::Publishing);
        let admitted = self.journal.try_emit(row);
        if admitted || !self.station_motion {
            self.counters.native_products = self
                .counters
                .native_products
                .saturating_add(u64::try_from(products.len())?);
        }
        if admitted && self.station_motion {
            self.runtime.admit_journal_motion(&self.key, products)?;
            if let Some(direct_motion) = &self.direct_motion {
                nowcast::offer(direct_motion, products);
            }
        }
        Ok(admitted)
    }

    fn stage_magnitude(
        &mut self,
        update: &RegionalStationUpdate,
        row: &mut Value,
    ) -> Result<source::MagnitudeBatch> {
        if !self.source_local_magnitude {
            return Ok(source::MagnitudeBatch::default());
        }
        let windows = self.runtime.take_local_magnitude_waveforms(&self.key);
        if let Some(failure) = update.failure.as_ref().or(update.motion_failure.as_ref()) {
            row["local_magnitude_failure"] = json!(failure);
            return Ok(source::MagnitudeBatch {
                failed: true,
                ..Default::default()
            });
        }
        match windows {
            Ok(windows) => {
                if !windows.is_empty() {
                    let witnesses = windows
                        .iter()
                        .map(|window| window.station_journal_witness(&update.products))
                        .collect::<Result<Vec<_>, _>>()?;
                    row["local_magnitude_waveforms"] = json!(witnesses);
                }
                Ok(source::MagnitudeBatch {
                    windows,
                    failed: false,
                })
            }
            Err(reason) => {
                row["local_magnitude_failure"] = json!(reason);
                Ok(source::MagnitudeBatch {
                    failed: true,
                    ..Default::default()
                })
            }
        }
    }

    fn offer_source(
        &mut self,
        record: Option<Arc<eew_core::NormalizedWaveformRecord>>,
        update: &RegionalStationUpdate,
        magnitude: source::MagnitudeBatch,
    ) {
        let Some(source) = &self.source else {
            return;
        };
        let reset = update
            .failure
            .as_ref()
            .map(|_| source::Reset::StationProcessingFailed);
        if reset.is_some() {
            self.offered_receiver_epochs.clear();
        }
        let record = record.filter(|record| {
            if source.failed()
                || update.failure.is_some()
                || !update.input_observation.as_ref().is_some_and(|input| {
                    matches!(
                        input.disposition,
                        ComponentInputDisposition::AcceptedPending
                    )
                })
            {
                return false;
            }
            if let Some(cut) = source.receiver_reoffer_at()
                && self.receiver_reoffer_cut != Some(cut)
                && update
                    .assembly_started_at
                    .is_some_and(|reading| reading.monotonic >= cut)
            {
                self.offered_receiver_epochs.clear();
                self.receiver_reoffer_cut = Some(cut);
            }
            let epoch = record.metadata().epoch();
            let witness = (epoch.snapshot_sha256(), epoch.epoch_sha256());
            self.offered_receiver_epochs
                .insert(epoch.source().canonical().to_owned(), witness)
                != Some(witness)
        });
        let receiver = record.map(|record| {
            let prior_finalized = update
                .input_observation
                .as_ref()
                .and_then(|input| input.prior_finalized_start_utc);
            (record, prior_finalized)
        });
        source::offer(
            source,
            &self.key,
            receiver,
            &update.products,
            &update.retired_groups,
            reset,
            magnitude,
        );
    }

    fn select_verified_standby(&mut self, lost_generation: u64) -> Result<bool> {
        let Some(standby) = &mut self.standby else {
            return Ok(false);
        };
        let mut state = standby.route.state()?;
        let transport_loss = state.selected_transport_loss == Some(lost_generation);
        if state.selected {
            if standby
                .proof
                .begin_live_renewal(&self.runtime, &self.key, transport_loss)?
            {
                self.journal
                    .emit(json!({"record_type":"standby_session_unverified",
                    "network":self.key.network(),"station":self.key.station(),
                    "connection":self.selected,"loss_generation":lost_generation,
                    "processing_clock":self.clock.now()?,"sample_loss":"unknown"}));
            }
            state.selected_transport_loss = None;
            return Ok(false);
        }
        if !transport_loss {
            return Ok(false);
        }
        let next = &standby.route.connection;
        if state.standby_generation != standby.observed_generation {
            standby.proof.clear_loss(&self.runtime, next);
            standby.observed_generation = state.standby_generation;
        }
        let primary = self
            .ingress
            .get(&self.selected)
            .context("selected ingress disappeared")?;
        let alternate = self
            .ingress
            .get(next)
            .context("standby ingress disappeared")?;
        let observed = self.clock.now()?;
        let mut event = standby.proof.select_live(
            &mut self.runtime,
            &self.key,
            next,
            (primary.connection.session(), alternate.connection.session()),
            observed,
        )?;
        let selected = event["status"] == "selected";
        event["loss_generation"] = json!(lost_generation);
        event["standby_transport_generation"] = json!(state.standby_generation);
        event["sample_loss"] = json!("unknown");
        event["warning_capability"] = json!(false);
        state.selected_transport_loss = None;
        if selected {
            self.selected.clone_from(next);
            state.selected = true;
            self.observed_generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
            standby.proved_generation = Some(standby::ProofGeneration {
                station_generation: self.observed_generation,
                transport_generation: state.standby_generation,
            });
        }
        drop(state);
        if selected && let Some(snapshot) = self.checkpoint_snapshot() {
            event["checkpoint_station"] = snapshot;
        }
        ensure!(
            self.journal.try_emit(event),
            "regional standby proof journal unavailable"
        );
        if selected && let Some(view) = &self.view {
            view.select(&self.selected, observed);
        }
        Ok(selected)
    }

    fn reset_if_needed(&mut self) -> Result<()> {
        let generation = self.generation.load(Ordering::Acquire);
        if self.protect_pending_generation(generation)? || generation == self.observed_generation {
            return Ok(());
        }
        self.reset_station(generation, false)
    }

    fn reset_station(&mut self, generation: u64, preserve_counts: bool) -> Result<()> {
        self.clear_grant_tails();
        self.offered_receiver_epochs.clear();
        self.activity.enter(StationStage::Resetting);
        if self.station_motion {
            let reason = if preserve_counts {
                "native station input has no matching StationXML epoch"
            } else {
                "selected regional input generation changed"
            };
            let withdrawals = self.runtime.withdraw_connection_motion(
                &self.selected,
                self.clock.as_ref(),
                reason,
            )?;
            if !withdrawals.is_empty() {
                self.publish(json!({"record_type":"station_motion_withdrawal","network":self.key.network(),
                    "station":self.key.station(),"prior_generation":self.observed_generation,"generation":generation,"products":withdrawals}), &withdrawals)?;
                if self.authority.failure().is_some() {
                    return Ok(());
                }
            }
        }
        let previous = self.selected.clone();
        if preserve_counts || !self.select_verified_standby(generation)? {
            if let Some(standby) = &mut self.standby {
                standby.proof.clear_loss(&self.runtime, &self.selected);
            }
            self.runtime.invalidate_connection(&self.selected)?;
            self.observed_generation = generation;
        }
        self.reported_motion_failure = false;
        let mut event = json!({"record_type":"station_reset", "network":self.key.network(), "station":self.key.station(), "generation":self.observed_generation});
        if preserve_counts {
            event["scope"] = json!("native_station");
        } else {
            self.counters.generation_resets += 1;
            if let Some(lane) = &mut self.vertical_counts {
                event["qualified_vertical_counts"] = lane.reset(self.selected != previous);
                if let Some(view) = &self.view {
                    view.clear_count_window();
                }
            }
            if let Some(lane) = &mut self.vertical_motion {
                event["vertical_motion"] = lane.reset()?;
                if let Some(view) = &self.view {
                    view.vertical_motion(lane.snapshot()?);
                }
            }
        }
        if self.working_retirement {
            event["closed_progress_snapshot"] = json!(self.runtime.summaries());
        }
        if self.journal.try_emit(event)
            && let Some(source) = &self.source
        {
            let reset = if preserve_counts {
                source::Reset::NativeNormalizationRefused
            } else {
                source::Reset::SelectedGenerationChanged
            };
            source::offer(
                source,
                &self.key,
                None,
                &[],
                &[],
                Some(reset),
                source::MagnitudeBatch::default(),
            );
        }
        Ok(())
    }

    fn is_unrelated_count_epoch_refusal(
        &self,
        delivery: &Delivery,
        error: &SeedLinkIngressError,
    ) -> bool {
        // The worker's cursor skips normalization failures. The connector's
        // durable transport order also detects a sequence reused after one.
        let on_current_transport = delivery.connection == self.selected
            && delivery.generation == self.observed_generation
            && self.generation.load(Ordering::Acquire) == delivery.generation
            && matches!(
                delivery.transport_sequence,
                SequenceDisposition::First { .. } | SequenceDisposition::Contiguous { .. }
            );
        on_current_transport
            && self.standby.is_none()
            && self.grant_handoff.is_none()
            && matches!(
                error,
                SeedLinkIngressError::Normalization(NormalizationError::MissingEpoch {
                    canonical_source,
                    ..
                }) if self.vertical_counts.as_ref().is_some_and(|lane| lane.source != canonical_source)
            )
    }

    fn withhold_stale_delivery(&mut self, delivery: &Delivery, stage: &str) {
        self.counters.stale_generation_withheld += 1;
        self.journal.emit(json!({"record_type":"station_delivery_withheld","network":self.key.network(),
            "station":self.key.station(),"connection":delivery.connection,"capture":delivery.receipt,
            "reason":"stale_generation","stage":stage,"offered_generation":delivery.generation,
            "current_generation":self.generation.load(Ordering::Acquire),"offered_standby_generation":delivery.standby_generation}));
    }

    fn deliver(&mut self, delivery: Delivery) -> Result<()> {
        self.counters.deliveries_dequeued += 1;
        self.reset_if_needed()?;
        self.expire_grant_handoff(false)?;
        if delivery.generation != self.fenced_generation() {
            self.withhold_stale_delivery(&delivery, "before_verification");
            return Ok(());
        }
        if let Some(standby) = &mut self.standby
            && let Some(offered) = delivery.standby_generation
        {
            let current = standby.route.state()?.standby_generation;
            if offered != current {
                self.withhold_stale_delivery(&delivery, "before_standby_verification");
                return Ok(());
            }
            if current != standby.observed_generation {
                standby
                    .proof
                    .clear_loss(&self.runtime, &delivery.connection);
                standby.observed_generation = current;
            }
        }
        let started = self.clock.now()?;
        let queue_age = started
            .monotonic
            .nanos()
            .checked_sub(delivery.enqueued_at.monotonic.nanos())
            .context("regional queue clock regression")?;
        self.counters.maximum_queue_residence_nanos =
            self.counters.maximum_queue_residence_nanos.max(queue_age);
        self.activity.enter(StationStage::VerifyingCapture);
        let ingress = self
            .ingress
            .get_mut(&delivery.connection)
            .context("regional ingress disappeared")?;
        let verified = verify_manifest_file(
            delivery.capture_storage.as_ref(),
            &delivery.receipt.manifest_file,
        )
        .inspect_err(|_| {
            self.authority
                .fail("regional durable capture verification failed");
        })?;
        ensure!(
            verified.receipt() == &delivery.receipt,
            "regional durable receipt differs from the captured input"
        );
        let receipt_to_processing = started
            .monotonic
            .nanos()
            .checked_sub(verified.record().metadata().arrival_monotonic().nanos())
            .context("regional receipt clock regression")?;
        self.counters
            .observe_verified_dispatch(receipt_to_processing, queue_age);
        self.counters.maximum_receipt_to_processing_nanos = self
            .counters
            .maximum_receipt_to_processing_nanos
            .max(receipt_to_processing);
        let snapshots: Vec<_> = self.metadata.iter().collect();
        self.activity.enter(StationStage::Normalizing);
        let admission = match ingress.connection.admit_verified(&verified, &snapshots) {
            Ok(admission) => admission,
            Err(error) => {
                self.counters.refused_normalizations += 1;
                self.journal.emit(json!({"record_type":"normalization_refused", "connection":delivery.connection, "network":self.key.network(), "station":self.key.station(), "capture":delivery.receipt, "reason":error.to_string()}));
                if self.is_unrelated_count_epoch_refusal(&delivery, &error) {
                    // This cut is ordered by the station worker. Keep later
                    // queued packets on their original transport generation.
                    self.reset_station(delivery.generation, true)?;
                    return self.reset_if_needed();
                }
                if let Some(standby) = &self.standby {
                    standby.route.break_continuity(
                        &self.selected,
                        &delivery.connection,
                        false,
                        &self.generation,
                    )?;
                } else if delivery.connection == self.selected {
                    self.generation.fetch_add(1, Ordering::AcqRel);
                }
                if delivery.connection == self.selected {
                    self.reset_if_needed()?;
                }
                return Ok(());
            }
        };
        ensure!(
            admission.station == self.key,
            "regional physical station dispatch mismatch"
        );
        if matches!(
            admission.sequence,
            SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }
        ) {
            self.journal.emit(json!({"record_type":"station_delivery_withheld","network":self.key.network(),
                "station":self.key.station(),"connection":delivery.connection,"capture":delivery.receipt,
                "reason":"transport_overlap","sequence":admission.sequence}));
            return Ok(());
        }
        self.admit_grant_delivery(grant_handoff::PreparedDelivery {
            delivery,
            record: Arc::new(admission.record),
            sequence: admission.sequence,
            started,
            queue_age,
            receipt_to_processing,
        })
    }

    fn process_delivery(
        &mut self,
        prepared: grant_handoff::PreparedDelivery,
        held_for_handoff: bool,
    ) -> Result<()> {
        if self.authority.failure().is_some() {
            return Ok(());
        }
        let grant_handoff::PreparedDelivery {
            delivery,
            record,
            sequence,
            mut started,
            mut queue_age,
            mut receipt_to_processing,
        } = prepared;
        let generation = self.fenced_generation();
        if delivery.generation != generation
            || self.generation.load(Ordering::Acquire) != generation
        {
            self.withhold_stale_delivery(&delivery, "before_station_processing");
            return self.reset_if_needed();
        }
        let mut handoff_hold_nanos = None;
        if held_for_handoff {
            let ready = self.clock.now()?;
            let waited = ready
                .monotonic
                .nanos()
                .checked_sub(started.monotonic.nanos())
                .context("regional handoff clock regression")?;
            started = ready;
            queue_age = queue_age
                .checked_add(waited)
                .context("regional handoff queue age overflow")?;
            receipt_to_processing = receipt_to_processing
                .checked_add(waited)
                .context("regional handoff receipt age overflow")?;
            self.counters.maximum_queue_residence_nanos =
                self.counters.maximum_queue_residence_nanos.max(queue_age);
            self.counters.maximum_receipt_to_processing_nanos = self
                .counters
                .maximum_receipt_to_processing_nanos
                .max(receipt_to_processing);
            handoff_hold_nanos = Some(waited);
        }
        let normalization = record.summary();
        if let Some(standby) = &mut self.standby
            && delivery.connection == standby.route.connection
            && delivery.connection == self.selected
        {
            let state = standby.route.state()?;
            if delivery.generation != self.generation.load(Ordering::Acquire)
                || delivery.standby_generation != Some(state.standby_generation)
            {
                drop(state);
                self.withhold_stale_delivery(&delivery, "before_standby_renewal");
                return Ok(());
            }
            if standby.recovery_blocked {
                self.counters.withheld_redundant += 1;
                self.journal
                    .emit(json!({"record_type":"standby_input_withheld",
                    "network":self.key.network(),"station":self.key.station(),
                    "connection":delivery.connection,"capture":delivery.receipt,
                    "normalization":normalization,
                    "withheld":{"reason":"confirmed_standby_witnesses_incomplete"}}));
                return Ok(());
            }
            if let Some(proof) =
                standby
                    .proof
                    .observe_live_renewal(&self.key, &record, &normalization)
            {
                let renewed = proof["status"] == "renewed";
                if renewed {
                    standby.proved_generation = Some(standby::ProofGeneration {
                        station_generation: self.observed_generation,
                        transport_generation: state.standby_generation,
                    });
                }
                drop(state);
                self.counters.withheld_redundant += 1;
                let mut event = json!({"record_type":"standby_session_overlap",
                    "network":self.key.network(),"station":self.key.station(),
                    "connection":delivery.connection,"capture":delivery.receipt,
                    "normalization":normalization,"generation":self.observed_generation,
                    "proof":proof,"warning_capability":false});
                if renewed && let Some(snapshot) = self.checkpoint_snapshot() {
                    event["checkpoint_station"] = snapshot;
                }
                self.journal.emit(event);
                return Ok(());
            }
        }
        if let Some(standby) = &self.standby
            && let Some(reason) = standby.proof.withhold(
                &self.runtime,
                &self.key,
                &delivery.connection,
                &record,
                &normalization,
            )?
        {
            self.counters.withheld_redundant += 1;
            self.journal.emit(json!({"record_type":"standby_input_withheld",
                "connection":delivery.connection,"network":self.key.network(),"station":self.key.station(),
                "capture":delivery.receipt,"normalization":normalization,"withheld":reason}));
            return Ok(());
        }
        if delivery.connection == self.selected {
            for floor in &self.unknown_tail {
                let withheld = if self.standby.is_some() {
                    floor.withholds_across_routes(&record)?
                } else {
                    floor.withholds(&record)?
                };
                if withheld {
                    self.counters.unknown_tail_withheld += 1;
                    self.journal.emit(json!({"record_type":"unknown_tail_withheld","connection":delivery.connection,
                        "network":self.key.network(),"station":self.key.station(),"capture":delivery.receipt,
                        "unknown_tail":floor,"reason":"whole packet overlaps captured input with an unknown prior native outcome; no finalized progress inferred"}));
                    return Ok(());
                }
            }
        }
        self.activity.enter(StationStage::ProcessingInput);
        let mut closed_prefix = None;
        if delivery.connection == self.selected
            && self.generation.load(Ordering::Acquire) == generation
            && let Some(lane) = &mut self.vertical_counts
            && let Some(update) = lane.ingest(&record, self.clock.as_ref())
        {
            if self.generation.load(Ordering::Acquire) != generation {
                self.withhold_stale_delivery(&delivery, "after_vertical_count_processing");
                self.reset_if_needed()?;
                return Ok(());
            }
            if self.authority.failure().is_some() {
                return Ok(());
            }
            let admitted =
                self.journal
                    .try_emit(json!({"record_type":"qualified_vertical_count_update",
                "network":self.key.network(),"station":self.key.station(),
                "connection":self.selected,"generation":self.observed_generation,
                "capture_record_id":delivery.receipt.record_id,"canonical_source":lane.source,
                "update":update.journal,"warning_capability":false}));
            if !admitted || self.authority.failure().is_some() {
                return Ok(());
            }
            closed_prefix = update.closed_prefix;
            self.publish_count_window(update.window, generation);
        }
        if delivery.connection == self.selected
            && self.generation.load(Ordering::Acquire) == generation
            && let Some(lane) = &mut self.vertical_motion
        {
            let windows = lane.ingest(&record, self.clock.as_ref());
            if !self.emit_vertical_motion(&windows, generation, false)? {
                return Ok(());
            }
        }
        let update =
            self.runtime
                .ingest(&delivery.connection, record.clone(), self.clock.as_ref())?;
        if self.generation.load(Ordering::Acquire) != generation {
            self.withhold_stale_delivery(&delivery, "after_station_processing");
            self.reset_if_needed()?;
            return Ok(());
        }
        if self.authority.failure().is_some() {
            return Ok(());
        }
        if delivery.connection == self.selected && update.failure.is_some() {
            self.clear_grant_tails();
        }
        match update.disposition {
            RegionalDeliveryDisposition::Processed => self.counters.processed_records += 1,
            RegionalDeliveryDisposition::EquivalentRedundant => {
                self.counters.equivalent_redundant += 1
            }
            _ => self.counters.withheld_redundant += 1,
        }
        for (retirement, discarded) in &update.retired_groups {
            self.journal.emit(json!({"record_type":"metadata_group_retired","network":self.key.network(),"station":self.key.station(),"closed_progress":retirement,"pending_refinements_discarded":discarded}));
        }
        let mut event = json!({"record_type":"station_delivery", "connection":delivery.connection, "network":self.key.network(), "station":self.key.station(), "capture":delivery.receipt, "normalization":normalization, "generation":self.observed_generation, "processing_started_at":started, "queue_residence_nanos":queue_age, "receipt_to_processing_nanos":receipt_to_processing, "sequence":sequence, "disposition":update.disposition, "failure":update.failure, "products":update.products});
        if self.grant_handoff.is_some() {
            event["capture_grant_ordinal"] = json!(delivery.grant);
        }
        if let Some(waited) = handoff_hold_nanos {
            event["handoff_hold_nanos"] = json!(waited);
        }
        self.add_frame_observations(&mut event, &update.frame_observations)?;
        if let Some(reading) = update.assembly_started_at {
            event["assembly_started_at"] = json!(reading);
        }
        if self.working_retirement {
            event["input_observation"] = json!(update.input_observation);
        }
        let magnitude = self.stage_magnitude(&update, &mut event)?;
        if self.source_local_magnitude && self.generation.load(Ordering::Acquire) != generation {
            self.withhold_stale_delivery(&delivery, "before_magnitude_admission");
            self.reset_if_needed()?;
            return Ok(());
        }
        if let Some(snapshot) = self.checkpoint_snapshot() {
            event["checkpoint_station"] = snapshot;
        }
        if let Some(reason) = &update.motion_failure {
            self.reported_motion_failure = true;
            event["motion_failure"] = json!(reason);
        }
        if self.publish(event, &update.products)? {
            if delivery.connection == self.selected {
                self.publish_station_view(
                    update
                        .failure
                        .is_none()
                        .then(|| station_view::DeliveredRecord {
                            record: record.as_ref(),
                            closed_prefix,
                            generation: Arc::clone(&self.generation),
                            expected_generation: generation,
                        }),
                    &update.products,
                    update
                        .failure
                        .as_ref()
                        .map(|_| station_view::PROCESSING_FAILURE),
                    false,
                );
            }
            if self.working_retirement
                && let Some(input) = &update.input_observation
            {
                self.counters
                    .observe_assembly_disposition(&input.disposition);
            }
            if delivery.connection == self.selected
                && update.failure.is_none()
                && let Some(handoff) = &mut self.grant_handoff
            {
                handoff.observe(
                    &delivery,
                    &record,
                    update
                        .input_observation
                        .as_ref()
                        .map(|input| &input.disposition),
                );
            }
            if let Some(standby) = &mut self.standby
                && delivery.connection == standby.route.connection
                && delivery.standby_generation == Some(standby.route.state()?.standby_generation)
            {
                standby.proof.observe(
                    &self.runtime,
                    &self.key,
                    &delivery.connection,
                    &normalization,
                    update.disposition,
                );
            }
            self.offer_source(Some(record), &update, magnitude);
        }
        Ok(())
    }

    fn advance(&mut self, finish: bool) -> Result<()> {
        self.reset_if_needed()?;
        self.expire_grant_handoff(finish)?;
        if self.authority.failure().is_some() {
            return Ok(());
        }
        let generation = self.observed_generation;
        let fenced = self.fenced_generation();
        self.activity.enter(if finish {
            StationStage::Finishing
        } else {
            StationStage::Advancing
        });
        if let Some(lane) = &mut self.vertical_counts
            && let Some(update) = lane.advance(self.clock.as_ref(), finish)
        {
            if self.generation.load(Ordering::Acquire) != fenced {
                self.reset_if_needed()?;
                return Ok(());
            }
            if self.authority.failure().is_some() {
                return Ok(());
            }
            let admitted = self.journal.try_emit(
                json!({"record_type":"qualified_vertical_count_update",
                "network":self.key.network(),"station":self.key.station(),
                "connection":self.selected,"generation":generation,"finished":finish,
                "canonical_source":lane.source,"update":update.journal,"warning_capability":false}),
            );
            if !admitted || self.authority.failure().is_some() {
                return Ok(());
            }
            if !finish {
                self.publish_count_window(update.window, fenced);
            }
        }
        if let Some(lane) = &mut self.vertical_motion {
            let windows = lane.advance(self.clock.as_ref(), finish);
            if !self.emit_vertical_motion(&windows, fenced, finish)? {
                return Ok(());
            }
        }
        let updates = self.runtime.advance(self.clock.as_ref(), finish)?;
        if self.generation.load(Ordering::Acquire) != fenced {
            self.counters.stale_generation_withheld += 1;
            self.reset_if_needed()?;
            return Ok(());
        }
        let native_failure = self.grant_handoff.is_some()
            && updates.iter().any(|(_, update)| update.failure.is_some());
        if self.authority.failure().is_none() {
            for (_, update) in updates {
                for (retirement, discarded) in &update.retired_groups {
                    self.journal.emit(json!({"record_type":"metadata_group_retired","network":self.key.network(),"station":self.key.station(),"closed_progress":retirement,"pending_refinements_discarded":discarded}));
                }
                let mut magnitude_fields = Value::Null;
                let magnitude = self.stage_magnitude(&update, &mut magnitude_fields)?;
                if self.source_local_magnitude && self.generation.load(Ordering::Acquire) != fenced
                {
                    self.counters.stale_generation_withheld += 1;
                    self.reset_if_needed()?;
                    return Ok(());
                }
                let snapshot = self.checkpoint_snapshot();
                if finish
                    || !magnitude_fields.is_null()
                    || !update.products.is_empty()
                    || !update.frame_observations.is_empty()
                    || (!update.retired_groups.is_empty() && self.source.is_some())
                    || update.failure.is_some()
                    || (update.motion_failure.is_some() && !self.reported_motion_failure)
                    || snapshot.is_some()
                {
                    let mut event = json!({"record_type":if finish {"station_finished"} else {"station_advanced"}, "network":self.key.network(), "station":self.key.station(), "generation":generation, "failure":update.failure, "products":update.products});
                    if let Some(reading) = update.assembly_started_at {
                        event["assembly_started_at"] = json!(reading);
                    }
                    self.add_frame_observations(&mut event, &update.frame_observations)?;
                    if let Some(snapshot) = snapshot {
                        event["checkpoint_station"] = snapshot;
                    }
                    if let Some(reason) = &update.motion_failure {
                        self.reported_motion_failure = true;
                        event["motion_failure"] = json!(reason);
                    }
                    if let Value::Object(fields) = magnitude_fields {
                        event
                            .as_object_mut()
                            .context("station journal event is not an object")?
                            .extend(fields);
                    }
                    if self.publish(event, &update.products)? {
                        self.publish_station_view(
                            None,
                            &update.products,
                            update
                                .failure
                                .as_ref()
                                .map(|_| station_view::PROCESSING_FAILURE),
                            false,
                        );
                        self.offer_source(None, &update, magnitude);
                    }
                }
            }
        }
        if native_failure && self.authority.failure().is_none() {
            self.refuse_failed_native_handoff()?;
        }
        Ok(())
    }

    fn summary(&mut self) -> Value {
        self.counters.queue_drops = self.queue_drops.load(Ordering::Acquire);
        let mut summary = json!({"network":self.key.network(), "station":self.key.station(), "selected_connection":self.selected, "counters":self.counters, "runtime":self.runtime.summaries().pop()});
        if let Some(lane) = &self.vertical_motion {
            summary["vertical_motion"] = lane.summary();
        }
        if let Some(lane) = &self.vertical_counts {
            summary["qualified_vertical_counts"] = lane.summary();
        }
        if self.station_motion {
            summary["journal_admitted_motion_heads"] =
                json!(self.runtime.admitted_motion_heads(&self.key));
        }
        if self.checkpoint_progress.is_some() {
            summary["unknown_tail_admission"] = json!({"policy":"cold_confirmed_prefix_unknown_tail_withheld_v1","floors":self.unknown_tail,
                "withheld_records":self.counters.unknown_tail_withheld,"signal_history_restored":false,"old_monotonic_clock_restored":false});
            if let Some(standby) = &self.standby
                && let Some(proved_generation) = standby.proved_generation
                && let Some(channels) = standby.proof.checkpoint_pins(&self.runtime, &self.key)
            {
                summary["checkpoint_standby_selection"] = json!(standby::CheckpointSelection {
                    proved_generation,
                    channels,
                });
            }
            if self
                .standby
                .as_ref()
                .is_some_and(|standby| standby.recovery_blocked)
            {
                summary["standby_recovery"] = json!("confirmed_standby_witnesses_incomplete");
            }
        }
        summary
    }

    /// Journals new vertical-only windows, or a first lane failure, before the
    /// view shows them. Returns false when processing must stop for this call.
    fn emit_vertical_motion(
        &mut self,
        windows: &[eew_core::VerticalMotionWindow],
        generation: u64,
        finished: bool,
    ) -> Result<bool> {
        let Some(lane) = &mut self.vertical_motion else {
            return Ok(true);
        };
        let newly_failed = lane.take_new_failure();
        if windows.is_empty() && !newly_failed {
            return Ok(true);
        }
        if self.generation.load(Ordering::Acquire) != generation {
            self.reset_if_needed()?;
            return Ok(false);
        }
        if self.authority.failure().is_some() {
            return Ok(false);
        }
        let Some(lane) = &self.vertical_motion else {
            return Ok(true);
        };
        let admitted = self
            .journal
            .try_emit(json!({"record_type":"vertical_motion_update",
            "network":self.key.network(),"station":self.key.station(),
            "connection":self.selected,"generation":self.observed_generation,"finished":finished,
            "canonical_source":lane.source(),"component_basis":"vertical_only",
            "windows":vertical_motion::Lane::journal(windows)?,
            "failure":lane.summary()["failure"],"warning_capability":false}));
        if !admitted || self.authority.failure().is_some() {
            return Ok(false);
        }
        if let Some(view) = &self.view {
            view.vertical_motion(lane.snapshot()?);
        }
        Ok(true)
    }

    fn publish_count_window(&self, change: vertical_counts::WindowChange, generation: u64) {
        let Some(view) = &self.view else {
            return;
        };
        match change {
            vertical_counts::WindowChange::Unchanged => {}
            vertical_counts::WindowChange::Withheld => view.clear_count_window(),
            vertical_counts::WindowChange::Completed(window) => {
                view.count_window(*window, &self.generation, generation);
            }
        }
    }

    fn publish_station_view(
        &mut self,
        record: Option<station_view::DeliveredRecord<'_>>,
        products: &[ProductEnvelope],
        failure_category: Option<&'static str>,
        finished: bool,
    ) {
        if let Some(view) = &mut self.view
            && let Ok(observed) = self.clock.now()
        {
            view.station(
                record,
                products,
                self.runtime.processing_summary(&self.key),
                failure_category,
                finished,
                observed,
            );
        }
    }
}

enum StationWork {
    Delivery(Box<Delivery>),
    GrantHandoff(grant_handoff::Cut, oneshot::Sender<()>),
    Advance(bool),
}

enum StationMessage {
    Delivery(Box<Delivery>, OwnedSemaphorePermit),
    GrantDrained(oneshot::Sender<()>),
    GrantHandoff(grant_handoff::Cut, oneshot::Sender<()>),
}

async fn run_station(
    mut worker: StationWorker,
    mut receiver: mpsc::Receiver<StationMessage>,
    slots: Arc<Semaphore>,
    rolling_handover: bool,
    run_shutdown: watch::Receiver<bool>,
) -> Result<(
    Value,
    Option<station_view::Publisher>,
    Option<RegionalStationRuntime>,
)> {
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        worker.activity.enter(StationStage::WaitingForInput);
        let work = tokio::select! {
            delivery = receiver.recv() => match delivery {
                Some(StationMessage::Delivery(delivery, slot)) => {
                    drop(slot);
                    StationWork::Delivery(delivery)
                },
                Some(StationMessage::GrantHandoff(cut, ack)) => StationWork::GrantHandoff(cut, ack),
                Some(StationMessage::GrantDrained(ack)) => {
                    ack.send(()).unwrap_or(());
                    continue;
                }
                None => StationWork::Advance(true),
            },
            _ = tick.tick() => StationWork::Advance(false),
        };
        let finish = matches!(work, StationWork::Advance(true));
        worker.activity.enter(StationStage::WaitingForWorker);
        let permit = slots.clone().acquire_owned().await?;
        worker = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let outcome = if worker.authority.failure().is_some() {
                Ok(())
            } else {
                match work {
                    StationWork::Delivery(delivery) => worker.deliver(*delivery),
                    StationWork::GrantHandoff(cut, ack) => {
                        worker.begin_grant_handoff(cut).map(|()| {
                            ack.send(()).unwrap_or(());
                        })
                    }
                    StationWork::Advance(finish) => worker.advance(finish),
                }
            };
            if let Err(error) = outcome {
                worker
                    .authority
                    .fail(format!("regional station processing authority: {error}"));
            }
            worker
        })
        .await?;
        if finish {
            let clean_handover = rolling_handover
                && !*run_shutdown.borrow()
                && worker.authority.failure().is_none()
                && worker.authority.station_failure_category().is_none();
            if !clean_handover {
                worker.publish_station_view(
                    None,
                    &[],
                    worker.authority.station_failure_category(),
                    true,
                );
            }
            let summary = worker.summary();
            let runtime = clean_handover.then_some(worker.runtime);
            return Ok((summary, worker.view, runtime));
        }
    }
}

fn wire_station(key: &SeedLinkStationKey) -> String {
    format!("{}_{}", key.network(), key.station())
}

fn disrupts_continuity(event: &SeedLinkCaptureEvent) -> bool {
    matches!(
        event,
        SeedLinkCaptureEvent::TransportFailure { .. }
            | SeedLinkCaptureEvent::ExposureExcluded { .. }
            | SeedLinkCaptureEvent::StorageProbeFailure { .. }
    )
}

fn dispatch(
    id: &str,
    grant: Option<usize>,
    event: &SeedLinkCaptureEvent,
    capture_storage: &Arc<checkpoint::OwnedStorage>,
    routes: &BTreeMap<String, StationRoute>,
    clock: &AuthorityClock,
    journal: &Journal,
) {
    let transport_loss = matches!(event, SeedLinkCaptureEvent::TransportFailure { .. });
    let mut row = json!({"record_type":"capture_event", "connection":id, "capture_event":event});
    if transport_loss {
        row["loss_observed_at"] = json!(clock.now().ok());
        row["sample_loss"] = json!("unknown");
    }
    journal.emit(row);
    if disrupts_continuity(event) {
        for route in routes.values() {
            route
                .continuity
                .break_continuity(id, transport_loss, &journal.authority);
        }
    }
    if let SeedLinkCaptureEvent::Captured {
        capture,
        wire_station_id: Some(station),
        sequence,
        ..
    } = event
    {
        let Some(route) = routes.get(station) else {
            journal
                .authority
                .fail("captured subscription has no regional station owner");
            return;
        };
        let Ok(enqueued_at) = clock.now() else {
            return;
        };
        let (generation, standby_generation) = if let Some(standby) = &route.continuity.standby {
            match standby.stamp(id, &route.continuity.generation) {
                Ok(stamp) => stamp,
                Err(error) => {
                    journal.authority.fail(error.to_string());
                    return;
                }
            }
        } else {
            (route.continuity.generation.load(Ordering::Acquire), None)
        };
        let delivery = Delivery {
            connection: id.to_owned(),
            grant,
            receipt: capture.as_ref().clone(),
            capture_storage: capture_storage.clone(),
            enqueued_at,
            generation,
            standby_generation,
            transport_sequence: *sequence,
        };
        if let Err(error) = route.enqueue(delivery) {
            route.queue_drops.fetch_add(1, Ordering::AcqRel);
            route
                .continuity
                .break_continuity(id, false, &journal.authority);
            if let Some(view) = &route.continuity.view {
                view.withheld(id, enqueued_at);
            }
            let reason = match error {
                StationDispatchError::Full => "station_queue_full",
                StationDispatchError::Closed => {
                    journal.authority.fail("regional station owner unavailable");
                    "station_owner_unavailable"
                }
            };
            journal.emit(json!({"record_type":"station_dispatch_withheld", "connection":id, "wire_station":station, "capture":capture, "reason":reason}));
        }
    }
}

fn configure_grant_handoffs(
    config: &RegionalConfig,
    triplets: &BTreeMap<SeedLinkStationKey, StationTriplet>,
) -> Result<BTreeMap<SeedLinkStationKey, grant_handoff::StationHandoff>> {
    let mut stations = BTreeMap::new();
    let Some(wait) = config.verified_capture_handoff_wait_millis else {
        return Ok(stations);
    };
    ensure!(
        (1..=grant_handoff::MAX_WAIT_MILLIS).contains(&wait),
        "verified station handoff wait is outside its bound"
    );
    for station in &config.stations {
        let key = SeedLinkStationKey::new(&station.network, &station.station)?;
        let Some(triplet) = triplets.get(&key) else {
            continue;
        };
        let successors = config.connections.iter().any(|route| {
            route.id == station.selected_connection && !route.verified_capture_successors.is_empty()
        });
        let standby = config
            .verified_standbys
            .iter()
            .any(|route| route.network == station.network && route.station == station.station);
        if successors && !standby {
            stations.insert(
                key,
                grant_handoff::StationHandoff::new(triplet.sources().clone(), wait),
            );
        }
    }
    ensure!(
        !stations.is_empty(),
        "verified station handoffs require a declared physical triplet on a selected route with successors"
    );
    Ok(stations)
}

fn validate_shape(config: &RegionalConfig) -> Result<()> {
    ensure!(
        config.schema_version == DEVELOPMENT_REGIONAL_SCHEMA,
        "unsupported regional development schema"
    );
    ensure!(
        (1..=MAX_CONNECTIONS).contains(&config.connections.len()),
        "regional connection capacity"
    );
    ensure!(
        (1..=64).contains(&config.stations.len()),
        "regional physical station capacity"
    );
    ensure!(
        (1..=64).contains(&config.station_queue_capacity),
        "regional station queue capacity"
    );
    ensure!(
        (1..=64).contains(&config.metadata.len()),
        "regional metadata count"
    );
    ensure!(
        !config.metadata_rights_reference.trim().is_empty()
            && config.metadata_rights_reference.len() <= 4096,
        "regional metadata rights reference required"
    );
    ensure!(
        config.metadata.iter().all(|m| m.path.is_absolute()),
        "original metadata paths must be absolute"
    );
    ensure!(
        config.verified_standbys.len() <= config.stations.len(),
        "regional standby assignment capacity"
    );
    Ok(())
}

fn prepare(
    descriptor: &[u8],
    config: &RegionalConfig,
    context: &ConfigValidationContext,
    started_at: ClockReading,
    options: &RegionalRunOptions,
    predecessor: Option<&Value>,
    authority: &Arc<Authority>,
) -> Result<(Vec<PreparedConnection>, Option<Value>)> {
    let working_retirement = options.working_retirement;
    validate_shape(config)?;
    ensure!(
        !config.verified_buffered_capture || !options.shadow_dsp,
        "verified capture read-ahead excludes provisional regional DSP"
    );
    ensure!(
        config.verified_standbys.is_empty()
            || (working_retirement
                && !options.shadow_dsp
                && (options.checkpoint || options.predecessor.is_none())),
        "live standby handover requires verified working ingress and explicit checkpoint mode for predecessor recovery"
    );
    let mut ids = BTreeSet::new();
    let mut providers = BTreeSet::new();
    let mut endpoints = BTreeSet::new();
    let mut run_roots = BTreeSet::new();
    let mut groups = Vec::new();
    let mut total_profiles = 0;
    let loopback_plan = capture_grants::configured(&config.connections);
    let storage_selection = capture_grants::StorageSelection {
        buffered: config.verified_buffered_capture,
        raw_epochs: config.verified_raw_capture_epochs,
    };
    for connection in &config.connections {
        ensure!(
            !connection.id.is_empty()
                && connection.id.len() <= 64
                && connection
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
            "regional connection id"
        );
        ensure!(
            ids.insert(connection.id.clone()),
            "duplicate regional connection id"
        );
        let first = capture_grants::Validated::load(
            config.format,
            storage_selection,
            context,
            &connection.profiles,
            &mut run_roots,
            &mut total_profiles,
            loopback_plan,
        )?;
        ensure!(
            providers.insert(first.profile.provider_id().as_str().to_owned()),
            "this development consumer permits one pooled connection per provider"
        );
        ensure!(
            endpoints.insert(first.profile.endpoint_id().as_str().to_owned()),
            "duplicate regional endpoint"
        );
        let mut successors = Vec::new();
        for successor in &connection.verified_capture_successors {
            successors.push(capture_grants::SuccessorPlan::prepare(
                successor,
                &first,
                config.format,
                storage_selection,
                context,
                &mut run_roots,
                &mut total_profiles,
            )?);
        }
        // Initial profiles and planned storage are validated before any contact.
        groups.push((connection.id.clone(), first, successors));
    }
    let mut triplets = config.triplets()?;
    let mut vertical_sources = config.vertical_count_sources()?;
    let mut motion_sources = config.vertical_motion_sources()?;
    ensure!(
        motion_sources.keys().all(|key| !triplets.contains_key(key)),
        "a station is either a declared triplet or a declared vertical-only station"
    );
    let mut assignments = BTreeSet::new();
    for station in &config.stations {
        let key = SeedLinkStationKey::new(&station.network, &station.station)?;
        ensure!(
            assignments.insert(key.clone()),
            "duplicate physical regional station"
        );
        let subscription = groups
            .iter()
            .find(|(id, _, _)| id == &station.selected_connection)
            .and_then(|(_, first, _)| {
                first
                    .profile
                    .session()
                    .subscriptions()
                    .iter()
                    .find(|s| s.key() == &key)
            })
            .context("selected regional connection does not subscribe to the station")?;
        if let Some(triplet) = triplets.remove(&key) {
            triplet.check_subscription(&key, subscription.selectors(), config.format)?;
        }
        if let Some(selection) = vertical_sources.remove(&key) {
            vertical_counts::check_subscription(selection.source, subscription.selectors())?;
        }
        if let Some(selection) = motion_sources.remove(&key) {
            vertical_motion::check_subscription(&selection.source, subscription.selectors())?;
        }
    }
    ensure!(
        motion_sources.is_empty(),
        "declared vertical-only motion station is unassigned"
    );
    ensure!(
        triplets.is_empty(),
        "declared physical triplet station is unassigned"
    );
    ensure!(
        vertical_sources.is_empty(),
        "registered regional vertical count station is unassigned"
    );
    let mut used_standbys = BTreeSet::new();
    for standby in &config.verified_standbys {
        let key = SeedLinkStationKey::new(&standby.network, &standby.station)?;
        ensure!(
            used_standbys.insert(key.clone()),
            "duplicate regional standby station"
        );
        let station = config
            .stations
            .iter()
            .find(|station| station.network == key.network() && station.station == key.station())
            .context("regional standby station has no selected ingress")?;
        ensure!(
            station.selected_connection != standby.connection,
            "standby connection must differ from the selected connection"
        );
        let session = |id: &str| {
            groups
                .iter()
                .find(|(name, _, _)| name == id)
                .map(|(_, first, _)| first.profile.session())
        };
        failover::validate_replacement_subscriptions(
            &key,
            session(&station.selected_connection)
                .context("regional standby primary unavailable")?,
            session(&standby.connection).context("regional standby connection unavailable")?,
        )
        .map_err(anyhow::Error::msg)?;
    }
    for (_, first, _) in &groups {
        ensure!(
            first
                .profile
                .session()
                .subscriptions()
                .iter()
                .all(|s| assignments.contains(s.key())),
            "a subscribed station has no physical owner"
        );
    }
    let shadow_selection = options.shadow_dsp.then(|| {
        shadow::selection(
            options.journal_segment_bytes,
            groups
                .iter()
                .map(|(id, first, _)| (id.as_str(), first.configs[0].channel_capacity())),
        )
    });
    let mut prepared = Vec::new();
    let retained_descriptor: Arc<[u8]> = Arc::from(descriptor);
    for (id, first, successors) in groups {
        let profile = &first.profile;
        let mut start = json!({"schema_version":"eew.development-regional.start/1", "execution_mode":"development_regional_provider", "connection":id, "started_at":started_at, "descriptor_sha256":hash(descriptor), "provider_id":profile.provider_id(), "endpoint_id":profile.endpoint_id(), "subscriptions":profile.session().subscriptions().iter().map(|s|json!({"station":wire_station(s.key()),"selectors":s.selectors()})).collect::<Vec<_>>(), "capture_root_owner":"first original profile in this connection; other original run paths are not created", "receipt_clock_quality":"unqualified_host_utc", "raw_record_evidence_class":"component_only", "complete_exposure":false, "warning_capability":false, "restart_policy":"new run directories required; durable resume within this run only"});
        if working_retirement {
            start["schema_version"] = json!("eew.development-regional.start/2");
            start["working_state_policy"] = json!("retire_superseded_metadata_v1");
        }
        if let Some(predecessor) = predecessor {
            start["schema_version"] = json!("eew.development-regional.start/4");
            start["predecessor"] = predecessor.clone();
        }
        if options.checkpoint {
            start["schema_version"] = json!("eew.development-regional.start/5");
            start["checkpoint_policy"] = json!("cold_confirmed_prefix_unknown_tail_withheld_v1");
        }
        if config.verified_buffered_capture {
            start["verified_buffered_capture"] = json!(true);
        }
        if let Some(selection) = &config.verified_station_assembly {
            start["verified_station_assembly"] = json!(selection);
        }
        if config.verified_station_diagnostics {
            start["verified_station_diagnostics"] = json!(true);
        }
        if let Some(startup) = config.verified_station_displacement {
            start["verified_station_displacement"] = displacement_declaration(startup);
        }
        if options.station_motion {
            start["verified_station_motion"] = json!(true);
        }
        if let Some(selection) = &shadow_selection {
            start["shadow_dsp"] = selection.clone();
        }
        if let Some(segment_bytes) = options.journal_segment_bytes {
            start["segmented_journal"] = config
                .verified_journal_encoding
                .primary_selection(segment_bytes, config.verified_journal_maximum_epochs);
        }
        if let Some(layout) = config.verified_raw_capture_epochs {
            start["verified_raw_capture_epochs"] = serde_json::to_value(layout)?;
        }
        let ordinal = (!successors.is_empty()).then_some(0);
        let mut group = first.reserve(
            descriptor,
            storage_selection,
            authority,
            start.clone(),
            ordinal,
            options.checkpoint && prepared.is_empty(),
        )?;
        if !successors.is_empty() {
            group.continuation = Some(capture_grants::Continuation {
                successors,
                context: context.clone(),
                selection: storage_selection,
                descriptor: retained_descriptor.clone(),
                start,
            });
        }
        prepared.push(group);
    }
    Ok((prepared, shadow_selection))
}

fn station_ingress(
    group: &PreparedConnection,
    key: &SeedLinkStationKey,
) -> Result<Option<StationIngress>> {
    let session = group.profile.session();
    let Some(subscription) = session.subscriptions().iter().find(|s| s.key() == key) else {
        return Ok(None);
    };
    let session = SeedLinkSessionConfig::new(
        session.endpoint().clone(),
        session.protocol(),
        vec![subscription.clone()],
        session.user_agent().map(str::to_owned),
        session.connection_timeout(),
        session.negotiation_timeout(),
        session.frame_limits(),
    )?;
    Ok(Some(StationIngress {
        connection: SeedLinkIngressConnection::new(
            group.profile.provider_id().clone(),
            group.profile.endpoint_id().clone(),
            session,
        )?,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn run_connection(
    group: PreparedConnection,
    format: DevelopmentSeedLinkFormat,
    routes: BTreeMap<String, StationRoute>,
    clock: Arc<AuthorityClock>,
    journal: Journal,
    authority: Arc<Authority>,
    shadow: Option<Arc<shadow::Dispatch>>,
    rolling_carryover: RollingCarryover,
) -> Result<Value> {
    let first = &group.configs[0];
    let pipeline = GroundworkPipeline::start(
        group.storage.clone(),
        first.channel_capacity(),
        first.max_payload_bytes(),
    )?;
    let station_views: Vec<_> = routes
        .values()
        .filter_map(|route| route.continuity.view.as_ref())
        .collect();
    let mut observations = DevelopmentCaptureObservations::default();
    let observe = |event: &SeedLinkCaptureEvent| {
        observations.observe(event);
        // Mark the selected transport's loss before dispatch can wake a
        // station worker and prove a replacement route.
        for view in &station_views {
            view.transport(&group.id, event, clock.as_ref());
        }
        dispatch(
            &group.id,
            group.grant.as_ref().map(|grant| grant.ordinal),
            event,
            &group.storage,
            &routes,
            &clock,
            &journal,
        );
        if let Some(shadow) = &shadow {
            shadow.transport_event(&group.id, event);
        }
    };
    let mut carryover_slot = rolling_carryover
        .is_enabled()
        .then(|| rolling_carryover.take_session(&group.id));
    let acquisition = if let Some(shadow) = &shadow {
        run_development_regional_seedlink_capture_with_shadow(
            &group.configs,
            format,
            &pipeline.client(),
            clock.as_ref(),
            group.storage.clone(),
            authority.stop.subscribe(),
            observe,
            |station, sequence, input, persistence| {
                shadow.observe(&group.id, station, sequence, input, persistence);
            },
        )
        .await
    } else if group.verified_buffered_capture {
        run_development_regional_seedlink_capture_buffered_with_carryover(
            &group.configs,
            format,
            &pipeline.client(),
            clock.as_ref(),
            group.storage.clone(),
            authority.stop.subscribe(),
            carryover_slot.as_mut(),
            observe,
        )
        .await
    } else {
        run_development_regional_seedlink_capture(
            &group.configs,
            format,
            &pipeline.client(),
            clock.as_ref(),
            group.storage.clone(),
            authority.stop.subscribe(),
            observe,
        )
        .await
    };
    let carried_over = if acquisition.is_ok()
        && !*authority.stop.borrow()
        && authority.failure().is_none()
        && let Some(Some(saved)) = carryover_slot
    {
        rolling_carryover.keep_session(group.id.clone(), saved);
        true
    } else {
        false
    };
    if !carried_over
        && !station_views.is_empty()
        && let Ok(observed) = clock.now()
    {
        for view in station_views {
            view.disconnected(&group.id, observed);
        }
    }
    if matches!(&acquisition, Err(eew_core::AcquisitionError::Clock(_))) {
        authority.fail("regional acquisition authority clock failed");
    }
    // EOF/error in this connection invalidates only its selected stations.
    if acquisition.is_err() {
        if let Some(shadow) = &shadow {
            shadow.invalidate_connection(&group.id);
        }
        for route in routes.values() {
            route
                .continuity
                .break_continuity(&group.id, false, &authority);
        }
    }
    // No more receipts can enter these queues. Let stations with no remaining
    // subscribed connection drain and finalize while capture is reconciled.
    let continuity: Vec<_> = routes.into_values().map(|route| route.continuity).collect();
    let pipeline =
        tokio::time::timeout(DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, pipeline.shutdown()).await;
    let mut failure = acquisition.as_ref().err().map(ToString::to_string);
    let pipeline = match pipeline {
        Ok(Ok(health)) => Some(health),
        _ => {
            failure = Some("capture drain outcome unknown".to_owned());
            None
        }
    };
    let mut verified_count = None;
    let mut read_back_withheld = None;
    let mut read_back_clocks = None;
    if pipeline.is_some() {
        let limit = usize::try_from(
            first
                .capture_run_policy()
                .context("regional capture policy")?
                .max_records(),
        )?;
        let read_back_started_at = group.grant.as_ref().map(|_| clock.now()).transpose()?;
        let verified = reconcile_raw_capture(
            group.storage.clone(),
            limit,
            DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT,
        )
        .await;
        if let Some(started) = read_back_started_at {
            read_back_clocks = Some(json!({"started_at":started,"completed_at":clock.now()?}));
        }
        match verified {
            Ok(count) => {
                verified_count = Some(count);
                if observations.captured_frames != count as u64 {
                    authority.fail("regional capture read-back count differs");
                    failure = Some("capture reconciliation".to_owned());
                }
            }
            Err(error) => {
                if let Some(reason) = error.unconfirmed_reason() {
                    journal.emit(json!({
                        "record_type":"capture_read_back_unconfirmed",
                        "connection":group.id, "capture_grant":group.grant,
                        "observed_at":clock.now().ok(), "reason":reason, "failure":error.to_string(),
                    }));
                    for station in &continuity {
                        station.break_continuity(&group.id, false, &authority);
                    }
                    read_back_withheld = Some(reason);
                } else {
                    authority.fail("regional immutable capture read-back failed");
                }
                failure = Some(error.to_string());
            }
        }
    }
    let unresolved = observations.received_frames.saturating_sub(
        observations.captured_frames + observations.excluded_frames + observations.skipped_overlaps,
    );
    if unresolved != 0 {
        failure = Some("unresolved complete frames".to_owned());
    }
    let mut summary = json!({"connection":group.id, "failure":failure, "original_profiles":group.original_profiles, "observations":observations, "acquisition":acquisition.ok(), "pipeline":pipeline, "read_back_verified_records":verified_count, "unresolved_complete_frames":unresolved});
    if let Some(grant) = &group.grant {
        summary["capture_grant"] = json!(grant);
    }
    if let Some(readings) = read_back_clocks {
        summary["capture_read_back"] = readings;
    }
    if let Some(reason) = read_back_withheld {
        summary["read_back_unconfirmed_reason"] = json!(reason);
    }
    let diagnostics = group.diagnostics;
    let persisted = summary.clone();
    if let Err(error) = observe_owned_io(
        "regional capture result write",
        DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT,
        move || persist(diagnostics.as_ref(), "connection-result.json", &persisted),
    )
    .await
    {
        authority.fail(format!(
            "regional connection {} result write: {error}",
            group.id
        ));
        summary["connection_result_write_failure"] = json!(error.to_string());
        if summary["failure"].is_null() {
            summary["failure"] = summary["connection_result_write_failure"].clone();
        }
    }
    Ok(summary)
}

/// Inspect a finalized native checkpoint journal pinned by its result bytes.
/// Treat visited rows as verified after the full reader succeeds.
pub fn inspect_closed_checkpoint_journal(
    result_path: &Path,
    expected_result: eew_domain::ContentHash,
    mut observe: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let bytes = read_bounded(result_path, MAX_RESULT_BYTES)?;
    ensure!(
        hash(&bytes) == expected_result.to_hex(),
        "checkpoint result SHA-256 mismatch"
    );
    let result: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        result["schema_version"] == "eew.development-regional.result/5"
            && result["status"] == "stopped"
            && result["warning_capability"] == false
            && result.get("authority_failure") == Some(&Value::Null)
            && result["journal"].get("failure") == Some(&Value::Null),
        "checkpoint result lacks finalized regional authority"
    );
    let root = result_path
        .parent()
        .context("checkpoint result directory")?;
    let descriptor = read_bounded(&root.join("regional-config.json"), MAX_DESCRIPTOR_BYTES)?;
    ensure!(
        result["descriptor_sha256"] == hash(&descriptor),
        "checkpoint descriptor SHA-256 mismatch"
    );
    let config: RegionalConfig = serde_json::from_slice(&descriptor)?;
    let mut header = false;
    let mut finalized = false;
    checkpoint::read_closed_journal(root, &result, &config, |event| {
        ensure!(!finalized, "checkpoint journal continued past finalization");
        if !header {
            ensure!(
                event["record_type"] == "header"
                    && event["descriptor_sha256"] == result["descriptor_sha256"]
                    && event["started_at"] == result["started_at"],
                "checkpoint journal header differs from its pinned result"
            );
            header = true;
        } else if event["record_type"] == "finalization" {
            ensure!(
                event["completed_at"] == result["completed_at"]
                    && event["stations"] == result["stations"]
                    && event.get("authority_failure") == Some(&Value::Null)
                    && event["warning_capability"] == false,
                "checkpoint journal finalization differs from its pinned result"
            );
            finalized = true;
        }
        observe(event)
    })?;
    ensure!(finalized, "checkpoint journal has no finalization");
    Ok(())
}

/// Verify the original descriptor and visit the closed primary journal in event order.
/// Callers bind `result` to its pinned bytes and use rows only after success.
pub(crate) fn read_closed_primary_journal(
    root: &Path,
    result: &Value,
    observe: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let descriptor = read_bounded(&root.join("regional-config.json"), MAX_DESCRIPTOR_BYTES)?;
    ensure!(
        result["descriptor_sha256"] == hash(&descriptor),
        "closed regional journal descriptor SHA-256 mismatch"
    );
    let config: RegionalConfig = serde_json::from_slice(&descriptor)?;
    checkpoint::read_closed_journal(root, result, &config, observe)
}

/// Run only when explicitly requested. Parsing, pin checks and readiness precede
/// contact. The first connection's new run directory owns the regional journal
/// and result; every connection independently retains its original raw receipts.
pub async fn run(
    path: &Path,
    context: &ConfigValidationContext,
    producer: ProducerIdentity,
    clock: Arc<dyn Clock>,
    shutdown: watch::Receiver<bool>,
) -> Result<Value> {
    run_selected(path, context, producer, clock, shutdown, false).await
}

/// Explicit native retirement in a fresh finite run. Pinned cold initialization
/// is available separately through `run_with_predecessor`.
pub async fn run_selected(
    path: &Path,
    context: &ConfigValidationContext,
    producer: ProducerIdentity,
    clock: Arc<dyn Clock>,
    shutdown: watch::Receiver<bool>,
    working_retirement: bool,
) -> Result<Value> {
    run_with_predecessor(
        path,
        context,
        producer,
        clock,
        shutdown,
        working_retirement,
        None,
    )
    .await
}

/// Cold initialization from an explicitly pinned finalized native result.
/// Every new capture uses fresh real clocks; no interrupted tail is adopted.
pub async fn run_with_predecessor(
    path: &Path,
    context: &ConfigValidationContext,
    producer: ProducerIdentity,
    clock: Arc<dyn Clock>,
    shutdown: watch::Receiver<bool>,
    working_retirement: bool,
    predecessor: Option<PredecessorInput>,
) -> Result<Value> {
    run_with_options(
        path,
        context,
        producer,
        clock,
        shutdown,
        RegionalRunOptions {
            working_retirement,
            predecessor,
            checkpoint: false,
            shadow_dsp: false,
            station_motion: false,
            journal_segment_bytes: None,
            response_designs: ResponseDesigns::default(),
            rolling_carryover: RollingCarryover::default(),
        },
    )
    .await
}

#[derive(Default)]
pub struct RegionalRunOptions {
    pub working_retirement: bool,
    pub predecessor: Option<PredecessorInput>,
    pub checkpoint: bool,
    pub shadow_dsp: bool,
    pub station_motion: bool,
    pub journal_segment_bytes: Option<usize>,
    pub response_designs: ResponseDesigns,
    pub rolling_carryover: RollingCarryover,
}

/// Process-local rolling handover carryover shared across adjacent finite runs
/// of one rolling supervisor (ADR-0119).
///
/// Carries persistent SeedLink transport sessions, warmed station runtimes,
/// live display waveform/ratio handles, and predecessor view senders across
/// clean rolling run boundaries while preserving every run's separate capture
/// directory, disk pins, and cold restart fallback on failure or restart.
#[derive(Clone, Default)]
pub struct RollingCarryover(Arc<Mutex<RollingCarryoverState>>);

#[derive(Default)]
struct RollingCarryoverState {
    enabled: bool,
    sessions: BTreeMap<String, SeedLinkCarryover>,
    stations: BTreeMap<SeedLinkStationKey, WarmStationCarryover>,
    display: BTreeMap<SeedLinkStationKey, station_view::StationDisplayCarryover>,
    retained_views: Vec<station_view::Publisher>,
}

#[derive(Clone, Eq, PartialEq)]
struct StationWarmFingerprint {
    selected_connection: String,
    triplet_sources: Option<[String; 3]>,
    metadata_sha256s: Vec<String>,
    working_retirement: bool,
    station_motion: bool,
    source_local_magnitude: bool,
    diagnostics: bool,
    displacement: Option<eew_core::DisplacementStartup>,
}

struct WarmStationCarryover {
    fingerprint: StationWarmFingerprint,
    runtime: RegionalStationRuntime,
}

impl RollingCarryover {
    /// Creates an enabled carryover container for a rolling supervisor.
    #[must_use]
    pub fn enabled() -> Self {
        Self(Arc::new(Mutex::new(RollingCarryoverState {
            enabled: true,
            ..Default::default()
        })))
    }

    #[must_use]
    pub(crate) fn is_enabled(&self) -> bool {
        self.0.lock().is_ok_and(|state| state.enabled)
    }

    /// Drops all carried sessions, runtimes, display state, and retained views.
    pub fn clear(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.sessions.clear();
            state.stations.clear();
            state.display.clear();
            state.retained_views.clear();
        }
    }

    fn take_session(&self, connection_id: &str) -> Option<SeedLinkCarryover> {
        self.0
            .lock()
            .ok()
            .and_then(|mut state| state.sessions.remove(connection_id))
    }

    fn keep_session(&self, connection_id: String, session: SeedLinkCarryover) {
        if let Ok(mut state) = self.0.lock()
            && state.enabled
        {
            state.sessions.insert(connection_id, session);
        }
    }

    fn session_id_for(&self, connection_id: &str) -> Option<String> {
        self.0.lock().ok().and_then(|state| {
            state
                .sessions
                .get(connection_id)
                .map(|saved| saved.session_id().to_owned())
        })
    }

    fn take_warm_runtime(
        &self,
        key: &SeedLinkStationKey,
        fingerprint: &StationWarmFingerprint,
    ) -> Option<RegionalStationRuntime> {
        let mut state = self.0.lock().ok()?;
        let entry = state.stations.remove(key)?;
        (entry.fingerprint == *fingerprint).then_some(entry.runtime)
    }

    fn keep_warm_runtimes(&self, entries: BTreeMap<SeedLinkStationKey, WarmStationCarryover>) {
        if let Ok(mut state) = self.0.lock()
            && state.enabled
        {
            state.stations = entries;
        }
    }

    fn take_display(
        &self,
        key: &SeedLinkStationKey,
        expected_session_id: Option<&str>,
    ) -> Option<station_view::StationDisplayCarryover> {
        let mut state = self.0.lock().ok()?;
        let mut carried = state.display.remove(key)?;
        // Only seed active connected channels when the exact persistent
        // SeedLink session is also being carried into this successor run.
        if expected_session_id.is_none() || carried.session_id.as_deref() != expected_session_id {
            carried.session_id = None;
            carried.channels.clear();
        }
        Some(carried)
    }

    fn keep_displays(
        &self,
        entries: BTreeMap<SeedLinkStationKey, station_view::StationDisplayCarryover>,
    ) {
        if let Ok(mut state) = self.0.lock()
            && state.enabled
        {
            state.display = entries;
        }
    }

    fn replace_retained_views(&self, views: Vec<station_view::Publisher>) {
        if let Ok(mut state) = self.0.lock()
            && state.enabled
        {
            state.retained_views = views;
        }
    }
}

/// Instrument-response designs kept between successive runs of one supervisor.
/// A design is deterministic and keyed by the decoded response content and the
/// complete filter configuration, so a successor reuses only identical work.
/// The designs are kept for one declared station set and dropped when it changes.
#[derive(Clone, Default)]
pub struct ResponseDesigns(Arc<Mutex<Option<KeptDesigns>>>);

type KeptDesigns = (Vec<SeedLinkStationKey>, ResponsePreparationCache);

impl ResponseDesigns {
    fn take(&self, stations: &[SeedLinkStationKey]) -> ResponsePreparationCache {
        self.0
            .lock()
            .ok()
            .and_then(|mut kept| kept.take())
            .filter(|(kept, _)| kept == stations)
            // Each declared triplet needs up to three designs per family.
            .map_or_else(
                || ResponsePreparationCache::new(6 * stations.len()),
                |(_, cache)| cache,
            )
    }

    fn keep(&self, stations: Vec<SeedLinkStationKey>, cache: ResponsePreparationCache) {
        if let Ok(mut kept) = self.0.lock() {
            *kept = Some((stations, cache));
        }
    }
}

pub async fn run_with_options(
    path: &Path,
    context: &ConfigValidationContext,
    producer: ProducerIdentity,
    clock: Arc<dyn Clock>,
    shutdown: watch::Receiver<bool>,
    options: RegionalRunOptions,
) -> Result<Value> {
    run_with_policy_predecessor(path, context, producer, clock, shutdown, options, None).await
}

pub async fn run_with_policy_predecessor(
    path: &Path,
    context: &ConfigValidationContext,
    producer: ProducerIdentity,
    clock: Arc<dyn Clock>,
    shutdown: watch::Receiver<bool>,
    options: RegionalRunOptions,
    observed_policy_predecessor: Option<crate::regional_policy_publication::recovery::Predecessor>,
) -> Result<Value> {
    run_with_admission(
        path,
        context,
        producer,
        clock,
        shutdown,
        options,
        RegionalRunAdmission {
            observed_policy_predecessor,
            ..RegionalRunAdmission::default()
        },
    )
    .await
}

/// Independent inputs supplied by the caller of a finite regional run.
#[derive(Default)]
pub struct RegionalRunAdmission {
    pub observed_policy_predecessor:
        Option<crate::regional_policy_publication::recovery::Predecessor>,
    pub source_signature: Option<SourceSignature>,
    pub station_view: Option<StationViewRequest>,
    /// The served station monitor admits only finalized recovery results.
    pub finalized_predecessor_only: bool,
}

async fn finish_regional_startup(
    station_view: Option<StationViewRequest>,
    checkpoint: Option<(&Journal, Duration)>,
) -> Result<()> {
    if let Some((journal, deadline)) = checkpoint {
        journal.confirm_checkpoint(deadline).await?;
    }
    if let Some(request) = station_view {
        request.finish()?;
    }
    Ok(())
}

pub async fn run_with_admission(
    path: &Path,
    context: &ConfigValidationContext,
    producer: ProducerIdentity,
    clock: Arc<dyn Clock>,
    mut shutdown: watch::Receiver<bool>,
    options: RegionalRunOptions,
    admission: RegionalRunAdmission,
) -> Result<Value> {
    let RegionalRunAdmission {
        observed_policy_predecessor,
        source_signature,
        mut station_view,
        finalized_predecessor_only,
    } = admission;
    let working_retirement = options.working_retirement;
    let predecessor = &options.predecessor;
    let descriptor = read_bounded(path, MAX_DESCRIPTOR_BYTES)?;
    let config = Arc::new(serde_json::from_slice::<RegionalConfig>(&descriptor)?);
    validate_shape(&config)?;
    if let Some(fixed) = station_view
        .as_ref()
        .and_then(station_view::StationViewRequest::fixed)
    {
        let matches =
            |network: &str, station: &str| fixed.network() == network && fixed.station() == station;
        ensure!(
            config
                .stations
                .iter()
                .any(|station| matches(&station.network, &station.station)),
            "regional station view requires an assigned station"
        );
        ensure!(
            !config
                .verified_standbys
                .iter()
                .any(|station| matches(&station.network, &station.station)),
            "regional station view requires a fixed selected connection"
        );
    }
    let capture_successors = capture_grants::configured(&config.connections);
    ensure!(
        !capture_successors || (working_retirement && !options.shadow_dsp),
        "regional capture successors require working-state verified capture without shadow DSP"
    );
    ensure!(
        !options.station_motion || working_retirement,
        "verified regional station motion requires native working-state mode"
    );
    ensure!(
        config.verified_direct_motion.is_none() || options.station_motion,
        "verified regional direct motion requires selected verified station motion"
    );
    ensure!(
        config.verified_station_assembly.is_none() || working_retirement,
        "verified physical triplets require native working-state mode"
    );
    ensure!(
        config.verified_vertical_counts.is_none() || working_retirement,
        "verified regional vertical counts require native working-state mode"
    );
    let vertical_sources = config.vertical_count_sources()?;
    let motion_sources = config.vertical_motion_sources()?;
    let triplets = config.triplets()?;
    let has_verified_triplets = !triplets.is_empty();
    let mut handoff_channels = configure_grant_handoffs(&config, &triplets)?;
    ensure!(
        config
            .verified_station_response_preparation_utc_nanos
            .is_none()
            || has_verified_triplets,
        "regional response preparation requires declared physical triplets"
    );
    ensure!(
        config.verified_station_displacement.is_none()
            || (has_verified_triplets
                && config
                    .verified_station_response_preparation_utc_nanos
                    .is_some()),
        "verified displacement requires declared triplets and pinned response preparation"
    );
    ensure!(
        observed_policy_predecessor.is_none()
            || (working_retirement
                && config.verified_observed_policy.is_some()
                && config.verified_observed_policy_publication_epochs.is_some()),
        "regional policy recovery requires a new scoped working-state observed-policy run"
    );
    let projection_interval = config.verified_direct_motion_interval_millis;
    let direct_journal_epochs = config.verified_direct_motion_journal_maximum_epochs;
    if let Some(maximum) = direct_journal_epochs {
        ensure!(
            config.verified_direct_motion.is_some(),
            "direct-motion journal epochs require verified direct motion"
        );
        journal_segments::validate_epochs(maximum)?;
    }
    ensure!(
        projection_interval.is_none_or(|millis| {
            config.verified_direct_motion.is_some() && (1..=500).contains(&millis)
        }),
        "regional projection interval requires verified direct motion and 1 through 500 milliseconds"
    );
    let direct_config = config
        .verified_direct_motion
        .as_ref()
        .map(|selection| selection.read().map(|bytes| (selection, bytes)))
        .transpose()?;
    ensure!(
        config.verified_source.is_none() || working_retirement,
        "verified regional source requires native working-state mode"
    );
    let source_config = source::admit(config.verified_source.as_ref(), source_signature.as_ref())?;
    ensure!(
        config.verified_source_sites.is_none() || source_config.is_some(),
        "verified source sites require a verified regional source"
    );
    let source_local_magnitude = config
        .verified_source
        .as_ref()
        .is_some_and(|source| source.local_magnitude);
    ensure!(
        !source_local_magnitude
            || (options.station_motion && has_verified_triplets && !options.shadow_dsp),
        "verified local magnitude requires declared physical triplets and verified station motion"
    );
    let source_sites = config
        .verified_source_sites
        .as_ref()
        .map(site_arrivals::Selection::read)
        .transpose()?;
    ensure!(
        config.verified_source_prediction.is_none() || source_config.is_some(),
        "verified source prediction requires a verified regional source"
    );
    let source_prediction = config
        .verified_source_prediction
        .as_ref()
        .map(source_prediction::Selection::read)
        .transpose()?;
    ensure!(
        predecessor.is_none() || working_retirement,
        "regional predecessor requires native working-state mode"
    );
    ensure!(
        !options.checkpoint || working_retirement,
        "regional checkpoint requires native working-state mode"
    );
    ensure!(
        !options.shadow_dsp || (!options.checkpoint && predecessor.is_none()),
        "regional shadow DSP requires a fresh run without checkpoint or predecessor"
    );
    ensure!(
        config.verified_journal_encoding == journal_segments::Encoding::Jsonl
            || options.journal_segment_bytes.is_some(),
        "gzip verified journals require regional journal segmentation"
    );
    if let Some(maximum) = config.verified_journal_maximum_epochs {
        journal_segments::validate_epochs(maximum)?;
        ensure!(
            options.journal_segment_bytes.is_some()
                && options.checkpoint
                && config.verified_journal_encoding.is_gzip(),
            "verified journal epochs require gzip segments and a confirmed checkpoint"
        );
    }
    ensure!(
        !config.verified_journal_encoding.is_compact()
            || config.verified_journal_maximum_epochs.is_some(),
        "compact gzip verified journals require explicit journal epochs"
    );
    if let Some(segment_bytes) = options.journal_segment_bytes {
        ensure!(
            options.checkpoint || predecessor.is_none(),
            "regional journal segmentation with a predecessor requires explicit checkpoint mode"
        );
        journal_segments::validate(segment_bytes)?;
    }
    let restored = if let Some(input) = predecessor.as_ref().cloned() {
        let current = config.clone();
        let context = context.clone();
        let producer = producer.clone();
        let allow_checkpoint = options.checkpoint;
        Some(
            observe_predecessor(DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, move |verified| {
                predecessor::load(
                    &input,
                    &current,
                    &context,
                    &producer,
                    allow_checkpoint,
                    finalized_predecessor_only,
                    verified,
                )
            })
            .await?,
        )
    } else {
        None
    };
    let predecessor_provenance = restored.as_ref().map(|restored| &restored.provenance);
    let snapshots: Arc<[AdmittedStationXmlSnapshot]> = load_snapshots(&config.metadata)?.into();
    let (stop, _) = watch::channel(false);
    let authority = Arc::new(Authority {
        failure: Mutex::new(None),
        stop,
        leases: Mutex::new(
            restored
                .as_ref()
                .and_then(|restored| restored.owner.clone())
                .into_iter()
                .collect(),
        ),
    });
    let clock = Arc::new(AuthorityClock {
        inner: clock,
        last: Mutex::new(None),
        authority: authority.clone(),
    });
    let started_at = clock.now()?;
    if let Some(sites) = &source_sites {
        sites.validate_time(started_at)?;
    }
    let conditional_source_policy = config
        .verified_conditional_source_policy
        .as_ref()
        .map(|selection| -> Result<_> {
            let sites = source_sites.as_ref().context("conditional source policy requires verified source sites")?;
            ensure!(source_prediction.is_some(), "conditional source policy requires verified source prediction");
            ensure!(!selection.authority.trim().is_empty() && selection.authority.len() <= 256,
                "invalid regional conditional source policy authority");
            let original = selection.read()?;
            let policy = eew_backend::site::policy::HostSourcePolicy::new(&original, started_at)?;
            ensure!(sites.contains(policy.site()), "conditional source policy requires the same private site snapshot as the arrival worker");
            Ok(conditional_policy::Configuration { original, policy, authority: selection.authority.clone() })
        })
        .transpose()?;
    let policy_epochs = config.verified_observed_policy_publication_epochs;
    if let Some(layout) = policy_epochs {
        ensure!(
            config.verified_observed_policy.is_some(),
            "publication epochs require verified observed policy"
        );
        layout.validate()?;
    }
    let observed_config = config
        .verified_observed_policy
        .as_ref()
        .map(|selection| -> Result<_> {
            ensure!(
                direct_config.is_some(),
                "verified regional observed policy requires verified direct motion"
            );
            ensure!(
                !selection.authority.trim().is_empty() && selection.authority.len() <= 256,
                "invalid regional policy authority"
            );
            let bytes = selection.read()?;
            let policy = eew_backend::site::policy::HostObservedPolicy::new(&bytes, started_at)?;
            Ok(observed_policy::Configuration {
                authority: selection.authority.clone(),
                original: bytes,
                policy,
                epochs: policy_epochs,
            })
        })
        .transpose()?;
    let motion_authority = options
        .station_motion
        .then(|| -> Result<String> {
            Ok(format!(
                "regional.motion.{}",
                hash(&serde_json::to_vec(&(
                    "verified-regional-station-motion/1",
                    hash(&descriptor),
                    started_at
                ))?)
            ))
        })
        .transpose()?;
    let metadata_sha256s: Vec<String> = config
        .metadata
        .iter()
        .map(|entry| entry.sha256.clone())
        .collect();
    let mut runtimes = BTreeMap::new();
    let mut station_fingerprints = BTreeMap::new();
    let mut warm_stations = std::collections::BTreeSet::new();
    for station in &config.stations {
        let key = SeedLinkStationKey::new(&station.network, &station.station)?;
        let recovery = restored
            .as_ref()
            .and_then(|restored| restored.standbys.get(&key));
        let selected = recovery.map_or_else(
            || station.selected_connection.clone(),
            |standby| standby.connection.clone(),
        );
        let displacement = config
            .verified_station_displacement
            .filter(|_| triplets.contains_key(&key));
        let fingerprint = StationWarmFingerprint {
            selected_connection: selected.clone(),
            triplet_sources: triplets.get(&key).map(|t| t.sources().clone()),
            metadata_sha256s: metadata_sha256s.clone(),
            working_retirement,
            station_motion: options.station_motion,
            source_local_magnitude: source_local_magnitude && triplets.contains_key(&key),
            diagnostics: config.verified_station_diagnostics || displacement.is_some(),
            displacement,
        };
        let warm_runtime = if options.rolling_carryover.is_enabled()
            && let Some(restored_progress) = &restored
            && let Some(progress) = restored_progress.stations.get(&key)
            && let Some(mut carried) = options
                .rolling_carryover
                .take_warm_runtime(&key, &fingerprint)
        {
            match carried.rebind_for_warm_successor(
                &key,
                &selected,
                motion_authority.as_deref(),
                started_at.utc.utc(),
                progress,
                options.checkpoint,
            ) {
                Ok(()) => {
                    warm_stations.insert(key.clone());
                    Some(carried)
                }
                Err(error) => {
                    tracing::debug!(
                        station = %wire_station(&key),
                        %error,
                        "warm station handover ineligible; falling back to cold start"
                    );
                    None
                }
            }
        } else {
            None
        };
        let runtime = if let Some(warm) = warm_runtime {
            warm
        } else {
            let assignments = vec![(key.clone(), selected)];
            let mut runtime = if working_retirement {
                RegionalStationRuntime::new_with_working_retirement(assignments, producer.clone())?
            } else {
                RegionalStationRuntime::new(assignments, producer.clone())?
            };
            if let Some(selection) = triplets.get(&key) {
                runtime.configure_triplet(&key, producer.clone(), selection)?;
            }
            if let Some(restored) = &restored {
                let progress = restored
                    .stations
                    .get(&key)
                    .context("missing restored station")?;
                if options.checkpoint {
                    runtime.restore_checkpoint_progress(&key, progress)?;
                } else {
                    runtime.restore_closed_progress(&key, progress)?;
                }
            }
            if config.verified_station_diagnostics || displacement.is_some() {
                runtime.enable_frame_observations();
            }
            if let Some(startup) = displacement {
                runtime.enable_prepared_displacement_observations(startup)?;
            }
            if let Some(authority) = &motion_authority {
                runtime.enable_journal_motion(authority, started_at.utc.utc())?;
            }
            if source_local_magnitude && triplets.contains_key(&key) {
                runtime.enable_local_magnitude_waveforms()?;
            }
            runtime
        };
        station_fingerprints.insert(key.clone(), fingerprint);
        ensure!(
            runtimes.insert(key, runtime).is_none(),
            "duplicate physical regional station"
        );
    }
    let response_preparation =
        if let Some(sample_utc) = config.verified_station_response_preparation_utc_nanos {
            let pinned_snapshots = snapshots.clone();
            let designs = options.response_designs.clone();
            let preparation_started_at = clock.now()?;
            let (prepared, channels, reused_designs) = observe_owned_io(
                "regional station response preparation",
                RESPONSE_PREPARATION_TIMEOUT,
                move || {
                    let mut channels = Vec::new();
                    let stations = triplets.keys().cloned().collect::<Vec<_>>();
                    let mut cache = designs.take(&stations);
                    let earlier = cache.reused_designs();
                    for (key, selection) in &triplets {
                        channels.extend(
                            runtimes
                                .get_mut(key)
                                .context("declared physical triplet station is unassigned")?
                                .prepare_triplet_responses(
                                    key,
                                    selection,
                                    &pinned_snapshots,
                                    sample_utc,
                                    &mut cache,
                                )?,
                        );
                    }
                    let reused = cache.reused_designs() - earlier;
                    designs.keep(stations, cache);
                    Ok((runtimes, channels, reused))
                },
            )
            .await?;
            runtimes = prepared;
            Some(json!({
                "sample_utc_nanos": sample_utc,
                "started_at": preparation_started_at,
                "completed_at": clock.now()?,
                "reused_designs": reused_designs,
                "channels": channels,
            }))
        } else {
            None
        };
    let (groups, shadow_selection) = prepare(
        &descriptor,
        &config,
        context,
        started_at,
        &options,
        predecessor_provenance,
        &authority,
    )?;
    let registrations = groups
        .iter()
        .map(|group| {
            Ok((
                group.id.clone(),
                group.capture_registrations().collect::<Result<Vec<_>>>()?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let capture_roots = registrations
        .iter()
        .map(|(id, grants)| (id.clone(), grants[0].run_directory.clone()))
        .collect::<BTreeMap<_, _>>();
    let grant_roots = (options.checkpoint && capture_successors).then(|| {
        registrations
            .iter()
            .map(|(id, grants)| {
                let roots = grants
                    .iter()
                    .map(|grant| grant.run_directory.clone())
                    .collect::<Vec<_>>();
                (id.clone(), roots)
            })
            .collect::<BTreeMap<_, _>>()
    });
    let capture_sources = registrations
        .iter()
        .flat_map(|(id, grants)| {
            grants.iter().map(|grant| predecessor::CaptureSource {
                connection: id.clone(),
                raw_directory: grant.run_directory.join("raw"),
                maximum: grant.max_records,
            })
        })
        .collect::<Vec<_>>();
    let primary = groups[0].diagnostics.clone();
    if let Some((_, bytes)) = &direct_config {
        primary.write_immutable(nowcast::CONFIG_NAME, bytes)?;
    }
    if let Some((_, source)) = &source_config {
        source.retain(primary.as_ref())?;
    }
    // Retain original metadata bytes alongside their pinned descriptor provenance.
    for (index, metadata) in config.metadata.iter().enumerate() {
        let bytes = read_bounded(
            &metadata.path,
            eew_ingest::StationXmlLimits::default()
                .config()
                .max_document_bytes,
        )?;
        ensure!(
            hash(&bytes) == metadata.sha256,
            "metadata changed after admission"
        );
        primary.write_immutable(&format!("metadata-{index}.xml"), &bytes)?;
    }
    let minimum_free = registrations
        .iter()
        .flat_map(|(_, grants)| grants)
        .map(|grant| grant.stop_free_bytes)
        .max()
        .context("regional storage floor")?;
    let run_directory = groups[0].configs[0]
        .development_capture()
        .context("regional development root")?
        .run_directory();
    let journal_storage = JournalStoragePolicy {
        encoding: config.verified_journal_encoding,
        maximum_epochs: config.verified_journal_maximum_epochs,
        minimum_free_bytes: minimum_free,
        segment_bytes: options.journal_segment_bytes,
    };
    let shadow = shadow_selection
        .as_ref()
        .map(|selection| {
            shadow::Run::start(
                &config,
                &groups,
                JournalStoragePolicy {
                    encoding: journal_segments::Encoding::Jsonl,
                    maximum_epochs: None,
                    ..journal_storage
                },
                snapshots.clone(),
                clock.clone(),
                &descriptor,
                selection,
            )
        })
        .transpose()?;
    let standby_witnesses =
        (options.checkpoint && !config.verified_standbys.is_empty()).then(|| {
            json!(
                restored
                    .as_ref()
                    .map_or_else(Vec::new, predecessor::RestoredProgress::standby_witnesses)
            )
        });
    let checkpoint = options.checkpoint.then(|| {
        let mut template = json!({"descriptor_sha256":hash(&descriptor), "capture_roots":capture_roots,
            "authority_failure":null,
            "inherited_closed_progress_witnesses":restored.as_ref().map_or_else(Vec::new, |progress| progress.witnesses.clone()),
            "unknown_tail_witnesses":restored.as_ref().map_or_else(Vec::new, |progress| progress.unknown_tail.iter().map(|floor| floor.witness.clone()).collect()),
        });
        if let Some(witnesses) = &standby_witnesses {
            template["inherited_standby_witnesses"] = witnesses.clone();
        }
        if let Some(roots) = &grant_roots {
            template["capture_grant_roots"] = json!(roots);
        }
        checkpoint::Writer::new(run_directory.join("checkpoint.json"), template, config.stations.len())
    });
    let (journal, writer) = start_selected_journal(
        &run_directory.join("regional.jsonl"),
        journal_storage,
        authority.clone(),
        checkpoint,
    )?;
    let mut header = json!({"record_type":"header", "schema_version":DEVELOPMENT_REGIONAL_SCHEMA, "descriptor_sha256":hash(&descriptor), "started_at":started_at, "scientific_workers":SCIENTIFIC_WORKERS, "station_queue_capacity":config.station_queue_capacity, "clock_boundary":"real host receipt and processing monotonic boundaries; UTC unqualified", "evidence_class":"component_only", "continuous_runtime":false, "warning_capability":false});
    if let Some(preparation) = &response_preparation {
        header["station_response_preparation"] = preparation.clone();
    }
    if let Some(selection) = &config.verified_vertical_motion {
        header["verified_vertical_motion"] = json!(selection);
    }
    if let Some(selection) = &config.verified_vertical_counts {
        header["verified_vertical_counts"] = json!(selection);
    }
    if working_retirement {
        header["schema_version"] = json!("eew.development-regional/2");
        header["working_state_policy"] = json!("retire_superseded_metadata_v1");
    }
    if let Some(predecessor) = predecessor_provenance {
        header["schema_version"] = json!("eew.development-regional/4");
        header["predecessor"] = predecessor.clone();
    }
    if options.checkpoint {
        header["schema_version"] = json!("eew.development-regional/5");
        header["checkpoint_policy"] = json!("cold_confirmed_prefix_unknown_tail_withheld_v1");
        if let Some(witnesses) = &standby_witnesses {
            header["inherited_standby_witnesses"] = witnesses.clone();
        }
        if let Some(roots) = &grant_roots {
            header["schema_version"] = json!(checkpoint::GRANT_JOURNAL_SCHEMA);
            header["capture_grant_roots"] = json!(roots);
        }
    }
    if let Some(selection) = &shadow_selection {
        header["shadow_dsp"] = selection.clone();
    }
    if let Some(segment_bytes) = options.journal_segment_bytes {
        header["segmented_journal"] = config
            .verified_journal_encoding
            .primary_selection(segment_bytes, config.verified_journal_maximum_epochs);
    }
    if config.verified_buffered_capture {
        header["verified_buffered_capture"] = json!(true);
    }
    if let Some(selection) = &config.verified_station_assembly {
        header["verified_station_assembly"] = json!(selection);
    }
    if config.verified_station_diagnostics {
        header["verified_station_diagnostics"] = json!(true);
    }
    if let Some(startup) = config.verified_station_displacement {
        header["verified_station_displacement"] = displacement_declaration(startup);
    }
    if let Some(authority) = &motion_authority {
        header["verified_station_motion"] = json!({"authority":authority,"input":"verified original capture","publication":"station generation and ordered journal acceptance","clock":"finite host UTC and monotonic processing, source accuracy unknown"});
    }
    if let Some((selection, bytes)) = &direct_config {
        header["verified_direct_motion"] =
            nowcast::declaration(selection, bytes, projection_interval, direct_journal_epochs);
    }
    if let Some((selection, configuration)) = &source_config {
        header["verified_source"] = source::declaration(selection, configuration);
    }
    if !config.verified_standbys.is_empty() {
        header["verified_standbys"] = json!(config.verified_standbys);
        header["handover_policy"] = json!("verified_cold_standby_v2");
    }
    let decision_ready = station_view
        .as_mut()
        .and_then(station_view::StationViewRequest::take_decision_ready);
    let regional_policy = if let Some(configuration) = observed_config {
        let root = run_directory.to_owned();
        let policy_clock = clock.clone();
        Some(
            tokio::task::spawn_blocking(move || {
                observed_policy::Run::start(
                    &root,
                    minimum_free,
                    configuration,
                    started_at,
                    policy_clock,
                    observed_policy_predecessor,
                    decision_ready,
                )
            })
            .await??,
        )
    } else {
        if let Some(ready) = decision_ready {
            ready.send(None).unwrap_or(());
        }
        None
    };
    if let Some(wait) = config.verified_capture_handoff_wait_millis {
        header["verified_capture_handoff"] = json!({
            "wait_millis": wait,
            "held_packets_per_station": grant_handoff::MAX_HELD_PACKETS,
            "basis": "all_declared_triplet_channels",
            "stations": handoff_channels.keys().map(wire_station).collect::<Vec<_>>(),
        });
    }
    if let Some(run) = &regional_policy {
        header["verified_observed_policy"] = run.declaration.clone();
    }
    journal.emit(header);
    let slots = Arc::new(Semaphore::new(SCIENTIFIC_WORKERS));
    let mut routes_by_connection = BTreeMap::<String, BTreeMap<String, StationRoute>>::new();
    let mut workers = Vec::new();
    let nowcast_ready = station_view
        .as_mut()
        .and_then(station_view::StationViewRequest::take_nowcast_ready);
    let regional_direct = if let Some((selection, bytes)) = &direct_config {
        let summaries = runtimes
            .values()
            .flat_map(RegionalStationRuntime::summaries)
            .collect::<Vec<_>>();
        let configurations =
            crate::regional_station::motion_configurations(&summaries, has_verified_triplets)?;
        Some(nowcast::start(
            run_directory,
            derived::journal_storage(minimum_free, direct_journal_epochs),
            &producer,
            selection,
            bytes,
            started_at,
            configurations,
            clock.clone(),
            projection_interval,
            regional_policy.as_ref().map(|run| run.dispatch.clone()),
            nowcast_ready,
        )?)
    } else {
        if let Some(ready) = nowcast_ready {
            ready.send(None).unwrap_or(());
        }
        None
    };
    let source_ready = station_view
        .as_mut()
        .and_then(station_view::StationViewRequest::take_source_ready);
    let regional_source = if let Some((selection, configuration)) = &source_config {
        let bindings = crate::regional_station::station_detector_bindings(
            runtimes
                .values()
                .flat_map(RegionalStationRuntime::detector_configurations),
        )?;
        Some(source::start(
            run_directory,
            minimum_free,
            producer.clone(),
            selection,
            configuration,
            started_at,
            bindings,
            has_verified_triplets,
            clock.clone(),
            source_sites,
            source_prediction,
            conditional_source_policy,
            source_ready,
        )?)
    } else {
        if let Some(ready) = source_ready {
            ready.send(None).unwrap_or(());
        }
        None
    };
    for station in &config.stations {
        let key = SeedLinkStationKey::new(&station.network, &station.station)?;
        let generation = Arc::new(AtomicU64::new(0));
        let queue_drops = Arc::new(AtomicU64::new(0));
        let ingress = groups
            .iter()
            .filter_map(|group| match station_ingress(group, &key) {
                Ok(Some(ingress)) => Some(Ok((group.id.clone(), ingress))),
                Ok(None) => None,
                Err(error) => Some(Err(error)),
            })
            .collect::<Result<BTreeMap<_, _>>>()?;
        let recovery = restored
            .as_ref()
            .and_then(|restored| restored.standbys.get(&key));
        let mut runtime = runtimes
            .remove(&key)
            .context("missing configured station runtime")?;
        let selected = runtime
            .selected_connection(&key)
            .context("missing selected station connection")?
            .to_owned();
        let standby_route = config
            .verified_standbys
            .iter()
            .find(|standby| standby.network == key.network() && standby.station == key.station())
            .map(|standby| Arc::new(standby::Route::new(standby.connection.clone())));
        let view = if let Some(request) = &mut station_view
            && request.tracks(&key)
        {
            let observed = clock.now()?;
            let carried_session_id = options.rolling_carryover.session_id_for(&selected);
            let carried_display = options
                .rolling_carryover
                .take_display(&key, carried_session_id.as_deref());
            let view = request.attach(
                &key,
                ingress
                    .get(&selected)
                    .context("selected station ingress")?
                    .connection
                    .session(),
                (
                    &selected,
                    standby_route
                        .as_ref()
                        .map(|route| route.connection.as_str()),
                ),
                runtime
                    .processing_summary(&key)
                    .context("selected station processing")?
                    .clone(),
                observed,
                carried_display,
            )?;
            if request.fixed().is_none()
                && let Some(selection) = vertical_sources.get(&key)
            {
                view.enable_count_lane(selection.source, observed);
            }
            Some(view)
        } else {
            None
        };
        if standby_route.is_some() {
            runtime.enable_cold_failover();
        }
        let mut station_standby = standby_route.as_ref().map(|route| StationStandby {
            route: route.clone(),
            proof: ColdFailover::default(),
            observed_generation: 0,
            proved_generation: None,
            recovery_blocked: false,
        });
        if let Some(restored) = &restored {
            let progress = restored
                .stations
                .get(&key)
                .context("missing restored station")?;
            let warm = warm_stations.contains(&key);
            let mut row = json!({
                "record_type": "closed_progress_restored",
                "network": key.network(),
                "station": key.station(),
                "closed_progress": progress,
                "signal_history_restored": warm,
                "old_monotonic_clock_restored": false,
            });
            if warm {
                row["warm_handover_policy"] = json!("contiguous_in_process_v1");
            }
            journal.emit(row);
        }
        if let Some(recovery) = recovery {
            let standby = station_standby
                .as_mut()
                .context("missing restored standby route")?;
            standby.route.state()?.selected = true;
            if let Some(selection) = &recovery.selection {
                standby
                    .proof
                    .restore_live_renewal(&runtime, &key, recovery.originals.clone())?;
                standby.proved_generation = Some(selection.proved_generation);
            } else {
                standby.recovery_blocked = true;
            }
        }
        let initial_snapshot = options.checkpoint.then(|| {
            let mut snapshot = json!({"network":key.network(),"station":key.station(),
                "selected_connection":selected,"runtime":runtime.summaries().pop()});
            if let Some(runtime) = snapshot["runtime"].as_object_mut() {
                runtime.remove("motion");
            }
            if let Some(recovery) = recovery {
                if let Some(selection) = &recovery.selection {
                    snapshot["checkpoint_standby_selection"] = json!(selection);
                } else {
                    snapshot["standby_recovery"] = json!("confirmed_standby_witnesses_incomplete");
                }
            }
            snapshot
        });
        if let Some(snapshot) = &initial_snapshot {
            journal
                .emit(json!({"record_type":"station_initialized","checkpoint_station":snapshot}));
        }
        let wire = wire_station(&key);
        let grant_handoff = handoff_channels.remove(&key);
        let (routes, receiver) = StationRoute::for_station(
            ingress.keys(),
            StationContinuity {
                generation: generation.clone(),
                selected_connection: station.selected_connection.clone(),
                standby: standby_route,
                view: view.clone(),
            },
            queue_drops.clone(),
            config.station_queue_capacity,
            grant_handoff.is_some(),
        );
        for (connection, route) in routes {
            routes_by_connection
                .entry(connection)
                .or_default()
                .insert(wire.clone(), route);
        }
        let activity = Arc::new(StationActivity::new());
        let motion_lane = motion_sources
            .get(&key)
            .cloned()
            .map(vertical_motion::Lane::new)
            .transpose()?
            .map(Box::new);
        if let (Some(lane), Some(view)) = (&motion_lane, &view) {
            view.enable_vertical_motion(lane.snapshot()?);
        }
        let count_lane = vertical_sources
            .get(&key)
            .map(|&selection| {
                let closed = restored
                    .as_ref()
                    .and_then(|progress| progress.stations.get(&key))
                    .into_iter()
                    .flatten()
                    .map(|frontier| frontier.finalized_through_start_utc)
                    .max()
                    .map(|start| -> Result<_> {
                        Ok(UtcTimestamp::from_unix_nanos(
                            start
                                .unix_nanos()
                                .checked_add(1_000_000_000)
                                .context("regional count cold frontier exceeds UTC range")?,
                        )?)
                    })
                    .transpose()?;
                let verified_handoffs = grant_handoff
                    .as_ref()
                    .is_some_and(|handoff| handoff.selects(selection.source));
                vertical_counts::Lane::new(selection, producer.clone(), closed, verified_handoffs)
                    .map(Box::new)
            })
            .transpose()?;
        let worker = StationWorker {
            view,
            key: key.clone(),
            selected,
            runtime,
            ingress,
            metadata: snapshots.clone(),
            generation,
            observed_generation: 0,
            queue_drops,
            counters: StationCounters::default(),
            clock: clock.clone(),
            journal: journal.clone(),
            authority: authority.clone(),
            working_retirement,
            station_motion: options.station_motion,
            vertical_counts: count_lane,
            vertical_motion: motion_lane,
            direct_motion: regional_direct.as_ref().map(|run| run.dispatch.clone()),
            source: regional_source.as_ref().map(source::Run::dispatch),
            source_local_magnitude,
            full_frame_diagnostics: config.verified_station_diagnostics,
            offered_receiver_epochs: BTreeMap::new(),
            receiver_reoffer_cut: None,
            reported_motion_failure: false,
            checkpoint_progress: initial_snapshot
                .as_ref()
                .map(StationWorker::checkpoint_identity),
            unknown_tail: restored.as_ref().map_or_else(Vec::new, |progress| {
                progress
                    .unknown_tail
                    .iter()
                    .filter(|floor| {
                        floor.group.network() == key.network()
                            && floor.group.station() == key.station()
                    })
                    .cloned()
                    .collect()
            }),
            standby: station_standby,
            grant_handoff,
            activity: activity.clone(),
        };
        let rolling_handover = options.rolling_carryover.is_enabled();
        workers.push((
            key.clone(),
            wire,
            tokio::spawn(run_station(
                worker,
                receiver,
                slots.clone(),
                rolling_handover,
                shutdown.clone(),
            )),
            activity,
        ));
    }
    // The buffered monitor subscriptions and capture work must both wait
    // for the initial checkpoint to confirm the entire configured roster.
    finish_regional_startup(
        station_view,
        options
            .checkpoint
            .then_some((&journal, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT)),
    )
    .await?;
    let run_shutdown = shutdown.clone();
    let shutdown_authority = authority.clone();
    let external_stop = tokio::spawn(async move {
        loop {
            if *shutdown.borrow() || shutdown.changed().await.is_err() {
                shutdown_authority.stop.send_replace(true);
                break;
            }
        }
    });
    let mut connections = tokio::task::JoinSet::new();
    for group in groups {
        let routes = routes_by_connection
            .remove(&group.id)
            .context("prepared connection has no subscribed station routes")?;
        connections.spawn(capture_grants::run(
            group,
            config.format,
            routes,
            clock.clone(),
            journal.clone(),
            authority.clone(),
            shadow.as_ref().map(|shadow| shadow.dispatch.clone()),
            options.rolling_carryover.clone(),
        ));
    }
    let mut connection_results = Vec::new();
    let mut capture_successors_complete = true;
    while let Some(result) = connections.join_next().await {
        match result {
            Ok(Ok((results, complete))) => {
                connection_results.extend(results);
                capture_successors_complete &= complete;
            }
            Ok(Err(error)) => {
                authority.fail(format!("regional connection task: {error}"));
            }
            Err(_) => {
                authority.fail("regional connection task outcome unknown");
            }
        }
    }
    external_stop.abort();
    let shadow_finish = shadow.map(|shadow| tokio::spawn(shadow.finish()));
    let mut station_results = Vec::new();
    let mut finished_station_views = Vec::new();
    let mut carried_runtimes = BTreeMap::new();
    let mut carried_displays = BTreeMap::new();
    // Large multi-station rosters (e.g. 44 Southern California stations) need
    // additional drain headroom on Windows NTFS while small fixtures keep 5 s.
    let stage_drain = if config.stations.len() > 8 {
        Duration::from_secs(15)
    } else {
        DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT
    };
    let deadline = tokio::time::Instant::now() + stage_drain;
    for (station_key, wire, mut worker, activity) in workers {
        match tokio::time::timeout_at(deadline, &mut worker).await {
            Ok(Ok(Ok((summary, view, runtime)))) => {
                station_results.push(summary);
                if let Some(publisher) = view {
                    if let Some(display) = publisher.carryover_display() {
                        carried_displays.insert(station_key.clone(), display);
                    }
                    finished_station_views.push(publisher);
                }
                if let (Some(runtime), Some(fingerprint)) =
                    (runtime, station_fingerprints.remove(&station_key))
                {
                    carried_runtimes.insert(
                        station_key,
                        WarmStationCarryover {
                            fingerprint,
                            runtime,
                        },
                    );
                }
            }
            _ => {
                worker.abort();
                authority.fail("regional station drain outcome unknown");
                station_results.push(json!({"station":wire,
                    "outcome":"unknown; native completion withheld",
                    "last_observed_work":activity.snapshot()}));
            }
        }
    }
    let direct_finish = regional_direct.map(|run| tokio::spawn(run.finish()));
    let source_finish = regional_source.map(|run| tokio::spawn(run.finish()));
    let mut closed_progress_witnesses = Vec::new();
    let mut unknown_tail_witnesses = restored.as_ref().map_or_else(Vec::new, |progress| {
        progress
            .unknown_tail
            .iter()
            .map(|floor| floor.witness.clone())
            .collect()
    });
    if (restored.is_some() || options.checkpoint)
        && authority.failure().is_none()
        && capture_successors_complete
        && connection_results
            .iter()
            .all(|connection| connection["failure"].is_null())
    {
        let summaries = station_results.clone();
        let metadata = snapshots.clone();
        let inherited = restored
            .as_ref()
            .map_or_else(Vec::new, |restored| restored.witnesses.clone());
        let unknown_tail = restored
            .as_ref()
            .map_or_else(Vec::new, |restored| restored.unknown_tail.clone());
        if let Some((witnesses, unknown)) =
            observe_closed_progress_witnesses(&authority, stage_drain, move |verified| {
                let witnesses = predecessor::retain_witnesses(
                    &summaries,
                    &capture_sources,
                    &metadata,
                    &inherited,
                    verified,
                )?;
                let unknown = predecessor::retain_unknown_witnesses(
                    &unknown_tail,
                    &witnesses,
                    &metadata,
                    verified,
                )?;
                Ok((witnesses, unknown))
            })
            .await
        {
            closed_progress_witnesses = witnesses;
            unknown_tail_witnesses = unknown;
        }
    }
    let shadow_result = if let Some(finish) = shadow_finish {
        Some(finish.await.unwrap_or_else(|error| {
            shadow::failure_result(&error, options.journal_segment_bytes.is_some())
        }))
    } else {
        None
    };
    let completed_at = clock.now().ok();
    let terminal_admitted = journal.seal(json!({"record_type":"finalization", "completed_at":completed_at, "authority_failure":authority.failure(), "stations":station_results, "warning_capability":false}));
    drop(journal);
    let journal = finish_journal(writer, &authority, stage_drain).await;
    let status = if authority.failure().is_some()
        || connection_results.iter().any(|c| !c["failure"].is_null())
    {
        "failed"
    } else {
        "stopped"
    };
    let clean_rolling_handover = options.rolling_carryover.is_enabled()
        && status == "stopped"
        && !*run_shutdown.borrow()
        && terminal_admitted
        && journal.as_ref().is_some_and(|summary| {
            summary.failure.is_none()
                && summary
                    .segments
                    .as_ref()
                    .is_none_or(journal_segments::Summary::terminal_confirmed)
        });
    if clean_rolling_handover {
        options
            .rolling_carryover
            .keep_warm_runtimes(carried_runtimes);
        options.rolling_carryover.keep_displays(carried_displays);
        // Keep predecessor view senders open until the successor replaces them
        // so connected consoles see no transient "Stopped" flicker.
        options
            .rolling_carryover
            .replace_retained_views(finished_station_views);
    } else {
        options.rolling_carryover.clear();
        if let Ok(observed) = clock.now() {
            for view in &finished_station_views {
                view.mark_finished(authority.station_failure_category(), observed);
            }
        }
        // Stations can finish before the primary writer confirms its terminal record.
        publish_final_journal_failure(
            finished_station_views,
            terminal_admitted,
            journal.as_ref(),
            &authority,
            clock.as_ref(),
        );
    }
    let mut result = json!({"schema_version":"eew.development-regional.result/1", "status":status, "execution_mode":"development_regional_provider", "started_at":started_at, "completed_at":completed_at, "descriptor_sha256":hash(&descriptor), "authority_failure":authority.failure(), "connections":connection_results, "stations":station_results, "journal":journal, "receipt_clock_quality":"unqualified_host_utc", "data_age_qualified":false, "complete_exposure":false, "continuous_runtime":false, "warning_capability":false, "operationally_qualified":false, "qualification":"finite development transport and unselected native station processing; capture-first persistence; unknown loss at disconnect boundaries; no failover, checkpoint recovery, phase accuracy, source support or latency qualification"});
    result["evidence_class"] = json!(eew_domain::EvidenceClass::ComponentOnly);
    result["prospective_metrics_eligible"] = json!(false);
    if capture_successors {
        result["capture_successors_complete"] =
            json!(capture_successors_complete && status == "stopped");
        result["capture_roots"] = json!(capture_roots);
    }
    if config.verified_buffered_capture {
        result["verified_buffered_capture"] = json!(true);
    }
    if let Some(selection) = &config.verified_station_assembly {
        result["verified_station_assembly"] = json!(selection);
    }
    if let Some(selection) = &config.verified_vertical_motion {
        result["verified_vertical_motion"] = json!(selection);
    }
    if let Some(selection) = &config.verified_vertical_counts {
        result["verified_vertical_counts"] = json!(selection);
    }
    if let Some(preparation) = response_preparation {
        result["station_response_preparation"] = preparation;
    }
    if config.verified_station_diagnostics {
        result["verified_station_diagnostics"] = json!(true);
    }
    if let Some(startup) = config.verified_station_displacement {
        result["verified_station_displacement"] = displacement_declaration(startup);
    }
    if let Some(mut shadow_result) = shadow_result {
        shadow_result["selection"] = json!(shadow_selection);
        result["shadow_dsp"] = shadow_result;
        result["qualification"] = json!(
            "finite development transport; verified capture gates native station processing and durable resume; separate bounded provisional DSP diagnostics may run before acknowledgement; host receipt UTC unqualified and disconnect loss unknown; no continuous, failover, phase, source, latency or warning qualification"
        );
    }
    if let Some(segment_bytes) = options.journal_segment_bytes {
        result["segmented_journal"] = config
            .verified_journal_encoding
            .primary_selection(segment_bytes, config.verified_journal_maximum_epochs);
    }
    if working_retirement {
        result["schema_version"] = json!("eew.development-regional.result/2");
        result["working_state_policy"] = json!("retire_superseded_metadata_v1");
    }
    if !config.verified_standbys.is_empty() {
        result["handover_policy"] = json!("verified_cold_standby_v2");
        result["qualification"] = json!(
            "finite development transport with original capture before station processing; cold handover requires verified overlap for every selected channel; sample loss unknown and host receipt UTC unqualified"
        );
    }
    if let Some(predecessor) = predecessor_provenance {
        result["schema_version"] = json!("eew.development-regional.result/4");
        result["predecessor"] = predecessor.clone();
        result["capture_roots"] = json!(capture_roots);
        result["closed_progress_witnesses"] = json!(closed_progress_witnesses);
        result["qualification"] = json!(
            "finite unselected native processing after cold finalized-predecessor recovery; original configuration, metadata and raw coverage verified; new real clock domain and warmup; no provider resume, crash-tail, continuous, phase, source, latency or warning qualification"
        );
        ensure!(
            serde_json::to_vec(&result)?.len() <= MAX_RESULT_BYTES,
            "regional result exceeds its byte bound"
        );
    }
    if options.checkpoint {
        result["schema_version"] = json!("eew.development-regional.result/5");
        result["checkpoint_policy"] = json!("cold_confirmed_prefix_unknown_tail_withheld_v1");
        result["capture_roots"] = json!(capture_roots);
        if let Some(witnesses) = standby_witnesses {
            result["inherited_standby_witnesses"] = witnesses;
        }
        result["closed_progress_witnesses"] = json!(closed_progress_witnesses);
        result["unknown_tail_witnesses"] = json!(unknown_tail_witnesses);
        result["qualification"] = json!(
            "finite unselected native processing with confirmed-prefix engineering checkpoints; unknown prior input withheld under an explicit admission policy; no exact replay, old clock, signal history, provider resume, continuous, phase, latency, warning or power-loss qualification"
        );
    }
    if let Some(authority) = motion_authority {
        let all_heads_closed = status == "stopped"
            && result["journal"].is_object()
            && result["journal"]["failure"].is_null()
            && station_results.len() == config.stations.len()
            && station_results
                .iter()
                .all(|s| s["journal_admitted_motion_heads"].as_u64() == Some(0));
        result["verified_station_motion"] = json!({"authority":authority,"input":"verified original capture",
            "journal_terminal_state":if all_heads_closed {"closed"} else {"unconfirmed"},
            "motion_state_restored":!warm_stations.is_empty(),
            "warning_capability":false});
    }
    if !warm_stations.is_empty() {
        result["warm_handover_stations"] = json!(warm_stations.len());
    }
    if let Some(finish) = direct_finish {
        let mut direct = finish.await.unwrap_or_else(|_| {
            json!({
                "failure":"regional direct motion finalization outcome unknown",
                "journal_terminal_state":"unconfirmed","warning_capability":false,
            })
        });
        if let Some(maximum) = direct_journal_epochs {
            direct["journal_layout"] = nowcast::journal_layout(maximum);
        }
        result["verified_direct_motion"] = direct;
    }
    if let Some(run) = regional_policy {
        let direct = &result["verified_direct_motion"];
        let closed = direct["journal_terminal_state"] == "closed"
            && direct["failure"].is_null()
            && result["verified_station_motion"]["journal_terminal_state"] == "closed";
        result["verified_observed_policy"] = run.finish(closed).await;
    }
    if let Some(finish) = source_finish {
        result["verified_source"] = finish.await.unwrap_or_else(|_| {
            json!({
                "failure":"regional source finalization outcome unknown",
                "journal_terminal_state":"unconfirmed","warning_capability":false,
            })
        });
    }
    if options.checkpoint
        || predecessor_provenance.is_some()
        || options.station_motion
        || capture_successors
    {
        ensure!(
            serde_json::to_vec(&result)?.len() <= MAX_RESULT_BYTES,
            "regional result exceeds its byte bound"
        );
    }
    let persisted = result.clone();
    observe_owned_io(
        "regional result write",
        DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT,
        move || persist(primary.as_ref(), "result.json", &persisted),
    )
    .await?;
    Ok(result)
}

fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

async fn finish_journal(
    writer: oneshot::Receiver<JournalSummary>,
    authority: &Authority,
    deadline: Duration,
) -> Option<JournalSummary> {
    match tokio::time::timeout(deadline, writer).await {
        Ok(Ok(summary)) => Some(summary),
        _ => {
            authority.fail("regional journal drain outcome unknown");
            None
        }
    }
}

fn publish_final_journal_failure(
    station_views: Vec<station_view::Publisher>,
    terminal_admitted: bool,
    journal: Option<&JournalSummary>,
    authority: &Authority,
    clock: &dyn Clock,
) {
    use eew_backend::live_station::view::{
        REGIONAL_JOURNAL_BYTE_LIMIT, REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED,
        REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
    };

    if station_views.is_empty()
        || (terminal_admitted
            && journal.is_some_and(|summary| {
                summary.failure.is_none()
                    && summary
                        .segments
                        .as_ref()
                        .is_none_or(journal_segments::Summary::terminal_confirmed)
            }))
    {
        return;
    }
    let category = match authority.station_failure_category() {
        Some(category @ (REGIONAL_JOURNAL_BYTE_LIMIT | REGIONAL_JOURNAL_FREE_SPACE_RESERVE)) => {
            category
        }
        _ => REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED,
    };
    if let Ok(observed) = clock.now() {
        for view in station_views {
            view.final_journal_failure(category, observed);
        }
    }
}

fn persist(storage: &dyn CaptureStorage, name: &str, value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    let maximum = if matches!(
        value["schema_version"].as_str(),
        Some("eew.development-regional.result/4" | "eew.development-regional.result/5")
    ) {
        MAX_RESULT_BYTES
    } else {
        MAX_DESCRIPTOR_BYTES
    };
    ensure!(bytes.len() <= maximum, "regional result byte capacity");
    storage.write_immutable(name, &bytes)?;
    ensure!(
        storage.read(name)? == bytes,
        "regional diagnostic read-back differs"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_capture::FilesystemCaptureStorage;
    use eew_core::SystemClock;
    use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};

    #[test]
    fn successive_runs_reuse_response_designs_only_for_the_same_stations() -> Result<()> {
        let capacity = |cache: &ResponsePreparationCache| {
            let debug = format!("{cache:?}");
            debug.split("capacity: ").nth(1).map(|rest| {
                rest.split(|c: char| !c.is_ascii_digit())
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
        };
        let one = vec![SeedLinkStationKey::new("CI", "PAS")?];
        let other = vec![SeedLinkStationKey::new("CI", "USC")?];
        let designs = ResponseDesigns::default();
        assert_eq!(capacity(&designs.take(&one)).as_deref(), Some("6"));

        designs.keep(one.clone(), ResponsePreparationCache::new(99));
        let kept = designs.take(&one);
        assert_eq!(capacity(&kept).as_deref(), Some("99"));
        designs.keep(one.clone(), kept);
        assert_eq!(capacity(&designs.take(&other)).as_deref(), Some("6"));
        assert_eq!(capacity(&designs.take(&one)).as_deref(), Some("6"));
        Ok(())
    }

    #[test]
    fn witnessed_results_use_their_released_byte_bound_without_expanding_legacy_results()
    -> Result<()> {
        let root = tempfile::TempDir::new()?;
        let storage = FilesystemCaptureStorage::open_existing(root.path())?;
        let mut value = json!({"schema_version":"eew.development-regional.result/2","authored_padding":"x".repeat(2 * 1024 * 1024)});
        assert!(persist(&storage, "legacy-result.json", &value).is_err());
        assert!(storage.read_optional("legacy-result.json")?.is_none());
        for version in [4, 5] {
            value["schema_version"] = json!(format!("eew.development-regional.result/{version}"));
            let name = format!("witnessed-{version}.json");
            persist(&storage, &name, &value)?;
            assert_eq!(
                serde_json::from_slice::<Value>(&read_bounded(
                    &root.path().join(name),
                    MAX_RESULT_BYTES
                )?)?,
                value
            );
        }
        value["authored_padding"] = json!("x".repeat(8 * 1024 * 1024));
        assert!(persist(&storage, "oversized-result.json", &value).is_err());
        assert!(storage.read_optional("oversized-result.json")?.is_none());
        Ok(())
    }

    pub(super) fn authority() -> Arc<Authority> {
        let (stop, _) = watch::channel(false);
        Arc::new(Authority {
            failure: Mutex::new(None),
            stop,
            leases: Mutex::new(Vec::new()),
        })
    }

    #[tokio::test]
    async fn periodic_checkpoint_waits_for_the_full_initial_station_roster() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut owners = Vec::new();
        for (name, segment_bytes) in [("plain", None), ("segmented", Some(64 * 1024))] {
            let directory = root.path().join(name);
            fs::create_dir(&directory)?;
            let snapshot = directory.join("checkpoint.json");
            let owner = authority();
            let storage = JournalStoragePolicy {
                encoding: if segment_bytes.is_some() {
                    journal_segments::Encoding::Gzip
                } else {
                    journal_segments::Encoding::Jsonl
                },
                segment_bytes,
                maximum_epochs: None,
                minimum_free_bytes: 0,
            };
            let (journal, done) = start_selected_journal(
                &directory.join("regional.jsonl"),
                storage,
                owner.clone(),
                Some(checkpoint::Writer::new(snapshot.clone(), json!({}), 2)),
            )?;
            journal.emit(json!({"record_type":"header"}));
            journal.emit(json!({"record_type":"station_initialized","checkpoint_station":{"network":"XF","station":"A"}}));
            owners.push((journal, done, owner, snapshot));
        }
        tokio::time::sleep(checkpoint::INTERVAL + Duration::from_millis(300)).await;
        for (journal, done, owner, snapshot) in owners {
            assert!(!snapshot.exists());
            assert_eq!(owner.failure(), None);
            journal.emit(json!({"record_type":"station_initialized","checkpoint_station":{"network":"XF","station":"B"}}));
            journal.confirm_checkpoint(Duration::from_secs(4)).await?;
            let state: Value = serde_json::from_slice(&fs::read(snapshot)?)?;
            assert_eq!(
                state["stations"],
                json!([{"network":"XF","station":"A"},{"network":"XF","station":"B"}])
            );
            journal.seal(json!({"record_type":"finalization"}));
            drop(journal);
            assert!(
                tokio::time::timeout(Duration::from_secs(4), done)
                    .await??
                    .failure
                    .is_none()
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn monitor_readiness_waits_for_initial_checkpoint_acknowledgement() -> Result<()> {
        use std::{future, task::Poll};

        let (sender, receiver) = synchronous::sync_channel(1);
        let journal = Journal {
            sender,
            sealed: Arc::new(AtomicBool::new(false)),
            authority: authority(),
            terminal: None,
        };
        let (request, mut ready) = StationViewRequest::monitor();
        let startup = finish_regional_startup(
            Some(request),
            Some((&journal, DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT)),
        );
        let mut startup = std::pin::pin!(startup);
        let pending = future::poll_fn(|context| {
            Poll::Ready(future::Future::poll(startup.as_mut(), context).is_pending())
        })
        .await;
        assert!(pending);
        let JournalWork::Confirm(acknowledge) = receiver.try_recv()? else {
            anyhow::bail!("checkpoint confirmation was not queued");
        };
        assert!(matches!(
            ready.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        acknowledge
            .send(())
            .map_err(|()| anyhow::anyhow!("startup dropped the confirmation"))?;
        startup.await?;
        drop(ready.try_recv()?);
        Ok(())
    }

    #[test]
    fn a_checkpoint_confirmation_deadline_remains_failed_after_late_acknowledgement() -> Result<()>
    {
        let authority = authority();
        let (sender, receiver) = synchronous::sync_channel(1);
        let journal = Journal {
            sender,
            sealed: Arc::new(AtomicBool::new(false)),
            authority: authority.clone(),
            terminal: None,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?;
        let (request, mut ready) = StationViewRequest::monitor();
        assert!(
            runtime
                .block_on(finish_regional_startup(
                    Some(request),
                    Some((&journal, Duration::from_millis(20))),
                ))
                .is_err()
        );
        assert!(matches!(
            ready.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        let failure = authority.failure();
        assert!(
            failure
                .as_deref()
                .is_some_and(|reason| reason.contains("outcome unknown"))
        );
        if let JournalWork::Confirm(acknowledge) = receiver.recv()? {
            assert!(acknowledge.send(()).is_err());
        } else {
            anyhow::bail!("checkpoint confirmation was not queued");
        }
        assert!(matches!(
            ready.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert_eq!(authority.failure(), failure);
        assert!(*authority.stop.borrow());
        Ok(())
    }

    #[test]
    fn journal_deadline_does_not_hold_tokio_runtime_shutdown() -> Result<()> {
        let (entered, started) = synchronous::channel();
        let (release, gate) = synchronous::channel::<()>();
        let writer = spawn_journal_writer(move || {
            entered.send(()).unwrap_or(());
            gate.recv().unwrap_or(());
            JournalSummary {
                lines_written: 0,
                bytes_written: 0,
                peak_event_queue_age_nanos: None,
                failure: None,
                sha256: None,
                segments: None,
            }
        })?;
        started.recv_timeout(Duration::from_secs(2))?;
        let authority = authority();
        let owner_authority = authority.clone();
        let (drained, observed) = synchronous::channel();
        let (closed, returned) = synchronous::channel();
        let owner = thread::spawn(move || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()?;
            let summary = runtime.block_on(finish_journal(
                writer,
                &owner_authority,
                Duration::from_millis(20),
            ));
            ensure!(
                summary.is_none(),
                "a blocked journal outcome cannot be reported as known"
            );
            drained.send(()).unwrap_or(());
            drop(runtime);
            closed.send(()).unwrap_or(());
            Ok(())
        });
        let timed_out = observed.recv_timeout(Duration::from_secs(5)).is_ok();
        let bounded = timed_out && returned.recv_timeout(Duration::from_secs(2)).is_ok();
        // Always release the authored blocking operation before reporting the
        // regression, including with the old runtime-joining implementation.
        drop(release);
        owner
            .join()
            .map_err(|_| anyhow::anyhow!("runtime owner panicked"))??;
        assert!(timed_out, "journal deadline did not return");
        assert!(
            bounded,
            "runtime shutdown still waited for the journal writer after its deadline"
        );
        assert_eq!(
            authority.failure().as_deref(),
            Some("regional journal drain outcome unknown")
        );
        Ok(())
    }

    #[tokio::test]
    async fn stalled_read_back_keeps_its_outcome_unconfirmed_after_late_worker_completion()
    -> Result<()> {
        struct BlockedReadBack {
            release: synchronous::Receiver<()>,
            entered: oneshot::Sender<()>,
        }

        // The sender is taken while holding the same lock as the one-shot gate.
        struct BlockedInventory(Mutex<Option<BlockedReadBack>>);

        impl CaptureStorage for BlockedInventory {
            fn write_immutable(&self, _: &str, _: &[u8]) -> Result<(), CaptureError> {
                unreachable!("read-back never writes")
            }

            fn read(&self, _: &str) -> Result<Vec<u8>, CaptureError> {
                unreachable!("authored inventory is empty")
            }

            fn read_optional(&self, _: &str) -> Result<Option<Vec<u8>>, CaptureError> {
                unreachable!("authored inventory is empty")
            }

            fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
                let gate = self.0.lock().unwrap().take().unwrap();
                gate.entered.send(()).unwrap_or(());
                gate.release.recv().unwrap_or(());
                Ok(Vec::new())
            }
        }

        let (release, wait) = synchronous::channel::<()>();
        let (entered, started) = oneshot::channel();
        let stalled = Arc::new(BlockedInventory(Mutex::new(Some(BlockedReadBack {
            release: wait,
            entered,
        }))));
        let protected = Arc::downgrade(&stalled);
        let task = tokio::spawn(reconcile_raw_capture(
            stalled,
            1,
            Duration::from_millis(100),
        ));
        tokio::time::timeout(Duration::from_secs(3), started).await??;
        let error = tokio::time::timeout(Duration::from_secs(3), task)
            .await??
            .expect_err("unobserved read-back must remain unknown");
        assert_eq!(error.unconfirmed_reason(), Some("no_verified_progress"));
        assert!(
            protected.upgrade().is_some(),
            "late worker owns its storage"
        );
        let healthy = tempfile::tempdir()?;
        let independent = Arc::new(FilesystemCaptureStorage::open_existing(healthy.path())?);
        assert_eq!(
            reconcile_raw_capture(independent, 1, Duration::from_secs(3)).await?,
            0
        );
        release.send(())?;
        tokio::time::timeout(Duration::from_secs(3), async {
            while protected.upgrade().is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        assert_eq!(error.unconfirmed_reason(), Some("no_verified_progress"));
        Ok(())
    }

    #[test]
    fn stalled_checkpoint_witness_does_not_hold_runtime_or_publish_a_late_result() -> Result<()> {
        let authority = authority();
        let worker_authority = Arc::downgrade(&authority);
        let (release, blocked) = synchronous::channel::<()>();
        let (entered, started) = synchronous::channel();
        let (completion, observed) = synchronous::channel();
        let (finished, returned) = synchronous::channel();
        let owner = thread::spawn(move || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()?;
            let result = runtime.block_on(observe_closed_progress_witnesses(
                &authority,
                Duration::from_millis(100),
                move |verified| {
                    verified();
                    entered.send(())?;
                    let _released = blocked.recv();
                    Ok("authored witness returned after its deadline")
                },
            ));
            completion.send((result, authority.failure()))?;
            drop(runtime);
            drop(authority);
            finished.send(())?;
            Ok(())
        });

        let worker_started = started.recv_timeout(Duration::from_secs(3)).is_ok();
        let finalization = observed.recv_timeout(Duration::from_secs(3));
        let runtime_returned = returned.recv_timeout(Duration::from_secs(3)).is_ok();
        let lease_retained = worker_authority.upgrade().is_some();
        // Release the authored fault even on the unbounded predecessor.
        drop(release);
        owner
            .join()
            .map_err(|_| anyhow::anyhow!("runtime owner panicked"))??;

        assert!(worker_started);
        let (witnesses, failure) = finalization?;
        assert!(witnesses.is_none());
        assert_eq!(
            failure.as_deref(),
            Some(
                "regional closed progress witness: regional raw read-back stalled; outcome unknown"
            )
        );
        assert!(runtime_returned, "witness read blocked runtime shutdown");
        assert!(
            lease_retained,
            "late witness worker dropped its storage authority"
        );
        Ok(())
    }

    #[test]
    fn stalled_predecessor_read_returns_unknown_and_retains_its_checkpoint_lease() -> Result<()> {
        let root = tempfile::tempdir()?;
        drop(checkpoint::acquire_owner(root.path(), true)?);
        let predecessor = root.path().to_path_buf();
        let (release, blocked) = synchronous::channel::<()>();
        let (entered, started) = synchronous::channel();
        let (completed, observed) = synchronous::channel();
        let owner = thread::spawn(move || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()?;
            let result = runtime.block_on(observe_predecessor(
                Duration::from_millis(100),
                move |verified| {
                    let lease = checkpoint::acquire_owner(&predecessor, false)?;
                    verified();
                    entered.send(())?;
                    let _released = blocked.recv();
                    Ok(lease)
                },
            ));
            drop(runtime);
            completed.send(result)?;
            Ok(())
        });

        let worker_started = started.recv_timeout(Duration::from_secs(3)).is_ok();
        let startup = observed.recv_timeout(Duration::from_secs(3));
        let lease_retained = checkpoint::acquire_owner(root.path(), false).is_err();
        // Always release the authored storage fault before checking the outcome.
        drop(release);
        owner
            .join()
            .map_err(|_| anyhow::anyhow!("runtime owner panicked"))??;

        assert!(worker_started);
        assert!(
            lease_retained,
            "late predecessor read lost its checkpoint owner"
        );
        let Err(error) = startup? else {
            anyhow::bail!("a stalled predecessor was admitted");
        };
        assert_eq!(
            error.to_string(),
            "regional predecessor verification: regional raw read-back stalled; outcome unknown"
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if checkpoint::acquire_owner(root.path(), false).is_ok() {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "late verifier did not release its checkpoint owner"
            );
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    #[test]
    fn station_health_observes_same_receipt_dispatch_and_typed_assembly() -> Result<()> {
        let mut counters = StationCounters::default();
        assert!(
            json!(counters)
                .get("maximum_receipt_to_verified_dispatch_nanos")
                .is_none()
        );
        assert!(
            json!(counters)
                .get("journal_admitted_assembly_dispositions")
                .is_none()
        );

        counters.observe_verified_dispatch(191_000_000, 1_000_000);
        counters.observe_verified_dispatch(300_000_000, 240_000_000);
        let closed_start = UtcTimestamp::from_unix_nanos(1_484_006_403_000_000_000)?;
        counters.observe_assembly_disposition(&ComponentInputDisposition::AcceptedPending);
        counters.observe_assembly_disposition(&ComponentInputDisposition::Late {
            finalized_through_start_utc: closed_start,
        });
        counters.observe_assembly_disposition(&ComponentInputDisposition::Duplicate);
        counters.observe_assembly_disposition(&ComponentInputDisposition::Late {
            finalized_through_start_utc: closed_start,
        });
        let report = json!(counters);
        assert_eq!(
            report["maximum_receipt_to_verified_dispatch_nanos"],
            190_000_000
        );
        assert_eq!(
            report["journal_admitted_assembly_dispositions"],
            json!({"accepted_pending":1, "late":2, "duplicate":1, "outside_declared_triplet":0})
        );
        Ok(())
    }

    #[test]
    fn acknowledged_capture_inconsistency_remains_an_integrity_failure() {
        let storage_unavailable = CaptureError::io(
            "read_manifest",
            "test-manifest",
            std::io::ErrorKind::PermissionDenied.into(),
        );
        let missing_manifest = CaptureError::io(
            "read_manifest",
            "test-manifest",
            std::io::ErrorKind::NotFound.into(),
        );
        let missing_chunk = CaptureError::MissingChunk {
            file_name: "test.chunk".to_owned(),
        };
        assert_eq!(
            RawReadBackError::from(storage_unavailable).unconfirmed_reason(),
            Some("storage_unavailable")
        );
        assert_eq!(
            RawReadBackError::from(missing_manifest).unconfirmed_reason(),
            None
        );
        assert_eq!(
            RawReadBackError::from(missing_chunk).unconfirmed_reason(),
            None
        );
    }

    fn receipt() -> CaptureReceipt {
        CaptureReceipt {
            result_schema_version: "eew.capture.receipt/1",
            evidence_class: "component_only",
            record_id: "0".repeat(64),
            chunk_id: "1".repeat(64),
            payload_sha256: "2".repeat(64),
            manifest_sha256: "3".repeat(64),
            chunk_file: "fixture.chunk".to_owned(),
            manifest_file: "fixture.manifest.json".to_owned(),
            payload_size_bytes: 1,
        }
    }

    fn capture(station: &str) -> SeedLinkCaptureEvent {
        SeedLinkCaptureEvent::Captured {
            provider_id: "authored".to_owned(),
            endpoint_id: "authored".to_owned(),
            session_id: "authored".to_owned(),
            configured_subscription: format!("SEEDLINK:{station}:00_H_H_Z.3D"),
            wire_station_id: Some(station.to_owned()),
            wire_sequence: 1,
            sequence: SequenceDisposition::First { current: 1 },
            capture: Box::new(receipt()),
            waveform: eew_core::WaveformObservation::Unavailable {
                stream: None,
                reason: "authored dispatch-only fixture".to_owned(),
            },
        }
    }

    #[test]
    fn full_station_queue_cannot_hide_scoped_invalidation() -> Result<()> {
        let authority = authority();
        let root = tempfile::tempdir()?;
        let storage_a = Arc::new(checkpoint::OwnedStorage::new(
            FilesystemCaptureStorage::new(root.path().join("a"))?,
            authority.clone(),
        ));
        let storage_b = Arc::new(checkpoint::OwnedStorage::new(
            FilesystemCaptureStorage::new(root.path().join("b"))?,
            authority.clone(),
        ));
        let clock = AuthorityClock {
            inner: Arc::new(SystemClock::new()),
            last: Mutex::new(None),
            authority: authority.clone(),
        };
        let (sender, _journal) = synchronous::sync_channel(16);
        let journal = Journal {
            sender,
            sealed: Arc::new(AtomicBool::new(false)),
            authority: authority.clone(),
            terminal: None,
        };
        let mut routes = BTreeMap::new();
        let mut receivers = Vec::new();
        for (station, selected) in [("XF_A", "a"), ("XF_B", "b")] {
            let (sender, receiver) = mpsc::channel(1);
            receivers.push(receiver);
            routes.insert(
                station.to_owned(),
                StationRoute {
                    grant_handoff: false,
                    sender,
                    queue_slots: Arc::new(Semaphore::new(1)),
                    queue_drops: Arc::new(AtomicU64::new(0)),
                    continuity: StationContinuity {
                        generation: Arc::new(AtomicU64::new(0)),
                        selected_connection: selected.to_owned(),
                        standby: None,
                        view: None,
                    },
                },
            );
        }
        dispatch(
            "a",
            None,
            &capture("XF_A"),
            &storage_a,
            &routes,
            &clock,
            &journal,
        );
        dispatch(
            "a",
            None,
            &capture("XF_A"),
            &storage_a,
            &routes,
            &clock,
            &journal,
        );
        let a = routes.get("XF_A").context("a")?;
        let b = routes.get("XF_B").context("b")?;
        assert_eq!(a.continuity.generation.load(Ordering::Acquire), 1);
        assert_eq!(a.queue_drops.load(Ordering::Acquire), 1);
        assert_eq!(b.continuity.generation.load(Ordering::Acquire), 0);
        let loss = SeedLinkCaptureEvent::TransportFailure {
            connection_attempt: 1,
            session_id: None,
            category: "authored_disconnect",
            message: "authored disconnect".to_owned(),
        };
        dispatch("a", None, &loss, &storage_a, &routes, &clock, &journal);
        assert_eq!(a.continuity.generation.load(Ordering::Acquire), 2);
        assert_eq!(b.continuity.generation.load(Ordering::Acquire), 0);
        dispatch(
            "b",
            None,
            &capture("XF_B"),
            &storage_b,
            &routes,
            &clock,
            &journal,
        );
        let StationMessage::Delivery(first, _) = receivers[0].try_recv()? else {
            anyhow::bail!("missing station delivery");
        };
        let StationMessage::Delivery(other, _) = receivers[1].try_recv()? else {
            anyhow::bail!("missing other station delivery");
        };
        assert!(Arc::ptr_eq(&first.capture_storage, &storage_a));
        assert!(Arc::ptr_eq(&other.capture_storage, &storage_b));
        assert_eq!(other.generation, 0);
        dispatch(
            "a",
            None,
            &capture("XF_A"),
            &storage_b,
            &routes,
            &clock,
            &journal,
        );
        let StationMessage::Delivery(successor, _) = receivers[0].try_recv()? else {
            anyhow::bail!("missing successor delivery");
        };
        assert!(Arc::ptr_eq(&successor.capture_storage, &storage_b));
        assert_eq!(successor.generation, 2);
        assert!(authority.failure().is_none());
        Ok(())
    }

    #[test]
    fn redundant_burst_preserves_slots_for_selected_station_delivery() -> Result<()> {
        let authority = authority();
        let root = tempfile::tempdir()?;
        let storage = Arc::new(checkpoint::OwnedStorage::new(
            FilesystemCaptureStorage::new(root.path().join("raw"))?,
            authority.clone(),
        ));
        let clock = AuthorityClock {
            inner: Arc::new(SystemClock::new()),
            last: Mutex::new(None),
            authority: authority.clone(),
        };
        let (sender, rows) = synchronous::sync_channel(16);
        let journal = Journal {
            sender,
            sealed: Arc::new(AtomicBool::new(false)),
            authority: authority.clone(),
            terminal: None,
        };
        let generation = Arc::new(AtomicU64::new(0));
        let queue_drops = Arc::new(AtomicU64::new(0));
        let connections = ["primary", "standby", "redundant-a", "redundant-b"].map(str::to_owned);
        let standby = Arc::new(standby::Route::new("standby".to_owned()));
        let (routes, mut receiver) = StationRoute::for_station(
            connections.iter(),
            StationContinuity {
                generation: generation.clone(),
                selected_connection: "primary".to_owned(),
                standby: Some(standby.clone()),
                view: None,
            },
            queue_drops.clone(),
            1,
            false,
        );
        let routes: BTreeMap<_, _> = routes
            .into_iter()
            .map(|(connection, route)| (connection, BTreeMap::from([("XF_A".to_owned(), route)])))
            .collect();
        let send = |connection| {
            dispatch(
                connection,
                None,
                &capture("XF_A"),
                &storage,
                &routes[connection],
                &clock,
                &journal,
            );
        };
        for connection in ["redundant-a", "redundant-b", "standby", "primary"] {
            send(connection);
        }
        for connection in &connections {
            let (ack, _) = oneshot::channel();
            routes[connection]["XF_A"]
                .sender
                .try_send(StationMessage::GrantDrained(ack))?;
        }

        assert_eq!(generation.load(Ordering::Acquire), 0);
        assert_eq!(standby.state()?.standby_generation, 0);
        assert_eq!(queue_drops.load(Ordering::Acquire), 1);
        for connection in ["redundant-a", "standby", "primary"] {
            let StationMessage::Delivery(delivery, slot) = receiver.try_recv()? else {
                anyhow::bail!("missing queued delivery");
            };
            assert_eq!(delivery.connection, connection);
            assert_eq!(delivery.generation, 0);
            drop(slot);
        }
        send("primary");
        for _ in &connections {
            assert!(matches!(
                receiver.try_recv()?,
                StationMessage::GrantDrained(_)
            ));
        }
        let StationMessage::Delivery(delivery, _) = receiver.try_recv()? else {
            anyhow::bail!("missing primary delivery after grant barriers");
        };
        assert_eq!(delivery.connection, "primary");
        assert_eq!(delivery.generation, 0);
        assert!(receiver.try_recv().is_err());
        let refused: Vec<_> = rows
            .try_iter()
            .filter_map(|row| match row {
                JournalWork::Event { value, .. }
                    if value["record_type"] == "station_dispatch_withheld" =>
                {
                    Some(value)
                }
                _ => None,
            })
            .collect();
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0]["connection"], "redundant-b");
        assert_eq!(refused[0]["reason"], "station_queue_full");
        assert!(authority.failure().is_none());
        Ok(())
    }

    struct BackwardsClock(AtomicU64);
    impl Clock for BackwardsClock {
        fn now(&self) -> std::result::Result<ClockReading, ClockError> {
            let monotonic = if self.0.fetch_add(1, Ordering::AcqRel) == 0 {
                100
            } else {
                50
            };
            Ok(ClockReading {
                utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1000)?),
                monotonic: MonotonicTimestamp::from_nanos(monotonic),
            })
        }
    }

    #[test]
    fn shared_authority_clock_failure_stops_every_connection() -> Result<()> {
        let authority = authority();
        let clock = AuthorityClock {
            inner: Arc::new(BackwardsClock(AtomicU64::new(0))),
            last: Mutex::new(None),
            authority: authority.clone(),
        };
        clock.now()?;
        assert!(matches!(
            clock.now(),
            Err(ClockError::MonotonicMovedBackwards)
        ));
        assert!(authority.failure().is_some());
        assert!(*authority.stop.borrow());
        Ok(())
    }

    fn journal_status_fixture(
        name: &str,
        clock: Arc<eew_core::ManualClock>,
    ) -> Result<(station_view::Publisher, eew_backend::BackendService)> {
        use eew_backend::{BackendService, live_station::DevelopmentStationProcessor};
        use eew_ingest::{
            FrameLimits, SeedLinkEndpoint, SeedLinkProtocol, SeedLinkStationSubscription,
            SeedLinkTransportSecurity,
        };
        use eew_protocol::{BuildIdentity, Limits, OpaqueId, ProtocolTimestamp};

        let producer = ProducerIdentity {
            component: "fixture.pressure".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build", "fixture.pressure")?,
                commit_sha: "0".repeat(40),
                version: "0.1.0".to_owned(),
                target: "authored".to_owned(),
                dirty: false,
            },
            configuration_sha256: eew_protocol::Sha256Hex::from_content_hash(
                eew_domain::ContentHash::from_bytes([0; 32]),
            ),
        };
        let station = SeedLinkStationKey::new("XF", "PRESS")?;
        let session = SeedLinkSessionConfig::new(
            SeedLinkEndpoint::new("127.0.0.1", 18000, SeedLinkTransportSecurity::Plaintext)?,
            SeedLinkProtocol::V4,
            vec![SeedLinkStationSubscription::new(
                station.clone(),
                vec!["00_H_H_Z.D".to_owned()],
            )?],
            Some("ShakeMon::authored-pressure".to_owned()),
            Duration::from_secs(1),
            Duration::from_secs(1),
            FrameLimits::default(),
        )?;
        let (mut request, ready) = StationViewRequest::monitor();
        let processing = DevelopmentStationProcessor::new(producer.clone())?
            .summary()
            .clone();
        let publisher = request.attach(
            &station,
            &session,
            ("route.a", None),
            processing,
            clock.now()?,
            None,
        )?;
        let mut service = BackendService::new_with_publication_clock(
            &format!("fixture.{name}"),
            &format!("epoch.{name}"),
            producer,
            ProtocolTimestamp::from_utc(clock.now()?.utc.utc()),
            Limits {
                maximum_message_bytes: 16_777_216,
                maximum_snapshot_products: 256,
                maximum_delta_changes: 256,
                maximum_waveform_viewport_samples: 8192,
                journal_capacity: 256,
                maximum_monitored_sites: 32,
            },
            clock,
        )?;
        request.finish()?;
        service.attach_development_regional_station_monitor(ready.blocking_recv()?)?;
        Ok((publisher, service))
    }

    fn journal_status_monitor_health(
        service: &mut eew_backend::BackendService,
    ) -> Result<eew_backend::live_station::view::Health> {
        use eew_backend::live_station::{
            monitor,
            view::{Health, SCHEMA},
        };
        use eew_protocol::BackendMode;

        let cut = service.snapshot();
        assert_eq!(cut.mode, BackendMode::LiveShadow);
        let health = cut
            .products
            .iter()
            .find(|p| p.payload_schema_version == SCHEMA)
            .context("regional station health envelope")?;
        let health: Health = serde_json::from_value(health.payload.clone())?;
        let monitor = cut
            .products
            .iter()
            .find(|product| product.payload_schema_version == monitor::SCHEMA)
            .context("regional monitor health envelope")?;
        let monitor: monitor::Monitor = serde_json::from_value(monitor.payload.clone())?;
        assert_eq!(monitor.stations.len(), 1);
        if health.finished {
            assert!(monitor.stations[0].active_transport_session.is_none());
        }
        assert_eq!(
            monitor.stations[0].health.failure_category,
            health.failure_category
        );
        Ok(health)
    }

    #[test]
    fn journal_bounds_reach_the_regional_station_cut_and_a_fresh_owner_clears_them() -> Result<()> {
        use eew_backend::{
            LinkState,
            live_station::view::{
                REGIONAL_JOURNAL_BYTE_LIMIT, REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
            },
        };
        use eew_core::ManualClock;
        let root = tempfile::tempdir()?;
        let first = json!({"record_type":"authored_header"});
        let event = json!({"record_type":"authored_diagnostic","words":"bounded work"});
        let first_len = serde_json::to_vec(&first)?.len() + 1;
        let event_len = serde_json::to_vec(&event)?.len() + 1;
        let byte_limit = first_len + event_len - 1;
        let utc = UtcTimestamp::from_unix_nanos(1_700_000_000_000_000_000)?;
        let clock = Arc::new(ManualClock::new(
            ServerReceiptTimestamp::new(utc),
            MonotonicTimestamp::from_nanos(10),
        ));
        for (name, disk_reserve, fault) in [
            (
                "limited",
                0,
                Some((
                    REGIONAL_JOURNAL_BYTE_LIMIT,
                    "regional journal byte capacity",
                )),
            ),
            (
                "low-space",
                u64::MAX,
                Some((
                    REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
                    "regional journal storage pressure",
                )),
            ),
            ("fresh", 0, None),
        ] {
            let path = root.path().join(format!("{name}.jsonl"));
            let run = authority();
            let (mut publisher, mut service) = journal_status_fixture(name, clock.clone())?;
            assert!(
                journal_status_monitor_health(&mut service)?
                    .failure_category
                    .is_none()
            );

            let (journal, done) =
                start_journal(&path, disk_reserve, byte_limit, run.clone(), None)?;
            assert!(journal.try_emit(first.clone()));
            match name {
                "limited" => assert!(journal.try_emit(event.clone())),
                "fresh" => assert!(journal.seal(json!({"record_type":"finalization"}))),
                _ => {}
            }
            let result = done.blocking_recv()?;
            assert_eq!(
                result.failure.as_deref(),
                fault.map(|(_, diagnostic)| diagnostic)
            );
            assert_eq!(
                run.failure().as_deref(),
                fault.map(|_| "regional journal write failed")
            );
            assert_eq!(*run.stop.borrow(), fault.is_some());
            if name == "limited" {
                assert_eq!(result.bytes_written, first_len);
                assert_eq!(
                    fs::read(&path)?,
                    [serde_json::to_vec(&first)?, vec![b'\n']].concat()
                );
            }
            if name == "fresh" {
                assert_eq!(result.lines_written, 2);
                assert!(result.sha256.is_some());
            }
            publisher.station(
                None,
                &[],
                None,
                run.station_failure_category(),
                true,
                clock.now()?,
            );
            assert!(service.poll_development_live_station()?.is_some());
            let health = journal_status_monitor_health(&mut service)?;
            assert!(health.finished);
            assert_eq!(health.transport_link, LinkState::Lost);
            assert_eq!(
                health.failure_category.as_deref(),
                fault.map(|(category, _)| category)
            );
            assert!(!health.warning_capability);
            assert_eq!(health.known_loss_events, 0);
        }
        Ok(())
    }

    #[test]
    fn terminal_journal_refusal_reaches_finished_station_with_prefix_intact() -> Result<()> {
        use eew_backend::{
            LinkState, live_station::view::REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED,
        };
        use eew_core::ManualClock;

        let root = tempfile::tempdir()?;
        let run = authority();
        let clock = Arc::new(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_700_000_000_000_000_000)?),
            MonotonicTimestamp::from_nanos(10),
        ));
        let (mut publisher, mut service) = journal_status_fixture("terminal", clock.clone())?;
        let directory = root.path().join("regional.journal");
        let (journal, done) = journal_segments::start(
            &directory,
            0,
            8 * 1024,
            journal_segments::Encoding::Gzip,
            None,
            run.clone(),
            None,
        )?;
        let terminal_path = directory.join("finalization.jsonl");
        let existing_terminal = b"authored immutable name collision";
        fs::write(&terminal_path, existing_terminal)?;
        let original = json!({"record_type":"authored_header"});
        assert!(journal.try_emit(original.clone()));

        publisher.station(None, &[], None, None, true, clock.now()?);
        assert!(service.poll_development_live_station()?.is_some());
        let before = journal_status_monitor_health(&mut service)?;
        assert!(before.finished);
        assert_eq!(before.transport_link, LinkState::Lost);
        assert!(before.failure_category.is_none());
        assert!(run.failure().is_none());

        let terminal_admitted = journal.seal(json!({"record_type":"finalization"}));
        assert!(terminal_admitted);
        drop(journal);
        let result = done.blocking_recv()?;
        assert_eq!(
            run.failure().as_deref(),
            Some("regional segmented journal terminal write failed")
        );
        assert!(result.failure.is_some());
        assert_eq!(result.lines_written, 1);
        let journal_state = serde_json::to_value(&result)?;
        let segments = &journal_state["segments"];
        assert_eq!(segments["confirmed_event_count"], 1);
        assert_eq!(segments["discarded_queued_events"], 0);
        assert_eq!(segments["terminal_confirmed"], false);
        assert_eq!(segments["suffix_outcome_unknown"], true);
        let receipt = &segments["completed_segments"][0];
        let segment = fs::read(directory.join(receipt["file"].as_str().context("segment name")?))?;
        assert_eq!(receipt["file_sha256"], hash(&segment));
        let mut decoded = String::new();
        std::io::Read::read_to_string(
            &mut flate2::read::MultiGzDecoder::new(segment.as_slice()),
            &mut decoded,
        )?;
        let original_line = decoded.lines().next().context("confirmed journal row")?;
        assert_eq!(serde_json::from_str::<Value>(original_line)?, original);
        assert_eq!(fs::read(terminal_path)?.as_slice(), existing_terminal);

        assert_eq!(journal_status_monitor_health(&mut service)?, before);
        publish_final_journal_failure(
            vec![publisher],
            terminal_admitted,
            Some(&result),
            &run,
            clock.as_ref(),
        );
        assert!(service.poll_development_live_station()?.is_some());
        let mut expected = before;
        expected.failure_category = Some(REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED.to_owned());
        assert_eq!(journal_status_monitor_health(&mut service)?, expected);
        Ok(())
    }

    #[test]
    fn journal_pressure_is_explicit_and_sealing_releases_retained_sender() -> Result<()> {
        let failed = authority();
        let (sender, _receiver) = synchronous::sync_channel(1);
        let journal = Journal {
            sender,
            sealed: Arc::new(AtomicBool::new(false)),
            authority: failed.clone(),
            terminal: None,
        };
        journal.emit(json!({"ordinal":1}));
        journal.emit(json!({"ordinal":2}));
        assert!(failed.failure().is_some());
        assert!(*failed.stop.borrow());

        let root = tempfile::TempDir::new()?;
        let healthy = authority();
        let path = root.path().join("journal.jsonl");
        let (journal, writer) = start_journal(&path, 0, MAX_JOURNAL_BYTES, healthy.clone(), None)?;
        let retained_sender = journal.clone();
        journal.emit(json!({"record_type":"finalization"}));
        journal.sealed.store(true, Ordering::Release);
        let summary = writer
            .blocking_recv()
            .context("journal completion unavailable")?;
        assert_eq!(summary.lines_written, 1);
        assert!(summary.failure.is_none());
        assert!(healthy.failure().is_none());
        retained_sender.emit(json!({"record_type":"late_output"}));
        assert!(healthy.failure().is_some());
        assert_eq!(fs::read_to_string(path)?.lines().count(), 1);
        Ok(())
    }

    #[test]
    fn loopback_endpoint_detection_distinguishes_local_fixtures_from_remote_hosts() -> Result<()> {
        let root = tempfile::TempDir::new()?;
        let write_case = |name: &str, host: &str| -> Result<std::path::PathBuf> {
            let profile_path = root.path().join(format!("{name}.toml"));
            fs::write(
                &profile_path,
                format!("[provider.seedlink]\nhost = \"{host}\"\n"),
            )?;
            let descriptor_path = root.path().join(format!("{name}.json"));
            fs::write(
                &descriptor_path,
                serde_json::to_vec(&json!({
                    "schema_version": DEVELOPMENT_REGIONAL_SCHEMA,
                    "format": "mini_seed3",
                    "connections": [{
                        "id": "conn",
                        "profiles": [{"path": profile_path, "sha256": "0".repeat(64)}]
                    }],
                    "stations": [],
                    "metadata": [],
                    "metadata_rights_reference": "test",
                    "station_queue_capacity": 8
                }))?,
            )?;
            Ok(descriptor_path)
        };
        assert!(descriptor_uses_only_loopback_endpoints(&write_case(
            "ipv4",
            "127.0.0.1"
        )?));
        assert!(descriptor_uses_only_loopback_endpoints(&write_case(
            "ipv6", "::1"
        )?));
        assert!(descriptor_uses_only_loopback_endpoints(&write_case(
            "localhost",
            "localhost"
        )?));
        assert!(!descriptor_uses_only_loopback_endpoints(&write_case(
            "earthscope",
            "rtserve.earthscope.org"
        )?));
        Ok(())
    }
}
