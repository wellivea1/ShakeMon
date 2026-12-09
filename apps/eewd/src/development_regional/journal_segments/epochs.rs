//! Sealed indexes for completed groups of gzip segments in one finite run.
use super::{Encoding, MAX_DATA_BYTES, MAX_DATA_SEGMENTS, Progress, Receipt, directory};
use anyhow::{Context, Result, ensure};
use eew_capture::ImmutableObjectWriter;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(in crate::development_regional) const LAYOUT_SCHEMA: &str =
    "eew.development-regional.journal-epochs/1";
pub(super) const COMPACT_LAYOUT_SCHEMA: &str = "eew.development-regional.journal-epochs/2";
pub(super) const SCOPED_LAYOUT_SCHEMA: &str = "eew.development-regional.journal-epochs/3";
const MANIFEST_SCHEMA: &str = "eew.development-regional.journal-epoch-manifest/1";
pub(super) const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const MANIFEST: &str = "manifest.json";

pub(in crate::development_regional) fn validate_epochs(maximum: u8) -> Result<()> {
    ensure!(
        (2..=16).contains(&maximum),
        "regional journal epoch count must be 2..16"
    );
    Ok(())
}
fn epoch(root: &Path, ordinal: usize) -> PathBuf {
    root.join(format!("epoch-{ordinal:04}"))
}
fn hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManifestRef {
    bytes: usize,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: String,
    ordinal: usize,
    previous_manifest_sha256: Option<String>,
    segments: Vec<Receipt>,
}

pub(super) struct Epochs {
    pub maximum: u8,
    pub sealed: Vec<ManifestRef>,
    pub sealed_segments: usize,
    pub active_start_bytes: usize,
}
impl Epochs {
    pub fn new(root: &Path, maximum: u8) -> Result<Self> {
        validate_epochs(maximum)?;
        fs::create_dir(epoch(root, 0)).context("reserve first regional journal epoch")?;
        Ok(Self {
            maximum,
            sealed: Vec::new(),
            sealed_segments: 0,
            active_start_bytes: 0,
        })
    }
    pub fn current(&self, root: &Path) -> PathBuf {
        epoch(root, self.sealed.len())
    }
    pub fn bytes(&self) -> usize {
        manifest_bytes(&self.sealed)
    }
    pub fn manifest(&self, segments: &[Receipt], encoding: Encoding) -> Result<Vec<u8>> {
        ensure!(
            valid_sealed_count(segments.len(), encoding),
            "regional journal incomplete epoch rollover"
        );
        let bytes = serde_json::to_vec(
            &json!({"schema_version":MANIFEST_SCHEMA,"ordinal":self.sealed.len(),
            "previous_manifest_sha256":self.sealed.last().map(|r|&r.sha256),"segments":segments}),
        )?;
        ensure!(
            bytes.len() <= MAX_MANIFEST_BYTES,
            "regional journal epoch manifest byte bound"
        );
        Ok(bytes)
    }
    pub fn seal(&mut self, root: &Path, bytes: &[u8], segment_count: usize) -> Result<()> {
        let mut object = ImmutableObjectWriter::create(self.current(root), MANIFEST)?;
        object.write(bytes)?;
        object.promote()?;
        self.sealed.push(ManifestRef {
            bytes: bytes.len(),
            sha256: hash(bytes),
        });
        self.sealed_segments += segment_count;
        Ok(())
    }
}

fn valid_sealed_count(count: usize, encoding: Encoding) -> bool {
    if encoding.has_epoch_budget() {
        (1..=MAX_DATA_SEGMENTS).contains(&count)
    } else {
        count == MAX_DATA_SEGMENTS
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::development_regional) struct EpochPrefix {
    data_segment_bytes: usize,
    maximum_epochs: u8,
    completed_epochs: Vec<ManifestRef>,
    segments: Vec<Receipt>,
}
impl EpochPrefix {
    pub fn layout(&self, encoding: Encoding) -> Value {
        encoding.primary_selection(self.data_segment_bytes, Some(self.maximum_epochs))
    }
    pub fn verify(
        &self,
        root: &Path,
        encoding: Encoding,
        mut observe: impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        verify_progress(
            &directory(&root.join("regional.jsonl")),
            self.data_segment_bytes,
            self.maximum_epochs,
            encoding,
            &self.completed_epochs,
            &self.segments,
            &mut observe,
        )?;
        Ok(())
    }
}

pub(super) fn verify_progress(
    root: &Path,
    segment_bytes: usize,
    maximum_epochs: u8,
    encoding: Encoding,
    completed_epochs: &[ManifestRef],
    segments: &[Receipt],
    observe: &mut impl FnMut(Value) -> Result<()>,
) -> Result<Progress> {
    validate_epochs(maximum_epochs)?;
    ensure!(
        completed_epochs.len() < usize::from(maximum_epochs),
        "checkpoint journal epoch count"
    );
    let mut progress = Progress::default();
    let mut previous = None;
    for (ordinal, reference) in completed_epochs.iter().enumerate() {
        let folder = epoch(root, ordinal);
        ensure!(
            fs::symlink_metadata(&folder)?.is_dir(),
            "checkpoint journal epoch directory"
        );
        let path = folder.join(MANIFEST);
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file()
                && (1..=MAX_MANIFEST_BYTES).contains(&reference.bytes)
                && metadata.len() == u64::try_from(reference.bytes)?
                && (encoding.has_epoch_budget()
                    || reference.bytes <= MAX_DATA_BYTES - progress.bytes),
            "checkpoint journal epoch manifest bound"
        );
        let bytes = crate::recorded_regional::read_bounded(&path, reference.bytes)?;
        ensure!(
            bytes.len() == reference.bytes && hash(&bytes) == reference.sha256,
            "checkpoint journal epoch manifest identity"
        );
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        ensure!(
            manifest.schema_version == MANIFEST_SCHEMA
                && manifest.ordinal == ordinal
                && manifest.previous_manifest_sha256.as_ref() == previous
                && valid_sealed_count(manifest.segments.len(), encoding),
            "checkpoint journal epoch chain differs"
        );
        if encoding.has_epoch_budget() {
            progress.begin_epoch();
        } else {
            progress.bytes += bytes.len();
        }
        progress.verify(
            &manifest.segments,
            &folder,
            segment_bytes,
            encoding,
            observe,
        )?;
        if encoding.has_epoch_budget() {
            progress.bytes += bytes.len();
        }
        previous = Some(&reference.sha256);
    }
    let active = epoch(root, completed_epochs.len());
    ensure!(
        fs::symlink_metadata(&active)?.is_dir(),
        "checkpoint active journal epoch directory"
    );
    if encoding.has_epoch_budget() {
        progress.begin_epoch();
    }
    progress.verify(segments, &active, segment_bytes, encoding, observe)?;
    Ok(progress)
}

pub(super) fn manifest_bytes(manifests: &[ManifestRef]) -> usize {
    manifests.iter().map(|entry| entry.bytes).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::development_regional::{
        journal_segments::{self, MIN_SEGMENT_BYTES, TERMINAL_FILE, Writer},
        tests::authority,
    };

    fn writer(root: &Path, maximum: u8) -> Result<Writer> {
        let directory = root.join("regional.journal");
        fs::create_dir(&directory)?;
        Ok(Writer {
            epochs: Some(Epochs::new(&directory, maximum)?),
            directory,
            encoding: Encoding::Gzip,
            decoded_bytes: 0,
            restored_bytes: 0,
            minimum_free_bytes: 0,
            free_space: journal_segments::FreeSpace::default(),
            segment_bytes: MIN_SEGMENT_BYTES,
            segments: Vec::new(),
            active: None,
            confirmed_bytes: 0,
            confirmed_events: 0,
        })
    }
    fn events(writer: &mut Writer, range: std::ops::Range<usize>) -> Result<()> {
        for n in range {
            writer.append(&json!({"sequence":n}))?;
            writer.close_segment()?;
        }
        Ok(())
    }
    fn prefix(writer: &Writer) -> Result<EpochPrefix> {
        let epochs = writer.epochs.as_ref().context("epochs")?;
        Ok(serde_json::from_value(
            json!({"data_segment_bytes":writer.segment_bytes,"maximum_epochs":epochs.maximum,
            "completed_epochs":epochs.sealed,"segments":writer.segments}),
        )?)
    }
    #[test]
    fn rollover_keeps_one_global_prefix_and_bounds_manifest_and_data_bytes() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path();
        let mut writer = writer(root, 3)?;
        events(&mut writer, 0..2 * MAX_DATA_SEGMENTS + 1)?;
        let final_prefix = prefix(&writer)?;
        let mut seen = Vec::new();
        final_prefix.verify(root, Encoding::Gzip, |row| {
            seen.push(row["sequence"].as_u64().context("sequence")?);
            Ok(())
        })?;
        assert_eq!(
            seen,
            (0..u64::try_from(2 * MAX_DATA_SEGMENTS + 1)?).collect::<Vec<_>>()
        );
        assert_eq!(writer.segments.len(), 1);
        assert_eq!(final_prefix.completed_epochs.len(), 2);
        let epochs = writer.epochs.as_ref().context("epochs")?;
        assert!(epochs.bytes() > 0);
        let second = epoch(&writer.directory, 1).join(MANIFEST);
        let bytes = fs::read(&second)?;
        let mut manifest: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(
            manifest["previous_manifest_sha256"],
            final_prefix.completed_epochs[0].sha256
        );
        manifest["previous_manifest_sha256"] = json!("0".repeat(64));
        let corrupt = serde_json::to_vec(&manifest)?;
        assert_eq!(corrupt.len(), bytes.len());
        fs::write(&second, &corrupt)?;
        assert!(
            final_prefix
                .verify(root, Encoding::Gzip, |_| Ok(()))
                .is_err()
        );
        let mut corrupted = prefix(&writer)?;
        corrupted.completed_epochs[1].sha256 = hash(&corrupt);
        assert!(corrupted.verify(root, Encoding::Gzip, |_| Ok(())).is_err());
        fs::write(&second, &bytes)?;
        let mut state = json!({"record_type":"finalization"});
        let data_and_indexes = writer.confirmed_bytes;
        let manifest_bytes = epochs.bytes();
        writer.write_terminal(&mut state, None, 0, &authority())?;
        let state = &state["segmented_journal"];
        assert_eq!(state["completed_segments"], 127);
        assert_eq!(state["manifest_bytes"], manifest_bytes);
        assert_eq!(
            state["confirmed_data_bytes"],
            data_and_indexes - manifest_bytes
        );
        assert_eq!(
            writer.confirmed_bytes,
            data_and_indexes + fs::read(writer.directory.join(TERMINAL_FILE))?.len()
        );
        let summary = super::super::JournalSummary {
            lines_written: writer.confirmed_events + 1,
            bytes_written: writer.confirmed_bytes,
            peak_event_queue_age_nanos: None,
            failure: None,
            sha256: None,
            segments: Some(super::super::Summary {
                completed_segments: writer.segments,
                completed_epochs: writer.epochs.map(|epochs| epochs.sealed),
                confirmed_event_count: writer.confirmed_events,
                confirmed_bytes: writer.confirmed_bytes,
                discarded_queued_events: 0,
                terminal_confirmed: true,
                suffix_outcome_unknown: false,
            }),
        };
        let mut closed = Vec::new();
        let terminal = super::super::read_closed(
            &writer.directory,
            &summary,
            writer.segment_bytes,
            Encoding::Gzip,
            Some(3),
            |row| {
                closed.push(row["sequence"].as_u64().context("sequence")?);
                Ok(())
            },
        )?;
        assert_eq!(closed, seen);
        assert_eq!(terminal["record_type"], "finalization");
        Ok(())
    }

    #[test]
    fn compact_epoch_verifies_original_bytes_and_refuses_changed_receipts() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path();
        let mut writer = writer(root, 2)?;
        writer.encoding = Encoding::GzipCompact;
        let expected = super::super::compact::tests::motion_event(-0.0);
        for _ in 0..=MAX_DATA_SEGMENTS {
            writer.append(&expected)?;
            writer.close_segment()?;
        }
        assert_eq!(writer.epochs.as_ref().context("epochs")?.sealed.len(), 1);
        let verified = prefix(&writer)?;
        let mut observed = 0;
        verified.verify(root, Encoding::GzipCompact, |event| {
            assert_eq!(super::super::line(&event)?, super::super::line(&expected)?);
            observed += 1;
            Ok(())
        })?;
        assert_eq!(observed, MAX_DATA_SEGMENTS + 1);
        assert!(verified.verify(root, Encoding::Gzip, |_| Ok(())).is_err());

        let last = &mut writer.segments[0];
        let saved = last
            .restored_events
            .take()
            .context("original event receipt")?;
        let decoded = last
            .decoded_events
            .as_ref()
            .context("decoded event receipt")?;
        assert!(decoded.bytes < saved.bytes);
        last.restored_events = Some(super::super::DecodedEvents {
            bytes: saved.bytes,
            sha256: "0".repeat(64),
        });
        let altered = prefix(&writer)?;
        assert!(
            format!(
                "{:#}",
                altered
                    .verify(root, Encoding::GzipCompact, |_| Ok(()))
                    .unwrap_err()
            )
            .contains("restored event identity")
        );
        Ok(())
    }

    #[test]
    fn scoped_budgets_seal_short_epochs_and_keep_a_single_ordered_prefix() -> Result<()> {
        use super::super::{MAX_DECODED_EVENT_BYTES, MAX_RESTORED_EVENT_BYTES};

        let root = tempfile::tempdir()?;
        let mut writer = writer(root.path(), 3)?;
        writer.encoding = Encoding::GzipCompactEpoch;
        let first = super::super::compact::tests::motion_event(-0.0);
        let second = json!({"sequence": 1});
        let third = json!({"sequence": 2});

        writer.append(&first)?;
        writer.decoded_bytes = MAX_DECODED_EVENT_BYTES;
        writer.append(&second)?;
        assert_eq!(writer.decoded_bytes, super::super::line(&second)?.len());
        writer.restored_bytes = MAX_RESTORED_EVENT_BYTES;
        writer.append(&third)?;
        assert_eq!(writer.restored_bytes, super::super::line(&third)?.len());
        writer.decoded_bytes = MAX_DECODED_EVENT_BYTES;
        let exhausted = writer
            .append(&json!({"sequence": 3}))
            .expect_err("an additional epoch requires a remaining slot");
        assert!(exhausted.to_string().contains("epoch capacity"));

        let recorded = prefix(&writer)?;
        assert_eq!(recorded.completed_epochs.len(), 2);
        assert_eq!(recorded.segments.len(), 1);
        assert_eq!(recorded.segments[0].ordinal, 2);
        let mut observed = Vec::new();
        recorded.verify(root.path(), Encoding::GzipCompactEpoch, |row| {
            observed.push(super::super::line(&row)?);
            Ok(())
        })?;
        assert_eq!(
            observed,
            [first, second, third]
                .iter()
                .map(super::super::line)
                .collect::<Result<Vec<_>>>()?
        );
        assert!(
            recorded
                .verify(root.path(), Encoding::GzipCompact, |_| Ok(()))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn manifest_storage_and_maximum_epochs_refuse_before_new_data() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut writer = writer(root.path(), 2)?;
        events(&mut writer, 0..MAX_DATA_SEGMENTS)?;
        let actual = writer.confirmed_bytes;
        writer.confirmed_bytes = MAX_DATA_BYTES - 2048;
        let error = writer
            .append(&json!({"sequence":63}))
            .expect_err("manifest must fit");
        assert!(error.to_string().contains("epoch aggregate byte capacity"));
        assert!(!epoch(&writer.directory, 0).join(MANIFEST).exists());
        writer.confirmed_bytes = actual;
        events(&mut writer, MAX_DATA_SEGMENTS..2 * MAX_DATA_SEGMENTS)?;
        let error = writer
            .append(&json!({"sequence":126}))
            .expect_err("epoch count must fit");
        assert!(error.to_string().contains("epoch capacity"));
        assert!(!epoch(&writer.directory, 2).exists());
        assert_eq!(writer.confirmed_events, 126);
        Ok(())
    }

    #[test]
    fn failed_successor_creation_retains_the_old_prefix_and_reports_unknown_suffix() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut writer = writer(root.path(), 2)?;
        events(&mut writer, 0..MAX_DATA_SEGMENTS)?;
        let previous = prefix(&writer)?;
        fs::create_dir(epoch(&writer.directory, 1))?;
        let error = writer
            .append(&json!({"sequence":63}))
            .expect_err("existing successor refused");
        assert!(
            error
                .to_string()
                .contains("reserve next regional journal epoch")
        );
        assert_eq!(writer.confirmed_events, 63);
        let mut count = 0;
        previous.verify(root.path(), Encoding::Gzip, |_| {
            count += 1;
            Ok(())
        })?;
        assert_eq!(count, 63);
        let mut terminal = json!({"record_type":"finalization"});
        writer.write_terminal(&mut terminal, Some(&error.to_string()), 1, &authority())?;
        let end = &terminal["segmented_journal"];
        assert_eq!(end["suffix_outcome_unknown"], true);
        assert_eq!(end["confirmed_event_count"], 63);
        assert_eq!(end["discarded_queued_events"], 1);
        assert_eq!(
            end["completed_epochs"]
                .as_array()
                .context("manifests")?
                .len(),
            1
        );
        assert!(
            !epoch(&writer.directory, 1)
                .join("segment-00000063.jsonl.gz")
                .exists()
        );
        Ok(())
    }
}
