//! Immutable diagnostic segments within the existing finite run byte ceiling.

mod compact;
mod encoding;
mod epochs;
pub(super) use encoding::Encoding;
use encoding::{
    DecodedEvents, EventDigest, HashingReader, MAX_DECODED_EVENT_BYTES, MAX_RESTORED_EVENT_BYTES,
};
pub(super) use epochs::{EpochPrefix, validate_epochs};

use std::{
    fs::{self, File},
    io::{BufRead, Read},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use eew_capture::ImmutableObjectWriter;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use super::{
    Authority, JOURNAL_QUEUE_CAPACITY, Journal, JournalPressure, JournalSummary, JournalWork,
    MAX_JOURNAL_BYTES, MAX_JOURNAL_LINE_BYTES, checkpoint, observe_event_queue_age,
    spawn_journal_writer,
};

pub(super) const SCHEMA: &str = "eew.development-regional.journal-segment/1";
const MIN_SEGMENT_BYTES: usize = 8 * 1024;
const MAX_FOOTER_BYTES: usize = 1024;
const MAX_DATA_SEGMENTS: usize = 63;
const TERMINAL_FILE: &str = "finalization.jsonl";
// The terminal event has the existing line bound and a reserved slot, separate
// from the bounded data queue and the data file count.
const TERMINAL_RESERVE_BYTES: usize = MAX_JOURNAL_LINE_BYTES;
const MAX_DATA_BYTES: usize = MAX_JOURNAL_BYTES - TERMINAL_RESERVE_BYTES;
// A free-space query can take milliseconds on Windows, longer than the rest of
// an append. Each reading is reused for this long, less the bytes written since.
// Other writers on the volume are seen at the next query; a refusal is decided
// only on a fresh reading.
const FREE_SPACE_REFRESH: Duration = Duration::from_secs(1);

pub(super) fn validate(segment_bytes: usize) -> Result<()> {
    ensure!(
        (MIN_SEGMENT_BYTES..=MAX_DATA_BYTES).contains(&segment_bytes),
        "regional journal segment bytes outside {MIN_SEGMENT_BYTES}..={MAX_DATA_BYTES}"
    );
    Ok(())
}

pub(super) fn directory(legacy_path: &Path) -> PathBuf {
    legacy_path.with_extension("journal")
}

pub(super) fn selection(directory: &str, segment_bytes: usize) -> Value {
    Encoding::Jsonl.selection(directory, segment_bytes)
}

#[derive(Deserialize, Serialize)]
pub(super) struct Summary {
    completed_segments: Vec<Receipt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    completed_epochs: Option<Vec<epochs::ManifestRef>>,
    confirmed_event_count: u64,
    confirmed_bytes: usize,
    discarded_queued_events: u64,
    terminal_confirmed: bool,
    suffix_outcome_unknown: bool,
}

impl Summary {
    pub(super) const fn terminal_confirmed(&self) -> bool {
        self.terminal_confirmed
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    ordinal: usize,
    file: String,
    first_event_ordinal: u64,
    event_count: u64,
    event_bytes: usize,
    event_bytes_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    decoded_events: Option<DecodedEvents>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restored_events: Option<DecodedEvents>,
    file_bytes: usize,
    file_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Prefix {
    pub data_segment_bytes: usize,
    segments: Vec<Receipt>,
}

impl Prefix {
    pub fn verify(
        &self,
        root: &Path,
        encoding: Encoding,
        mut observe: impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        let directory = directory(&root.join("regional.jsonl"));
        Progress::default().verify(
            &self.segments,
            &directory,
            self.data_segment_bytes,
            encoding,
            &mut observe,
        )
    }
}

/// Read the closed data segments and return their separately sealed final row.
pub(super) fn read_closed(
    directory: &Path,
    journal: &JournalSummary,
    segment_bytes: usize,
    encoding: Encoding,
    maximum_epochs: Option<u8>,
    observe: impl FnMut(Value) -> Result<()>,
) -> Result<Value> {
    read_closed_pinned(
        directory,
        journal,
        segment_bytes,
        encoding,
        maximum_epochs,
        None,
        observe,
    )
}

/// Verify a supplied terminal byte identity before returning the original row.
pub(super) fn read_closed_pinned(
    directory: &Path,
    journal: &JournalSummary,
    segment_bytes: usize,
    encoding: Encoding,
    maximum_epochs: Option<u8>,
    terminal_sha256: Option<eew_domain::ContentHash>,
    mut observe: impl FnMut(Value) -> Result<()>,
) -> Result<Value> {
    let summary = journal
        .segments
        .as_ref()
        .context("missing derived journal receipts")?;
    ensure!(
        journal.failure.is_none()
            && journal.bytes_written <= encoding.total_byte_limit(maximum_epochs)
            && summary.terminal_confirmed
            && !summary.suffix_outcome_unknown
            && summary.discarded_queued_events == 0,
        "regional journal lacks complete confirmed custody"
    );
    let (progress, manifest_bytes) = match (maximum_epochs, &summary.completed_epochs) {
        (Some(maximum), Some(manifests)) if encoding.is_gzip() => {
            let progress = epochs::verify_progress(
                directory,
                segment_bytes,
                maximum,
                encoding,
                manifests,
                &summary.completed_segments,
                &mut observe,
            )?;
            (progress, epochs::manifest_bytes(manifests))
        }
        (None, None) => {
            let mut progress = Progress::default();
            progress.verify(
                &summary.completed_segments,
                directory,
                segment_bytes,
                encoding,
                &mut observe,
            )?;
            (progress, 0)
        }
        _ => anyhow::bail!("closed regional journal epoch layout differs"),
    };
    let terminal = crate::recorded_regional::read_bounded(
        &directory.join(TERMINAL_FILE),
        MAX_JOURNAL_LINE_BYTES,
    )?;
    if let Some(expected) = terminal_sha256 {
        ensure!(
            eew_domain::ContentHash::from_bytes(Sha256::digest(&terminal).into()) == expected,
            "regional journal terminal SHA-256 mismatch"
        );
    }
    let row: Value = serde_json::from_slice(&terminal)?;
    let seal = &row["segmented_journal"];
    let layout_matches = if let Some(manifests) = &summary.completed_epochs {
        seal["schema_version"] == encoding.epoch_layout_schema()
            && seal["manifest_bytes"] == manifest_bytes
            && seal["completed_epochs"] == json!(manifests)
    } else {
        seal["schema_version"] == encoding.schema()
    };
    ensure!(
        progress.bytes + terminal.len() == journal.bytes_written
            && journal.bytes_written == summary.confirmed_bytes
            && progress.events == summary.confirmed_event_count
            && progress.events + 1 == journal.lines_written
            && row["record_type"] == "finalization"
            && layout_matches
            && seal["completed_segments"] == progress.ordinal
            && seal["confirmed_data_bytes"] == progress.bytes - manifest_bytes
            && seal["confirmed_event_count"] == progress.events
            && seal["discarded_queued_events"] == 0
            && seal["suffix_outcome_unknown"] == false
            && seal["writer_failure"].is_null()
            && seal["authority_failure_at_seal"].is_null(),
        "regional journal terminal accounting differs"
    );
    Ok(row)
}

#[derive(Default)]
struct Progress {
    ordinal: usize,
    events: u64,
    bytes: usize,
    decoded: usize,
    restored: usize,
    epoch_start_bytes: usize,
}

impl Progress {
    fn begin_epoch(&mut self) {
        self.epoch_start_bytes = self.bytes;
        self.decoded = 0;
        self.restored = 0;
    }

    fn verify(
        &mut self,
        segments: &[Receipt],
        directory: &Path,
        segment_bytes: usize,
        encoding: Encoding,
        observe: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        validate(segment_bytes).context("checkpoint segment configuration")?;
        ensure!(
            (1..=MAX_DATA_SEGMENTS).contains(&segments.len()),
            "checkpoint segment count"
        );
        let mut line = Vec::new();
        for segment in segments {
            let ordinal = self.ordinal;
            ensure!(
                segment.ordinal == ordinal
                    && segment.file == encoding.data_name(ordinal)
                    && segment.first_event_ordinal == self.events
                    && segment.event_count > 0
                    && segment.event_bytes > 0
                    && segment.file_bytes > segment.event_bytes
                    && segment.file_bytes <= segment_bytes
                    && segment.file_bytes - segment.event_bytes <= MAX_FOOTER_BYTES,
                "checkpoint segment sequence or file bounds differ"
            );
            match (encoding.is_gzip(), &segment.decoded_events) {
                (false, None) => {}
                (true, Some(logical)) => {
                    ensure!(
                        logical.bytes > 0
                            && logical.bytes <= MAX_DECODED_EVENT_BYTES - self.decoded,
                        "checkpoint decoded journal byte bound"
                    );
                    self.decoded += logical.bytes;
                }
                _ => anyhow::bail!("checkpoint segment encoding or decoded identity differs"),
            }
            match (encoding.is_compact(), &segment.restored_events) {
                (false, None) => {}
                (true, Some(restored)) => {
                    ensure!(
                        restored.bytes > 0
                            && restored.bytes <= MAX_RESTORED_EVENT_BYTES - self.restored,
                        "checkpoint restored journal byte bound"
                    );
                    self.restored += restored.bytes;
                }
                _ => anyhow::bail!("checkpoint segment encoding or restored identity differs"),
            }
            ensure!(
                segment.file_bytes <= encoding.data_limit() - (self.bytes - self.epoch_start_bytes),
                "checkpoint segment aggregate byte bound"
            );
            self.bytes += segment.file_bytes;
            segment
                .verify(directory, encoding, &mut line, observe)
                .with_context(|| format!("checkpoint segment {ordinal} verification"))?;
            self.events = self
                .events
                .checked_add(segment.event_count)
                .context("checkpoint event count overflow")?;
            self.ordinal += 1;
        }
        Ok(())
    }
}

impl Receipt {
    fn verify(
        &self,
        directory: &Path,
        encoding: Encoding,
        line: &mut Vec<u8>,
        observe: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        let mut file = File::open(directory.join(&self.file))?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() == self.file_bytes as u64,
            "segment file length or kind differs"
        );
        let mut digest = Sha256::new();
        let mut body = (&mut file).take(self.event_bytes as u64);
        {
            let stored = HashingReader::new(&mut body, &mut digest);
            let logical_length = self
                .decoded_events
                .as_ref()
                .map_or(self.event_bytes, |decoded| decoded.bytes);
            let mut reader = encoding.reader(stored).take(logical_length as u64 + 1);
            self.verify_events(&mut reader, line, observe)?;
        }
        ensure!(
            body.limit() == 0
                && format!("{:x}", digest.clone().finalize()) == self.event_bytes_sha256,
            "segment body identity differs"
        );
        let mut stored_seal = Vec::new();
        file.take((MAX_FOOTER_BYTES + 1) as u64)
            .read_to_end(&mut stored_seal)?;
        line.clear();
        encoding
            .reader(stored_seal.as_slice())
            .take((MAX_FOOTER_BYTES + 1) as u64)
            .read_to_end(line)?;
        ensure!(
            *line == self.seal(encoding)?
                && self.event_bytes + stored_seal.len() == self.file_bytes,
            "segment seal differs"
        );
        digest.update(stored_seal);
        ensure!(
            format!("{:x}", digest.finalize()) == self.file_sha256,
            "segment file identity differs"
        );
        Ok(())
    }
    fn verify_events(
        &self,
        reader: &mut impl BufRead,
        line: &mut Vec<u8>,
        observe: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        let mut count = 0_u64;
        let mut logical = self.decoded_events.as_ref().map(|_| EventDigest::default());
        let mut restored = self
            .restored_events
            .as_ref()
            .map(|_| EventDigest::default());
        while checkpoint::read_event_line(reader, line)? > 0 {
            ensure!(count < self.event_count, "segment event count differs");
            if let (Some(expected), Some(actual)) = (&self.decoded_events, &mut logical) {
                ensure!(
                    line.len() <= expected.bytes - actual.bytes,
                    "segment decoded content exceeds receipt"
                );
                actual.update(line);
            }
            let mut event = serde_json::from_slice(line)?;
            if let (Some(expected), Some(actual)) = (&self.restored_events, &mut restored) {
                let remaining = expected.bytes - actual.bytes;
                let reconstruction =
                    compact::restore(&mut event, remaining.min(MAX_JOURNAL_LINE_BYTES))?;
                let original = reconstruction.as_deref().unwrap_or(line);
                ensure!(
                    original.len() <= remaining,
                    "segment restored content exceeds receipt"
                );
                actual.update(original);
            }
            observe(event)?;
            count += 1;
        }
        ensure!(
            count == self.event_count && logical.map(EventDigest::finish) == self.decoded_events,
            "segment count or decoded event identity differs"
        );
        ensure!(
            restored.map(EventDigest::finish) == self.restored_events,
            "segment restored event identity differs"
        );
        Ok(())
    }

    fn seal(&self, encoding: Encoding) -> Result<Vec<u8>> {
        let mut value = json!({
            "record_type": "segment_seal", "schema_version": encoding.schema(),
            "ordinal": self.ordinal, "first_event_ordinal": self.first_event_ordinal,
            "event_count": self.event_count, "event_bytes": self.event_bytes,
            "event_bytes_sha256": self.event_bytes_sha256,
        });
        if let Some(decoded) = &self.decoded_events {
            value["decoded_events"] = json!(decoded);
        }
        if let Some(restored) = &self.restored_events {
            value["restored_events"] = json!(restored);
        }
        let bytes = line(&value)?;
        ensure!(
            bytes.len() <= MAX_FOOTER_BYTES,
            JournalPressure::byte_limit("regional journal segment seal byte capacity")
        );
        Ok(bytes)
    }
}

pub(super) fn start(
    directory: &Path,
    minimum_free_bytes: u64,
    segment_bytes: usize,
    encoding: Encoding,
    maximum_epochs: Option<u8>,
    authority: Arc<Authority>,
    checkpoint: Option<checkpoint::Writer>,
) -> Result<(Journal, oneshot::Receiver<JournalSummary>)> {
    validate(segment_bytes)?;
    if let Some(maximum) = maximum_epochs {
        validate_epochs(maximum)?;
        ensure!(
            encoding.is_gzip() && (checkpoint.is_some() || encoding.has_epoch_budget()),
            "journal epochs require gzip checkpoint storage or scoped epoch budgets"
        );
    }
    ensure!(
        !encoding.is_compact() || maximum_epochs.is_some(),
        "regional compact gzip requires checkpoint epochs"
    );
    fs::create_dir(directory).context("reserve a fresh regional journal directory")?;
    let epochs = maximum_epochs
        .map(|maximum| epochs::Epochs::new(directory, maximum))
        .transpose()?;
    let directory = directory.to_path_buf();
    let (sender, receiver) = mpsc::sync_channel(JOURNAL_QUEUE_CAPACITY);
    let sealed = Arc::new(AtomicBool::new(false));
    let terminal = Arc::new(Mutex::new(None));
    let journal = Journal {
        sender,
        sealed: sealed.clone(),
        authority: authority.clone(),
        terminal: Some(terminal.clone()),
    };
    let writer = spawn_journal_writer(move || {
        Writer {
            directory,
            minimum_free_bytes,
            free_space: FreeSpace::default(),
            segment_bytes,
            encoding,
            epochs,
            decoded_bytes: 0,
            restored_bytes: 0,
            segments: Vec::new(),
            active: None,
            confirmed_bytes: 0,
            confirmed_events: 0,
        }
        .run(receiver, &sealed, &terminal, &authority, checkpoint)
    })?;
    Ok((journal, writer))
}

struct Writer {
    epochs: Option<epochs::Epochs>,
    encoding: Encoding,
    decoded_bytes: usize,
    restored_bytes: usize,
    directory: PathBuf,
    minimum_free_bytes: u64,
    free_space: FreeSpace,
    segment_bytes: usize,
    segments: Vec<Receipt>,
    active: Option<Segment>,
    confirmed_bytes: usize,
    confirmed_events: u64,
}

struct Segment {
    logical: Option<EventDigest>,
    restored: Option<EventDigest>,
    file: ImmutableObjectWriter,
    event_count: u64,
    event_bytes: usize,
    digest: Sha256,
}

impl Writer {
    fn run(
        mut self,
        queue: mpsc::Receiver<JournalWork>,
        sealed: &AtomicBool,
        terminal: &Mutex<Option<Value>>,
        authority: &Authority,
        mut checkpoint: Option<checkpoint::Writer>,
    ) -> JournalSummary {
        let mut failure = None;
        let mut discarded = 0_u64;
        let mut peak_event_queue_age_nanos = None;
        let mut last_checkpoint = Instant::now();
        loop {
            let work = match queue.recv_timeout(Duration::from_millis(100)) {
                Ok(work) => Some(work),
                Err(mpsc::RecvTimeoutError::Timeout) if !sealed.load(Ordering::Acquire) => None,
                Err(_) => break,
            };
            let acknowledge = match work {
                Some(JournalWork::Event { value, queued_at }) => {
                    observe_event_queue_age(&mut peak_event_queue_age_nanos, queued_at);
                    if failure.is_some() {
                        discarded += 1;
                    } else if let Err(error) = self.append(&value).and_then(|()| {
                        checkpoint
                            .as_mut()
                            .map_or(Ok(()), |writer| writer.observe(&value))
                    }) {
                        discarded += 1;
                        authority.fail_journal("regional segmented journal append failed", &error);
                        failure = Some(error.to_string());
                    }
                    None
                }
                Some(JournalWork::Confirm(acknowledge)) => Some(acknowledge),
                None => None,
            };
            if failure.is_some() {
                continue;
            }
            if let Some(writer) = &mut checkpoint
                && (acknowledge.is_some()
                    || (writer.ready_for_periodic_publish()
                        && last_checkpoint.elapsed() >= checkpoint::INTERVAL))
            {
                match self.confirm_checkpoint(writer, authority) {
                    Ok(()) => {
                        last_checkpoint = Instant::now();
                        if let Some(acknowledge) = acknowledge {
                            acknowledge.send(()).unwrap_or(());
                        }
                    }
                    Err(error) => {
                        authority.fail("regional segmented checkpoint failed");
                        failure = Some(error.to_string());
                    }
                }
            } else if acknowledge.is_some() {
                authority.fail("segmented regional journal has no checkpoint writer");
                failure = Some("checkpoint writer unavailable".to_owned());
            }
        }
        if let Err(error) = self.close_segment() {
            authority.fail_journal("regional segmented journal sealing failed", &error);
            failure.get_or_insert_with(|| error.to_string());
        }
        let terminal_confirmed = match terminal.lock().ok().and_then(|mut value| value.take()) {
            Some(mut event) => {
                match self.write_terminal(&mut event, failure.as_deref(), discarded, authority) {
                    Ok(()) => true,
                    Err(error) => {
                        authority.fail_journal(
                            "regional segmented journal terminal write failed",
                            &error,
                        );
                        failure.get_or_insert_with(|| error.to_string());
                        false
                    }
                }
            }
            None => false,
        };
        let suffix_outcome_unknown =
            !terminal_confirmed || failure.is_some() || authority.failure().is_some();
        JournalSummary {
            lines_written: self.confirmed_events + u64::from(terminal_confirmed),
            bytes_written: self.confirmed_bytes,
            peak_event_queue_age_nanos,
            failure,
            sha256: None,
            segments: Some(Summary {
                completed_segments: self.segments,
                completed_epochs: self.epochs.map(|e| e.sealed),
                confirmed_event_count: self.confirmed_events,
                confirmed_bytes: self.confirmed_bytes,
                discarded_queued_events: discarded,
                terminal_confirmed,
                suffix_outcome_unknown,
            }),
        }
    }

    fn confirm_checkpoint(
        &mut self,
        writer: &mut checkpoint::Writer,
        authority: &Authority,
    ) -> Result<()> {
        ensure!(authority.failure().is_none(), "checkpoint authority failed");
        self.close_segment()?;
        let mut prefix = json!({"data_segment_bytes":self.segment_bytes,"segments":self.segments});
        let schema = if let Some(epochs) = &self.epochs {
            prefix["maximum_epochs"] = json!(epochs.maximum);
            prefix["completed_epochs"] = json!(epochs.sealed);
            if self.encoding.is_compact() {
                self.encoding.checkpoint_schema()
            } else {
                checkpoint::EPOCH_SCHEMA
            }
        } else {
            self.encoding.checkpoint_schema()
        };
        // Checkpoint files are written outside this writer's byte accounting.
        self.free_space = FreeSpace::default();
        writer.publish_segments(
            schema,
            prefix,
            self.minimum_free_bytes
                .saturating_add(TERMINAL_RESERVE_BYTES as u64),
        )
    }

    fn append(&mut self, value: &Value) -> Result<()> {
        let original = line(value)?;
        let scoped = self.encoding.has_epoch_budget();
        let compact = if self.encoding.is_compact() {
            if !scoped {
                ensure!(
                    original.len() <= MAX_RESTORED_EVENT_BYTES - self.restored_bytes,
                    JournalPressure::byte_limit("regional journal restored event byte capacity")
                );
            }
            compact::project(value)?.filter(|encoded| encoded.len() < original.len())
        } else {
            None
        };
        let event = compact.as_deref().unwrap_or(&original);
        if self.encoding.is_gzip() && !scoped {
            ensure!(
                event.len() <= MAX_DECODED_EVENT_BYTES - self.decoded_bytes,
                JournalPressure::byte_limit("regional journal decoded event byte capacity")
            );
        }
        let line = self.encoding.encode(event)?;
        ensure!(
            line.len() + MAX_FOOTER_BYTES <= self.segment_bytes,
            JournalPressure::byte_limit("regional journal event cannot fit in a segment")
        );
        if self.active.as_ref().is_some_and(|active| {
            active.event_bytes + line.len() + MAX_FOOTER_BYTES > self.segment_bytes
        }) {
            self.close_segment()?;
        }
        let required = line.len() + MAX_FOOTER_BYTES;
        let active_bytes = self.active.as_ref().map_or(0, |active| active.event_bytes);
        if scoped
            && (event.len() > MAX_DECODED_EVENT_BYTES - self.decoded_bytes
                || original.len() > MAX_RESTORED_EVENT_BYTES - self.restored_bytes
                || required + active_bytes
                    > self.encoding.data_limit() - self.confirmed_bytes_in_scope())
        {
            self.close_segment()?;
            self.roll_epoch(required)?;
        }
        let active_bytes = self.active.as_ref().map_or(0, |active| active.event_bytes);
        ensure!(
            required + active_bytes <= self.encoding.data_limit() - self.confirmed_bytes_in_scope(),
            JournalPressure::byte_limit("regional segmented journal aggregate data byte capacity")
        );
        self.check_space(required + TERMINAL_RESERVE_BYTES)?;
        if self.active.is_none() {
            if self.segments.len() == MAX_DATA_SEGMENTS {
                self.roll_epoch(required)?;
            }
            let ordinal = self.next_ordinal();
            let directory = self
                .epochs
                .as_ref()
                .map_or_else(|| self.directory.clone(), |e| e.current(&self.directory));
            let file = ImmutableObjectWriter::create(directory, &self.encoding.data_name(ordinal))?;
            self.active = Some(Segment {
                logical: self.encoding.is_gzip().then(EventDigest::default),
                restored: self.encoding.is_compact().then(EventDigest::default),
                file,
                event_count: 0,
                event_bytes: 0,
                digest: Sha256::new(),
            });
        }
        let active = self
            .active
            .as_mut()
            .context("regional journal segment disappeared")?;
        self.free_space.consume(line.len());
        if let Err(error) = active.file.write(&line) {
            // The file may contain a partial write and cannot be sealed.
            self.active = None;
            return Err(error.into());
        }
        active.event_count += 1;
        active.event_bytes += line.len();
        active.digest.update(&line);
        if let Some(logical) = &mut active.logical {
            logical.update(event);
            self.decoded_bytes += event.len();
        }
        if let Some(restored) = &mut active.restored {
            restored.update(&original);
            self.restored_bytes += original.len();
        }
        Ok(())
    }

    fn close_segment(&mut self) -> Result<()> {
        let Some(mut segment) = self.active.take() else {
            return Ok(());
        };
        let ordinal = self.next_ordinal();
        let mut receipt = Receipt {
            ordinal,
            file: self.encoding.data_name(ordinal),
            first_event_ordinal: self.confirmed_events,
            event_count: segment.event_count,
            event_bytes: segment.event_bytes,
            event_bytes_sha256: format!("{:x}", segment.digest.clone().finalize()),
            decoded_events: segment.logical.map(EventDigest::finish),
            restored_events: segment.restored.map(EventDigest::finish),
            file_bytes: 0,
            file_sha256: String::new(),
        };
        let raw_seal = receipt.seal(self.encoding)?;
        let seal = self.encoding.encode(&raw_seal)?;
        ensure!(
            seal.len() <= MAX_FOOTER_BYTES,
            JournalPressure::byte_limit("regional journal stored seal byte capacity")
        );
        self.check_space(seal.len() + TERMINAL_RESERVE_BYTES)?;
        self.free_space.consume(seal.len());
        segment.file.write(&seal)?;
        segment.digest.update(&seal);
        segment.file.promote()?;
        receipt.file_bytes = segment.event_bytes + seal.len();
        receipt.file_sha256 = format!("{:x}", segment.digest.finalize());
        self.confirmed_events += receipt.event_count;
        self.confirmed_bytes += receipt.file_bytes;
        self.segments.push(receipt);
        Ok(())
    }

    fn write_terminal(
        &mut self,
        event: &mut Value,
        failure: Option<&str>,
        discarded: u64,
        authority: &Authority,
    ) -> Result<()> {
        let authority_failure = authority.failure();
        let object = event
            .as_object_mut()
            .context("regional journal terminal event is not an object")?;
        object.insert("segmented_journal".to_owned(), json!({
            "schema_version": self.encoding.schema(), "completed_segments": self.segments.len(),
            "confirmed_event_count": self.confirmed_events, "confirmed_data_bytes": self.confirmed_bytes,
            "discarded_queued_events": discarded, "writer_failure": failure,
            "authority_failure_at_seal": authority_failure,
            "suffix_outcome_unknown": failure.is_some() || authority_failure.is_some(),
        }));
        if let Some(epochs) = &self.epochs {
            let state = &mut event["segmented_journal"];
            state["schema_version"] = json!(self.encoding.epoch_layout_schema());
            state["completed_segments"] = json!(self.next_ordinal());
            state["completed_epochs"] = json!(epochs.sealed);
            state["manifest_bytes"] = json!(epochs.bytes());
            state["confirmed_data_bytes"] = json!(self.confirmed_bytes - epochs.bytes());
        }
        let bytes = line(event)?;
        ensure!(
            self.confirmed_bytes + bytes.len()
                <= self
                    .encoding
                    .total_byte_limit(self.epochs.as_ref().map(|epochs| epochs.maximum)),
            JournalPressure::byte_limit(
                "regional journal terminal exceeds aggregate byte capacity"
            )
        );
        self.check_space(bytes.len())?;
        self.free_space.consume(bytes.len());
        let mut terminal = ImmutableObjectWriter::create(&self.directory, TERMINAL_FILE)?;
        terminal.write(&bytes)?;
        terminal.promote()?;
        self.confirmed_bytes += bytes.len();
        Ok(())
    }

    fn next_ordinal(&self) -> usize {
        self.epochs.as_ref().map_or(0, |e| e.sealed_segments) + self.segments.len()
    }

    fn confirmed_bytes_in_scope(&self) -> usize {
        self.confirmed_bytes - self.epochs.as_ref().map_or(0, |e| e.active_start_bytes)
    }

    fn roll_epoch(&mut self, next_event_bytes: usize) -> Result<()> {
        let epochs = self
            .epochs
            .as_ref()
            .context("regional segmented journal file capacity")?;
        ensure!(
            epochs.sealed.len() + 1 < usize::from(epochs.maximum),
            "regional journal epoch capacity"
        );
        let manifest = epochs.manifest(&self.segments, self.encoding)?;
        let scope_bytes = if self.encoding.has_epoch_budget() {
            ensure!(
                next_event_bytes <= self.encoding.data_limit(),
                "regional journal event exceeds epoch data capacity"
            );
            manifest.len()
        } else {
            manifest.len() + next_event_bytes
        };
        ensure!(
            scope_bytes <= MAX_DATA_BYTES - self.confirmed_bytes_in_scope(),
            JournalPressure::byte_limit("regional journal epoch aggregate byte capacity")
        );
        self.check_space(manifest.len() + next_event_bytes + TERMINAL_RESERVE_BYTES)?;
        self.free_space.consume(manifest.len());
        let epochs = self
            .epochs
            .as_mut()
            .context("regional journal epochs absent")?;
        epochs.seal(&self.directory, &manifest, self.segments.len())?;
        self.confirmed_bytes += manifest.len();
        self.segments.clear();
        if self.encoding.has_epoch_budget() {
            epochs.active_start_bytes = self.confirmed_bytes;
            self.decoded_bytes = 0;
            self.restored_bytes = 0;
        }
        fs::create_dir(epochs.current(&self.directory))
            .context("reserve next regional journal epoch")?;
        Ok(())
    }

    fn check_space(&mut self, requested: usize) -> Result<()> {
        let needed = self
            .minimum_free_bytes
            .saturating_add(u64::try_from(requested)?);
        if self.free_space.covers(needed, Instant::now()) {
            return Ok(());
        }
        let available = fs4::available_space(&self.directory)?;
        self.free_space.observe(available, Instant::now());
        ensure!(
            available >= needed,
            JournalPressure::free_space("regional segmented journal storage pressure")
        );
        Ok(())
    }
}

/// The last free-space reading, less the bytes this writer has written since.
#[derive(Default)]
struct FreeSpace {
    observed_at: Option<Instant>,
    remaining: u64,
}

impl FreeSpace {
    fn covers(&self, needed: u64, now: Instant) -> bool {
        self.observed_at
            .is_some_and(|at| now.saturating_duration_since(at) < FREE_SPACE_REFRESH)
            && self.remaining >= needed
    }

    fn observe(&mut self, available: u64, now: Instant) {
        self.observed_at = Some(now);
        self.remaining = available;
    }

    fn consume(&mut self, bytes: usize) {
        self.remaining = self
            .remaining
            .saturating_sub(u64::try_from(bytes).unwrap_or(u64::MAX));
    }
}

fn line(value: &Value) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    ensure!(
        line.len() <= MAX_JOURNAL_LINE_BYTES,
        JournalPressure::byte_limit("regional journal line capacity")
    );
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refused_data_keeps_a_sealed_prefix_and_reserved_failure_record() -> Result<()> {
        let root = tempfile::tempdir()?;
        let directory = root.path().join("rotating");
        let authority = super::super::tests::authority();
        let (journal, done) = start(
            &directory,
            0,
            MIN_SEGMENT_BYTES,
            Encoding::Jsonl,
            None,
            authority.clone(),
            None,
        )?;
        journal.emit(json!({"sequence":1}));
        journal.emit(json!({"oversized":"x".repeat(MIN_SEGMENT_BYTES)}));
        journal.emit(json!({"sequence":3}));
        journal.seal(json!({"record_type":"finalization","warning_capability":false}));
        drop(journal);
        let summary = tokio::time::timeout(Duration::from_secs(3), done).await??;
        let status = summary.segments.context("segmented writer summary")?;
        assert_eq!(status.completed_segments.len(), 1);
        assert_eq!(status.confirmed_event_count, 1);
        assert_eq!(status.discarded_queued_events, 2);
        assert!(status.terminal_confirmed && status.suffix_outcome_unknown);
        let terminal: Value = serde_json::from_slice(&fs::read(directory.join(TERMINAL_FILE))?)?;
        let state = &terminal["segmented_journal"];
        assert_eq!(terminal["record_type"], "finalization");
        assert_eq!(
            state["writer_failure"],
            "regional journal event cannot fit in a segment"
        );
        assert_eq!(
            state["authority_failure_at_seal"],
            "regional segmented journal append failed"
        );
        assert!(summary.bytes_written < MAX_JOURNAL_BYTES);
        Ok(())
    }

    #[tokio::test]
    async fn gzip_members_restore_original_rows_and_account_stored_and_decoded_bytes() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let directory = root.path().join("regional.journal");
        let authority = super::super::tests::authority();
        let (journal, done) = start(
            &directory,
            0,
            MIN_SEGMENT_BYTES,
            Encoding::Gzip,
            None,
            authority,
            None,
        )?;
        let original = vec![
            json!({"index":0,"field":"line one\\nline two","text":"地震".repeat(5000)}),
            json!({"index":1,"zeros":"0".repeat(9000)}),
        ];
        let mut logical = Vec::new();
        for value in &original {
            logical.extend(line(value)?);
            let queued_at = Instant::now()
                .checked_sub(Duration::from_millis(25))
                .context("fixture queue time")?;
            journal
                .sender
                .try_send(JournalWork::Event {
                    value: value.clone(),
                    queued_at,
                })
                .map_err(|_| anyhow::anyhow!("fixture event could not be queued"))?;
        }
        journal.seal(json!({"record_type":"finalization"}));
        drop(journal);
        let summary = tokio::time::timeout(Duration::from_secs(3), done).await??;
        let mut closed_events = Vec::new();
        let terminal = read_closed(
            &directory,
            &summary,
            MIN_SEGMENT_BYTES,
            Encoding::Gzip,
            None,
            |event| {
                closed_events.push(event);
                Ok(())
            },
        )?;
        assert_eq!(closed_events, original);
        assert_eq!(terminal["record_type"], "finalization");
        assert!(summary.peak_event_queue_age_nanos >= Some(25_000_000));
        let segments = summary.segments.context("gzip journal summary")?;
        assert!(segments.terminal_confirmed && !segments.suffix_outcome_unknown);
        assert_eq!(segments.completed_segments.len(), 1);
        let receipt = &segments.completed_segments[0];
        let stored = fs::read(directory.join(&receipt.file))?;
        let mut restored = Vec::new();
        flate2::read::MultiGzDecoder::new(stored.as_slice()).read_to_end(&mut restored)?;
        assert!(restored.starts_with(&logical));
        let footer: Value = serde_json::from_slice(&restored[logical.len()..])?;
        assert_eq!(footer["decoded_events"]["bytes"], logical.len());
        assert_eq!(
            footer["decoded_events"]["sha256"],
            format!("{:x}", Sha256::digest(&logical))
        );
        assert_eq!(
            footer["event_bytes_sha256"],
            format!("{:x}", Sha256::digest(&stored[..receipt.event_bytes]))
        );
        assert_eq!(
            receipt.file_sha256,
            format!("{:x}", Sha256::digest(&stored))
        );
        assert!(receipt.file_bytes <= MIN_SEGMENT_BYTES && logical.len() > MIN_SEGMENT_BYTES);
        assert_eq!(
            summary.bytes_written,
            stored.len() + fs::read(directory.join(TERMINAL_FILE))?.len()
        );
        let prefix = Prefix {
            data_segment_bytes: MIN_SEGMENT_BYTES,
            segments: segments.completed_segments,
        };
        let mut events = Vec::new();
        prefix.verify(root.path(), Encoding::Gzip, |event| {
            events.push(event);
            Ok(())
        })?;
        assert_eq!(events, original);
        assert!(
            prefix
                .verify(root.path(), Encoding::Jsonl, |_| Ok(()))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn compressed_writer_enforces_both_byte_limits_before_creating_a_segment() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut writer = Writer {
            epochs: None,
            encoding: Encoding::Gzip,
            decoded_bytes: MAX_DECODED_EVENT_BYTES,
            restored_bytes: 0,
            directory: root.path().to_path_buf(),
            minimum_free_bytes: 0,
            free_space: FreeSpace::default(),
            segment_bytes: MIN_SEGMENT_BYTES,
            segments: Vec::new(),
            active: None,
            confirmed_bytes: 0,
            confirmed_events: 0,
        };
        let row = json!({"data":"x".repeat(8000)});
        assert!(
            writer
                .append(&row)
                .unwrap_err()
                .to_string()
                .contains("decoded event byte capacity")
        );
        writer.decoded_bytes = 0;
        writer.confirmed_bytes = MAX_DATA_BYTES;
        assert!(
            writer
                .append(&row)
                .unwrap_err()
                .to_string()
                .contains("aggregate data byte capacity")
        );
        assert_eq!(fs::read_dir(root.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn free_space_reading_is_reused_only_while_fresh_and_less_bytes_written() {
        let start = Instant::now();
        let mut space = FreeSpace::default();
        assert!(!space.covers(0, start), "no reading yet");
        space.observe(1_000, start);
        assert!(space.covers(1_000, start));
        space.consume(400);
        assert!(space.covers(600, start));
        assert!(!space.covers(601, start), "written bytes are charged");
        assert!(
            !space.covers(0, start + FREE_SPACE_REFRESH),
            "stale reading"
        );
        space.consume(usize::MAX);
        assert!(!space.covers(1, start));
    }

    #[test]
    fn segmented_writer_queries_free_space_again_before_refusing() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut writer = Writer {
            epochs: None,
            encoding: Encoding::Jsonl,
            decoded_bytes: 0,
            restored_bytes: 0,
            directory: root.path().to_path_buf(),
            minimum_free_bytes: 0,
            free_space: FreeSpace::default(),
            segment_bytes: MIN_SEGMENT_BYTES,
            segments: Vec::new(),
            active: None,
            confirmed_bytes: 0,
            confirmed_events: 0,
        };
        // A reading that is too small but fresh must not refuse by itself.
        writer.free_space.observe(0, Instant::now());
        writer.append(&json!({"sequence":1}))?;
        // The floor is still enforced on a fresh query.
        writer.minimum_free_bytes = u64::MAX;
        writer.free_space = FreeSpace::default();
        assert!(
            writer
                .append(&json!({"sequence":2}))
                .unwrap_err()
                .to_string()
                .contains("storage pressure")
        );
        Ok(())
    }

    #[test]
    fn reserved_terminal_slot_does_not_compete_with_a_full_data_queue() -> Result<()> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let authority = super::super::tests::authority();
        let journal = Journal {
            sender,
            sealed: Arc::default(),
            authority,
            terminal: Some(Arc::new(Mutex::new(None))),
        };
        journal.emit(json!({"sequence":1}));
        journal.emit(json!({"sequence":2}));
        journal.seal(json!({"record_type":"finalization"}));
        assert!(matches!(receiver.try_recv()?, JournalWork::Event { .. }));
        assert!(receiver.try_recv().is_err());
        assert!(journal.authority.failure().is_some());
        let terminal = journal.terminal.as_ref().context("terminal storage")?;
        assert!(
            terminal
                .lock()
                .map_err(|_| anyhow::anyhow!("terminal poisoned"))?
                .is_some()
        );
        Ok(())
    }
}
