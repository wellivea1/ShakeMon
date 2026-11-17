//! Immutable diagnostic segments within the existing finite run byte ceiling.

use std::{
    fs::{self, File},
    io::{BufReader, Read},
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
    Authority, JOURNAL_QUEUE_CAPACITY, Journal, JournalSummary, JournalWork, MAX_JOURNAL_BYTES,
    MAX_JOURNAL_LINE_BYTES, checkpoint, spawn_journal_writer,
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
    json!({
        "schema_version": SCHEMA, "directory": directory, "location": "primary_run_directory",
        "data_segment_bytes": segment_bytes, "maximum_data_segments": MAX_DATA_SEGMENTS,
        "aggregate_byte_limit": MAX_JOURNAL_BYTES, "terminal_file": TERMINAL_FILE,
        "terminal_reserve_bytes": TERMINAL_RESERVE_BYTES,
    })
}

#[derive(Serialize)]
pub(super) struct Summary {
    completed_segments: Vec<Receipt>,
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
    pub fn verify(&self, root: &Path, mut observe: impl FnMut(Value) -> Result<()>) -> Result<()> {
        validate(self.data_segment_bytes).context("checkpoint segment configuration")?;
        ensure!(
            (1..=MAX_DATA_SEGMENTS).contains(&self.segments.len()),
            "checkpoint segment count"
        );
        let directory = directory(&root.join("regional.jsonl"));
        let mut events = 0_u64;
        let mut bytes = 0_usize;
        let mut line = Vec::new();
        for (ordinal, segment) in self.segments.iter().enumerate() {
            ensure!(
                segment.ordinal == ordinal
                    && segment.file == data_name(ordinal)
                    && segment.first_event_ordinal == events
                    && segment.event_count > 0
                    && segment.event_bytes > 0
                    && segment.file_bytes > segment.event_bytes
                    && segment.file_bytes <= self.data_segment_bytes
                    && segment.file_bytes - segment.event_bytes <= MAX_FOOTER_BYTES,
                "checkpoint segment sequence or file bounds differ"
            );
            bytes += segment.file_bytes;
            ensure!(
                bytes <= MAX_DATA_BYTES,
                "checkpoint segment aggregate byte bound"
            );
            segment
                .verify(&directory, &mut line, &mut observe)
                .with_context(|| format!("checkpoint segment {ordinal} verification"))?;
            events += segment.event_count;
        }
        Ok(())
    }
}

impl Receipt {
    fn verify(
        &self,
        directory: &Path,
        line: &mut Vec<u8>,
        observe: &mut impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        let file = File::open(directory.join(&self.file))?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() == self.file_bytes as u64,
            "segment file length or kind differs"
        );
        let mut reader = BufReader::new(file);
        let mut body = (&mut reader).take(self.event_bytes as u64);
        let mut digest = Sha256::new();
        let mut count = 0_u64;
        while checkpoint::read_event_line(&mut body, line)? > 0 {
            digest.update(&line);
            observe(serde_json::from_slice(line)?)?;
            count += 1;
        }
        ensure!(
            count == self.event_count
                && body.limit() == 0
                && format!("{:x}", digest.clone().finalize()) == self.event_bytes_sha256,
            "segment body identity differs"
        );
        line.clear();
        reader
            .take((MAX_FOOTER_BYTES + 1) as u64)
            .read_to_end(line)?;
        ensure!(
            *line
                == seal(
                    self.ordinal,
                    self.first_event_ordinal,
                    self.event_count,
                    self.event_bytes,
                    &self.event_bytes_sha256,
                )?
                && self.event_bytes + line.len() == self.file_bytes,
            "segment seal differs"
        );
        digest.update(line);
        ensure!(
            format!("{:x}", digest.finalize()) == self.file_sha256,
            "segment file identity differs"
        );
        Ok(())
    }
}

pub(super) fn start(
    directory: &Path,
    minimum_free_bytes: u64,
    segment_bytes: usize,
    authority: Arc<Authority>,
    checkpoint: Option<checkpoint::Writer>,
) -> Result<(Journal, oneshot::Receiver<JournalSummary>)> {
    validate(segment_bytes)?;
    fs::create_dir(directory).context("reserve a fresh regional journal directory")?;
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
            segment_bytes,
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
    directory: PathBuf,
    minimum_free_bytes: u64,
    segment_bytes: usize,
    segments: Vec<Receipt>,
    active: Option<Segment>,
    confirmed_bytes: usize,
    confirmed_events: u64,
}

struct Segment {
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
        let mut last_checkpoint = Instant::now();
        loop {
            let work = match queue.recv_timeout(Duration::from_millis(100)) {
                Ok(work) => Some(work),
                Err(mpsc::RecvTimeoutError::Timeout) if !sealed.load(Ordering::Acquire) => None,
                Err(_) => break,
            };
            let acknowledge = match work {
                Some(JournalWork::Event(_)) if failure.is_some() => {
                    discarded += 1;
                    None
                }
                Some(JournalWork::Event(event)) => {
                    if let Err(error) = self.append(&event).and_then(|()| {
                        checkpoint
                            .as_mut()
                            .map_or(Ok(()), |writer| writer.observe(&event))
                    }) {
                        discarded += 1;
                        authority.fail("regional segmented journal append failed");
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
                    || (writer.dirty() && last_checkpoint.elapsed() >= checkpoint::INTERVAL))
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
            authority.fail("regional segmented journal sealing failed");
            failure.get_or_insert_with(|| error.to_string());
        }
        let terminal_confirmed = match terminal.lock().ok().and_then(|mut value| value.take()) {
            Some(mut event) => {
                match self.write_terminal(&mut event, failure.as_deref(), discarded, authority) {
                    Ok(()) => true,
                    Err(error) => {
                        authority.fail("regional segmented journal terminal write failed");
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
            failure,
            segments: Some(Summary {
                completed_segments: self.segments,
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
        writer.publish_segments(
            json!({"data_segment_bytes":self.segment_bytes, "segments":self.segments}),
            self.minimum_free_bytes
                .saturating_add(TERMINAL_RESERVE_BYTES as u64),
        )
    }

    fn append(&mut self, value: &Value) -> Result<()> {
        let line = line(value)?;
        ensure!(
            line.len() + MAX_FOOTER_BYTES <= self.segment_bytes,
            "regional journal event cannot fit in a segment"
        );
        if self.active.as_ref().is_some_and(|active| {
            active.event_bytes + line.len() + MAX_FOOTER_BYTES > self.segment_bytes
        }) {
            self.close_segment()?;
        }
        let active_bytes = self.active.as_ref().map_or(0, |active| active.event_bytes);
        ensure!(
            self.confirmed_bytes + active_bytes + line.len() + MAX_FOOTER_BYTES <= MAX_DATA_BYTES,
            "regional segmented journal aggregate data byte capacity"
        );
        self.check_space(line.len() + MAX_FOOTER_BYTES + TERMINAL_RESERVE_BYTES)?;
        if self.active.is_none() {
            ensure!(
                self.segments.len() < MAX_DATA_SEGMENTS,
                "regional segmented journal file capacity"
            );
            let file =
                ImmutableObjectWriter::create(&self.directory, &data_name(self.segments.len()))?;
            self.active = Some(Segment {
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
        if let Err(error) = active.file.write(&line) {
            // The file may contain a partial write and cannot be sealed.
            self.active = None;
            return Err(error.into());
        }
        active.event_count += 1;
        active.event_bytes += line.len();
        active.digest.update(&line);
        Ok(())
    }

    fn close_segment(&mut self) -> Result<()> {
        let Some(mut segment) = self.active.take() else {
            return Ok(());
        };
        let ordinal = self.segments.len();
        let event_bytes_sha256 = format!("{:x}", segment.digest.clone().finalize());
        let seal = seal(
            ordinal,
            self.confirmed_events,
            segment.event_count,
            segment.event_bytes,
            &event_bytes_sha256,
        )?;
        self.check_space(seal.len() + TERMINAL_RESERVE_BYTES)?;
        segment.file.write(&seal)?;
        segment.digest.update(&seal);
        segment.file.promote()?;
        let file_bytes = segment.event_bytes + seal.len();
        self.segments.push(Receipt {
            ordinal,
            file: data_name(ordinal),
            first_event_ordinal: self.confirmed_events,
            event_count: segment.event_count,
            event_bytes: segment.event_bytes,
            event_bytes_sha256,
            file_bytes,
            file_sha256: format!("{:x}", segment.digest.finalize()),
        });
        self.confirmed_events += segment.event_count;
        self.confirmed_bytes += file_bytes;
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
            "schema_version": SCHEMA, "completed_segments": self.segments.len(),
            "confirmed_event_count": self.confirmed_events, "confirmed_data_bytes": self.confirmed_bytes,
            "discarded_queued_events": discarded, "writer_failure": failure,
            "authority_failure_at_seal": authority_failure,
            "suffix_outcome_unknown": failure.is_some() || authority_failure.is_some(),
        }));
        let bytes = line(event)?;
        ensure!(
            self.confirmed_bytes + bytes.len() <= MAX_JOURNAL_BYTES,
            "regional journal terminal exceeds aggregate byte capacity"
        );
        self.check_space(bytes.len())?;
        let mut terminal = ImmutableObjectWriter::create(&self.directory, TERMINAL_FILE)?;
        terminal.write(&bytes)?;
        terminal.promote()?;
        self.confirmed_bytes += bytes.len();
        Ok(())
    }

    fn check_space(&self, requested: usize) -> Result<()> {
        let needed = self
            .minimum_free_bytes
            .saturating_add(u64::try_from(requested)?);
        ensure!(
            fs4::available_space(&self.directory)? >= needed,
            "regional segmented journal storage pressure"
        );
        Ok(())
    }
}

fn seal(
    ordinal: usize,
    first_event_ordinal: u64,
    event_count: u64,
    event_bytes: usize,
    event_bytes_sha256: &str,
) -> Result<Vec<u8>> {
    let bytes = line(&json!({
        "record_type": "segment_seal", "schema_version": SCHEMA, "ordinal": ordinal,
        "first_event_ordinal": first_event_ordinal, "event_count": event_count,
        "event_bytes": event_bytes, "event_bytes_sha256": event_bytes_sha256,
    }))?;
    ensure!(
        bytes.len() <= MAX_FOOTER_BYTES,
        "regional journal segment seal byte capacity"
    );
    Ok(bytes)
}

fn line(value: &Value) -> Result<Vec<u8>> {
    let mut line = serde_json::to_vec(value)?;
    line.push(b'\n');
    ensure!(
        line.len() <= MAX_JOURNAL_LINE_BYTES,
        "regional journal line capacity"
    );
    Ok(line)
}

fn data_name(ordinal: usize) -> String {
    format!("segment-{ordinal:08}.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refused_data_keeps_a_sealed_prefix_and_reserved_failure_record() -> Result<()> {
        let root = tempfile::tempdir()?;
        let directory = root.path().join("rotating");
        let authority = super::super::tests::authority();
        let (journal, done) = start(&directory, 0, MIN_SEGMENT_BYTES, authority.clone(), None)?;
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
        assert!(matches!(receiver.try_recv()?, JournalWork::Event(_)));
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
