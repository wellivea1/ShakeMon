//! Mutable engineering checkpoints over an exact durable journal prefix.
//! Raw evidence and journal bytes are never rewritten by this module.

use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use eew_capture::{
    CaptureError, CaptureReceiptReference, CaptureStorage, CaptureStorageIdentity,
    CaptureStorageMonitor, CaptureStorageSnapshot,
};
use eew_core::ClockReading;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    Authority, JournalSummary, MAX_JOURNAL_BYTES, MAX_JOURNAL_LINE_BYTES, MAX_RESULT_BYTES,
    RegionalConfig, hash, journal_segments,
};

pub(super) const SCHEMA: &str = "eew.development-regional.checkpoint/1";
pub(super) const EPOCH_SCHEMA: &str = "eew.development-regional.checkpoint/4";
pub(super) const COMPACT_EPOCH_SCHEMA: &str = "eew.development-regional.checkpoint/5";
pub(super) const SCOPED_EPOCH_SCHEMA: &str = "eew.development-regional.checkpoint/6";
pub(super) const GRANT_JOURNAL_SCHEMA: &str = "eew.development-regional/6";
pub(super) const GZIP_SEGMENTED_SCHEMA: &str = "eew.development-regional.checkpoint/3";
pub(super) const SEGMENTED_SCHEMA: &str = "eew.development-regional.checkpoint/2";
pub(super) const INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
const OWNER_FILE: &str = "regional-owner.lock";

pub(super) fn acquire_owner(root: &Path, create: bool) -> Result<Arc<File>> {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    if create {
        options.create_new(true);
    }
    let file = options
        .open(root.join(OWNER_FILE))
        .context("regional checkpoint owner file")?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() == 0,
        "regional checkpoint owner must be an empty regular file"
    );
    file.try_lock()
        .context("regional checkpoint producer is still active")?;
    Ok(Arc::new(file))
}

/// An asynchronous raw or diagnostic write retains the authority's leases even
/// if its awaiting controller is cancelled or reports an unknown drain outcome.
pub(super) struct OwnedStorage {
    inner: Box<dyn MonitoredStorage>,
    _authority: Arc<Authority>,
}

trait MonitoredStorage: CaptureStorage + CaptureStorageMonitor {}
impl<S: CaptureStorage + CaptureStorageMonitor> MonitoredStorage for S {}

impl OwnedStorage {
    pub fn new(
        inner: impl CaptureStorage + CaptureStorageMonitor + 'static,
        authority: Arc<Authority>,
    ) -> Self {
        Self {
            inner: Box::new(inner),
            _authority: authority,
        }
    }
}

impl CaptureStorage for OwnedStorage {
    fn storage_identity(&self) -> Option<CaptureStorageIdentity> {
        self.inner.storage_identity()
    }
    fn write_immutable(&self, name: &str, bytes: &[u8]) -> Result<(), CaptureError> {
        self.inner.write_immutable(name, bytes)
    }
    fn read(&self, name: &str) -> Result<Vec<u8>, CaptureError> {
        self.inner.read(name)
    }
    fn read_optional(&self, name: &str) -> Result<Option<Vec<u8>>, CaptureError> {
        self.inner.read_optional(name)
    }
    fn list_file_names(&self) -> Result<Vec<String>, CaptureError> {
        self.inner.list_file_names()
    }
}

impl CaptureStorageMonitor for OwnedStorage {
    fn snapshot(&self) -> Result<CaptureStorageSnapshot, CaptureError> {
        self.inner.snapshot()
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Prefix {
    pub bytes_written: usize,
    pub lines_written: u64,
    pub sha256: String,
}

pub(super) type GrantRoots = BTreeMap<String, Vec<PathBuf>>;
type GrantAuthorizations = BTreeMap<(String, usize), eew_protocol::Sha256Hex>;

pub(super) struct VerifiedPrefix {
    pub captures: BTreeMap<(String, String), (usize, CaptureReceiptReference)>,
    pub grant_roots: Option<GrantRoots>,
    pub grant_starts: BTreeMap<String, Vec<ClockReading>>,
    pub grant_authorizations: GrantAuthorizations,
    pub owner: Arc<File>,
}

pub(super) fn verify_prefix(
    root: &Path,
    snapshot: &Value,
    verified: &dyn Fn(),
) -> Result<VerifiedPrefix> {
    let owner = acquire_owner(root, false)?;
    let grant_roots: Option<GrantRoots> = snapshot
        .get("capture_grant_roots")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?;
    if let Some(roots) = &grant_roots {
        let total: usize = roots.values().map(Vec::len).sum();
        let distinct: std::collections::BTreeSet<_> = roots.values().flatten().collect();
        ensure!(
            (1..=super::MAX_CONNECTIONS).contains(&roots.len())
                && total <= super::MAX_PROFILES
                && distinct.len() == total
                && roots.values().flatten().all(|root| root.is_absolute())
                && roots.iter().all(|(connection, grants)| {
                    grants.first().is_some_and(|root| {
                        snapshot["capture_roots"][connection]
                            .as_str()
                            .is_some_and(|stored| Path::new(stored) == root)
                    })
                }),
            "checkpoint capture grant root registration differs"
        );
    }
    let mut observed = ObservedPrefix {
        grant_roots: grant_roots.as_ref(),
        ..ObservedPrefix::default()
    };
    let mut observe = |event: Value, layout: Option<&Value>| -> Result<()> {
        observed.observe(event, snapshot, layout)?;
        verified();
        Ok(())
    };
    if matches!(
        snapshot["schema_version"].as_str(),
        Some(EPOCH_SCHEMA | COMPACT_EPOCH_SCHEMA | SCOPED_EPOCH_SCHEMA)
    ) {
        let encoding = match snapshot["schema_version"].as_str() {
            Some(COMPACT_EPOCH_SCHEMA) => journal_segments::Encoding::GzipCompact,
            Some(SCOPED_EPOCH_SCHEMA) => journal_segments::Encoding::GzipCompactEpoch,
            _ => journal_segments::Encoding::Gzip,
        };
        let prefix: journal_segments::EpochPrefix =
            serde_json::from_value(snapshot["confirmed_journal_segments"].clone())
                .context("checkpoint journal epoch index")?;
        let layout = prefix.layout(encoding);
        prefix.verify(root, encoding, |event| observe(event, Some(&layout)))?;
    } else if matches!(
        snapshot["schema_version"].as_str(),
        Some(SEGMENTED_SCHEMA | GZIP_SEGMENTED_SCHEMA)
    ) {
        let encoding = if snapshot["schema_version"] == GZIP_SEGMENTED_SCHEMA {
            journal_segments::Encoding::Gzip
        } else {
            journal_segments::Encoding::Jsonl
        };
        let prefix: journal_segments::Prefix =
            serde_json::from_value(snapshot["confirmed_journal_segments"].clone())
                .context("checkpoint segmented journal index")?;
        let layout = encoding.selection("regional.journal", prefix.data_segment_bytes);
        prefix.verify(root, encoding, |event| observe(event, Some(&layout)))?;
    } else {
        let prefix: Prefix = serde_json::from_value(snapshot["confirmed_journal_prefix"].clone())?;
        read_flat(root, &prefix, false, |event| observe(event, None))?;
    }
    ensure!(
        json!(observed.stations.values().collect::<Vec<_>>()) == snapshot["stations"],
        "checkpoint station snapshot differs from confirmed journal prefix"
    );
    Ok(VerifiedPrefix {
        captures: observed.captures,
        grant_starts: observed.grant_starts,
        grant_authorizations: observed.grant_authorizations,
        grant_roots,
        owner,
    })
}

pub(super) fn read_event_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> Result<usize> {
    line.clear();
    let amount = reader
        .take((MAX_JOURNAL_LINE_BYTES + 1) as u64)
        .read_until(b'\n', line)?;
    ensure!(
        amount == 0 || (amount <= MAX_JOURNAL_LINE_BYTES && line.last() == Some(&b'\n')),
        "checkpoint journal prefix line is incomplete or oversized"
    );
    Ok(amount)
}

pub(super) fn read_closed_journal(
    root: &Path,
    result: &Value,
    config: &RegionalConfig,
    mut observe: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let journal: JournalSummary = serde_json::from_value(result["journal"].clone())?;
    if let Some(layout) = result.get("segmented_journal") {
        let bytes = serde_json::from_value(layout["data_segment_bytes"].clone())?;
        ensure!(
            *layout
                == config
                    .verified_journal_encoding
                    .primary_selection(bytes, config.verified_journal_maximum_epochs),
            "closed regional journal layout differs"
        );
        let terminal = journal_segments::read_closed(
            &journal_segments::directory(&root.join("regional.jsonl")),
            &journal,
            bytes,
            config.verified_journal_encoding,
            config.verified_journal_maximum_epochs,
            &mut observe,
        )?;
        observe(terminal)?;
    } else {
        let prefix = Prefix {
            lines_written: journal.lines_written,
            bytes_written: journal.bytes_written,
            sha256: journal
                .sha256
                .context("missing closed regional journal digest")?,
        };
        read_flat(root, &prefix, true, observe)?;
    }
    Ok(())
}

pub(super) fn read_flat(
    root: &Path,
    prefix: &Prefix,
    closed: bool,
    mut observe: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    ensure!(
        prefix.bytes_written > 0 && prefix.bytes_written <= MAX_JOURNAL_BYTES,
        "checkpoint journal prefix byte bound"
    );
    eew_protocol::Sha256Hex::parse(&prefix.sha256).map_err(anyhow::Error::msg)?;
    let file = File::open(root.join("regional.jsonl"))?;
    ensure!(
        if closed {
            file.metadata()?.len() == prefix.bytes_written as u64
        } else {
            file.metadata()?.len() >= prefix.bytes_written as u64
        },
        "regional journal byte bound differs"
    );
    let mut reader = BufReader::new((&file).take(prefix.bytes_written as u64));
    let mut digest = Sha256::new();
    let mut bytes = 0_usize;
    let mut lines = 0;
    let mut line = Vec::new();
    loop {
        let amount = read_event_line(&mut reader, &mut line)?;
        if amount == 0 {
            break;
        }
        digest.update(&line);
        bytes += amount;
        lines += 1;
        observe(serde_json::from_slice(&line)?)?;
    }
    ensure!(
        bytes == prefix.bytes_written
            && lines == prefix.lines_written
            && (!closed || file.metadata()?.len() == prefix.bytes_written as u64)
            && format!("{:x}", digest.finalize()) == prefix.sha256,
        "checkpoint journal prefix identity differs"
    );
    Ok(())
}

#[derive(Default)]
struct ObservedPrefix<'a> {
    lines: u64,
    stations: BTreeMap<String, Value>,
    captures: BTreeMap<(String, String), (usize, CaptureReceiptReference)>,
    grant_roots: Option<&'a GrantRoots>,
    grant_starts: BTreeMap<String, Vec<ClockReading>>,
    grant_authorizations: GrantAuthorizations,
}

impl ObservedPrefix<'_> {
    fn observe(&mut self, event: Value, snapshot: &Value, layout: Option<&Value>) -> Result<()> {
        if self.lines == 0 {
            let schema = if self.grant_roots.is_some() {
                GRANT_JOURNAL_SCHEMA
            } else {
                "eew.development-regional/5"
            };
            ensure!(
                event["record_type"] == "header"
                    && event["schema_version"] == schema
                    && event["descriptor_sha256"] == snapshot["descriptor_sha256"]
                    && event.get("inherited_standby_witnesses")
                        == snapshot.get("inherited_standby_witnesses")
                    && event.get("capture_grant_roots") == snapshot.get("capture_grant_roots")
                    && layout.is_none_or(|layout| event.get("segmented_journal") == Some(layout)),
                "checkpoint journal header differs"
            );
            if let Some(roots) = self.grant_roots {
                let start: ClockReading = serde_json::from_value(event["started_at"].clone())?;
                self.grant_starts = roots
                    .keys()
                    .map(|connection| (connection.clone(), vec![start]))
                    .collect();
            }
        }
        self.lines += 1;
        if event["record_type"] == "capture_grant_boundary" {
            let connection = event["connection"]
                .as_str()
                .context("checkpoint grant boundary connection")?;
            let starts = self
                .grant_starts
                .get_mut(connection)
                .context("unknown checkpoint grant boundary connection")?;
            let roots = self
                .grant_roots
                .and_then(|roots| roots.get(connection))
                .context("checkpoint grant boundary registration")?;
            let cut: ClockReading = serde_json::from_value(event["observed_at"].clone())?;
            ensure!(
                starts.len() < roots.len()
                    && event["previous_grant"] == starts.len() - 1
                    && event["successor_grant"] == starts.len()
                    && event["sample_loss"] == "unknown"
                    && event["station_queue_drained"] == true
                    && starts
                        .last()
                        .is_some_and(|start| start.monotonic <= cut.monotonic),
                "invalid checkpoint capture grant boundary"
            );
            starts.push(cut);
        }
        if let Some(digest) = super::capture_grants::admission_digest(&event)? {
            let connection = event["connection"]
                .as_str()
                .context("checkpoint signed capture grant connection")?;
            let starts = self
                .grant_starts
                .get(connection)
                .context("unknown checkpoint signed capture grant connection")?;
            let ordinal = starts.len() - 1;
            let observed: ClockReading = serde_json::from_value(event["observed_at"].clone())?;
            ensure!(
                ordinal > 0
                    && event["successor_grant"] == ordinal
                    && starts[ordinal].monotonic <= observed.monotonic
                    && self
                        .grant_authorizations
                        .insert((connection.to_owned(), ordinal), digest)
                        .is_none(),
                "invalid checkpoint signed capture grant admission"
            );
        }
        if let Some(station) = event.get("checkpoint_station") {
            let key = format!(
                "{}_{}",
                station["network"]
                    .as_str()
                    .context("checkpoint prefix network")?,
                station["station"]
                    .as_str()
                    .context("checkpoint prefix station")?
            );
            ensure!(
                self.stations.contains_key(&key) || self.stations.len() < 64,
                "checkpoint prefix station bound"
            );
            self.stations.insert(key, station.clone());
        }
        if event["record_type"] == "capture_event"
            && matches!(
                event["capture_event"]["event"].as_str(),
                Some("captured" | "captured_unrouted")
            )
        {
            let connection = event["connection"]
                .as_str()
                .context("checkpoint capture connection")?;
            let receipt: CaptureReceiptReference =
                serde_json::from_value(event["capture_event"]["capture"].clone())?;
            receipt.clone().into_capture_receipt()?;
            let ordinal = if self.grant_roots.is_some() {
                self.grant_starts
                    .get(connection)
                    .context("unregistered checkpoint capture connection")?
                    .len()
                    - 1
            } else {
                0
            };
            ensure!(
                self.captures.len() < 8 * 4096,
                "checkpoint confirmed capture bound"
            );
            ensure!(
                self.captures
                    .insert(
                        (connection.to_owned(), receipt.record_id.clone()),
                        (ordinal, receipt)
                    )
                    .is_none(),
                "duplicate checkpoint confirmed capture"
            );
        }
        Ok(())
    }
}

pub(super) struct Writer {
    path: PathBuf,
    template: Value,
    stations: BTreeMap<String, Value>,
    expected_stations: usize,
    previous: Option<String>,
    sequence: u64,
    dirty: bool,
}

impl Writer {
    pub fn new(path: PathBuf, template: Value, expected_stations: usize) -> Self {
        Self {
            path,
            template,
            stations: BTreeMap::new(),
            expected_stations,
            previous: None,
            sequence: 0,
            dirty: false,
        }
    }

    pub fn observe(&mut self, event: &Value) -> Result<()> {
        if let Some(station) = event.get("checkpoint_station") {
            let network = station["network"]
                .as_str()
                .context("checkpoint station network")?;
            let code = station["station"]
                .as_str()
                .context("checkpoint station code")?;
            let key = format!("{network}_{code}");
            ensure!(
                self.stations.contains_key(&key) || self.stations.len() < self.expected_stations,
                "checkpoint station capacity"
            );
            self.stations.insert(key, station.clone());
            self.dirty = true;
        }
        Ok(())
    }

    /// The timer must not publish a partial initial roster. The explicit barrier
    /// still validates completeness and fails if any configured station is absent.
    pub fn ready_for_periodic_publish(&self) -> bool {
        self.dirty && self.stations.len() == self.expected_stations
    }

    pub fn publish(&mut self, prefix: Prefix) -> Result<()> {
        self.publish_snapshot(SCHEMA, "confirmed_journal_prefix", json!(prefix), None)
    }

    pub fn publish_segments(
        &mut self,
        schema: &str,
        prefix: Value,
        minimum_remaining: u64,
    ) -> Result<()> {
        self.publish_snapshot(
            schema,
            "confirmed_journal_segments",
            prefix,
            Some(minimum_remaining),
        )
    }

    fn publish_snapshot(
        &mut self,
        schema: &str,
        prefix_field: &str,
        prefix: Value,
        minimum_remaining: Option<u64>,
    ) -> Result<()> {
        ensure!(
            self.stations.len() == self.expected_stations,
            "checkpoint station initialization incomplete"
        );
        let mut snapshot = self.template.clone();
        snapshot["schema_version"] = json!(schema);
        snapshot["state"] = json!("confirmed_native_progress");
        snapshot["sequence"] = json!(
            self.sequence
                .checked_add(1)
                .context("checkpoint sequence exhausted")?
        );
        snapshot[prefix_field] = prefix;
        snapshot["stations"] = json!(self.stations.values().collect::<Vec<_>>());
        snapshot["warning_capability"] = json!(false);
        snapshot["qualification"] = json!(
            "producer-reported finalized native frontiers in a synced journal prefix; raw objects verified only at recovery; pending and unconfirmed captured input remains outcome-unknown; no exact replay, old clock, signal history, provider resume or power-loss qualification"
        );
        let bytes = serde_json::to_vec(&snapshot)?;
        ensure!(bytes.len() <= MAX_RESULT_BYTES, "checkpoint byte bound");
        let parent = self.path.parent().context("checkpoint parent")?;
        if let Some(minimum_remaining) = minimum_remaining {
            ensure!(
                fs4::available_space(parent)?
                    >= minimum_remaining.saturating_add(bytes.len() as u64),
                "checkpoint segmented journal storage pressure"
            );
        }
        let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        if let Some(previous) = &self.previous {
            replace_checkpoint(temporary, &self.path, previous)?;
        } else {
            ensure!(!self.path.try_exists()?, "checkpoint already exists");
            temporary.persist_noclobber(&self.path)?;
        }
        self.previous = Some(hash(&bytes));
        self.sequence += 1;
        self.dirty = false;
        Ok(())
    }
}

fn replace_checkpoint(
    mut temporary: tempfile::NamedTempFile,
    path: &Path,
    previous: &str,
) -> Result<()> {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        ensure!(
            hash(&super::read_bounded(path, MAX_RESULT_BYTES)?) == previous,
            "checkpoint changed outside its owner"
        );
        match temporary.persist(path) {
            Ok(_) => return Ok(()),
            // Windows may reject even a delete-sharing reader during atomic replacement.
            Err(error)
                if cfg!(windows)
                    && matches!(error.error.raw_os_error(), Some(5 | 32))
                    && Instant::now() < deadline =>
            {
                temporary = error.file;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error).context("replace the current regional checkpoint"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_capture::FilesystemCaptureStorage;
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    #[cfg(windows)]
    #[test]
    fn checkpoint_can_advance_while_a_windows_reader_closes_the_previous_cut() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("checkpoint.json");
        let mut writer = Writer::new(path.clone(), json!({}), 1);
        writer.observe(&json!({"checkpoint_station":{"network":"XF","station":"A"}}))?;
        let prefix = || Prefix {
            bytes_written: 1,
            lines_written: 1,
            sha256: "0".repeat(64),
        };
        writer.publish(prefix())?;
        let reader = File::open(&path)?;
        let close = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(60));
            drop(reader);
        });

        let result = writer.publish(prefix());
        close.join().expect("checkpoint reader panicked");
        result?;
        let updated: Value = serde_json::from_reader(File::open(path)?)?;
        assert_eq!(updated["sequence"], 2);
        Ok(())
    }

    #[test]
    fn timed_out_storage_work_keeps_its_lease_without_blocking_runtime_shutdown() -> Result<()> {
        let root = tempfile::TempDir::new()?;
        let lease = acquire_owner(root.path(), true)?;
        let (stop, _) = tokio::sync::watch::channel(false);
        let authority = Arc::new(Authority {
            failure: Mutex::new(None),
            stop,
            leases: Mutex::new(vec![lease]),
        });
        let inner = FilesystemCaptureStorage::new(root.path().join("raw"))?;
        let original_identity = inner.storage_identity();
        let storage = Arc::new(OwnedStorage::new(inner, authority.clone()));
        assert_eq!(storage.storage_identity(), original_identity);
        drop(authority);
        let (entered, ready) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (finished, written) = mpsc::channel();
        let (closed, returned) = mpsc::channel();
        let runtime_owner = std::thread::spawn(move || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()?;
            let outcome = runtime.block_on(super::super::observe_owned_io(
                "authored storage write",
                Duration::from_millis(20),
                move || {
                    entered.send(())?;
                    released.recv()?;
                    storage.write_immutable("late-object.json", b"retained original job")?;
                    drop(storage);
                    finished.send(())?;
                    Ok(())
                },
            ));
            drop(runtime);
            closed.send(outcome)?;
            Ok(())
        });
        ready.recv_timeout(Duration::from_secs(2))?;
        let outcome = returned.recv_timeout(Duration::from_secs(2));
        let owned = acquire_owner(root.path(), false).is_err();
        release.send(())?;
        runtime_owner
            .join()
            .map_err(|_| anyhow::anyhow!("runtime owner panicked"))??;
        let error = outcome
            .context("runtime shutdown waited for a timed-out storage worker")?
            .expect_err("a blocked storage write cannot be confirmed");
        assert_eq!(
            error.to_string(),
            "authored storage write deadline expired; outcome unknown"
        );
        assert!(
            owned,
            "a late storage job released ownership before its actual completion"
        );
        written.recv_timeout(Duration::from_secs(2))?;
        acquire_owner(root.path(), false)?;
        assert_eq!(
            std::fs::read(root.path().join("raw").join("late-object.json"))?,
            b"retained original job"
        );
        Ok(())
    }

    #[test]
    fn explicit_confirmation_still_refuses_an_incomplete_roster() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("checkpoint.json");
        let mut writer = Writer::new(path.clone(), json!({}), 2);
        writer.observe(&json!({"checkpoint_station":{"network":"XF","station":"A"}}))?;
        assert!(!writer.ready_for_periodic_publish());
        let result = writer.publish(Prefix {
            bytes_written: 1,
            lines_written: 1,
            sha256: "0".repeat(64),
        });
        assert!(
            result
                .expect_err("incomplete explicit barrier")
                .to_string()
                .contains("station initialization incomplete")
        );
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn mutable_checkpoint_replacement_refuses_foreign_changes() -> Result<()> {
        let root = tempfile::TempDir::new()?;
        let path = root.path().join("checkpoint.json");
        let mut writer = Writer::new(path.clone(), json!({}), 1);
        writer.observe(&json!({"checkpoint_station":{"network":"XF","station":"A"}}))?;
        let prefix = Prefix {
            bytes_written: 1,
            lines_written: 1,
            sha256: "0".repeat(64),
        };
        writer.publish(prefix.clone())?;
        let original = std::fs::read(&path)?;
        writer.publish(prefix.clone())?;
        assert_ne!(std::fs::read(&path)?, original);
        std::fs::write(&path, b"authored foreign change")?;
        let error = writer
            .publish(prefix)
            .expect_err("foreign working state must not be overwritten");
        assert!(error.to_string().contains("changed outside its owner"));
        assert_eq!(std::fs::read(path)?, b"authored foreign change");
        Ok(())
    }
}
