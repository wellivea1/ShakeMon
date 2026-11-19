//! Lossless segment representation. Each original JSONL row is a complete
//! gzip member, so standard multi-member gzip readers recover the byte stream.

use super::{
    MAX_DATA_BYTES, MAX_DATA_SEGMENTS, MAX_JOURNAL_BYTES, SCHEMA, TERMINAL_FILE,
    TERMINAL_RESERVE_BYTES, checkpoint, epochs,
};
use anyhow::Result;
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    io::{self, BufRead, BufReader, Read, Write},
};

const JOURNAL_GZIP_LEVEL: u32 = 3;

pub(super) const MAX_DECODED_EVENT_BYTES: usize = 256 * 1024 * 1024;
pub(super) const MAX_RESTORED_EVENT_BYTES: usize = 512 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(in crate::development_regional) enum Encoding {
    #[default]
    Jsonl,
    Gzip,
    GzipCompact,
    GzipCompactEpoch,
}

impl Encoding {
    pub(super) const fn schema(self) -> &'static str {
        match self {
            Self::Jsonl => SCHEMA,
            Self::Gzip => "eew.development-regional.journal-segment/2",
            Self::GzipCompact | Self::GzipCompactEpoch => {
                "eew.development-regional.journal-segment/3"
            }
        }
    }
    pub(super) const fn checkpoint_schema(self) -> &'static str {
        match self {
            Self::Jsonl => checkpoint::SEGMENTED_SCHEMA,
            Self::Gzip => checkpoint::GZIP_SEGMENTED_SCHEMA,
            Self::GzipCompact => checkpoint::COMPACT_EPOCH_SCHEMA,
            Self::GzipCompactEpoch => checkpoint::SCOPED_EPOCH_SCHEMA,
        }
    }
    pub(in crate::development_regional) const fn is_gzip(self) -> bool {
        !matches!(self, Self::Jsonl)
    }

    pub(in crate::development_regional) const fn is_compact(self) -> bool {
        matches!(self, Self::GzipCompact | Self::GzipCompactEpoch)
    }

    pub(super) const fn has_epoch_budget(self) -> bool {
        matches!(self, Self::GzipCompactEpoch)
    }

    pub(super) const fn data_limit(self) -> usize {
        if self.has_epoch_budget() {
            MAX_DATA_BYTES - epochs::MAX_MANIFEST_BYTES
        } else {
            MAX_DATA_BYTES
        }
    }

    pub(super) fn total_byte_limit(self, maximum_epochs: Option<u8>) -> usize {
        if self.has_epoch_budget()
            && let Some(maximum) = maximum_epochs
        {
            return MAX_DATA_BYTES * usize::from(maximum) + TERMINAL_RESERVE_BYTES;
        }
        MAX_JOURNAL_BYTES
    }

    pub(super) const fn epoch_layout_schema(self) -> &'static str {
        match self {
            Self::GzipCompact => epochs::COMPACT_LAYOUT_SCHEMA,
            Self::GzipCompactEpoch => epochs::SCOPED_LAYOUT_SCHEMA,
            _ => epochs::LAYOUT_SCHEMA,
        }
    }

    pub(super) fn data_name(self, ordinal: usize) -> String {
        match self {
            Self::Jsonl => format!("segment-{ordinal:08}.jsonl"),
            _ => format!("segment-{ordinal:08}.jsonl.gz"),
        }
    }
    pub(in crate::development_regional) fn selection(
        self,
        directory: &str,
        segment_bytes: usize,
    ) -> Value {
        let mut value = json!({
            "schema_version":self.schema(), "directory":directory,"location":"primary_run_directory",
            "data_segment_bytes":segment_bytes,"maximum_data_segments":MAX_DATA_SEGMENTS,
            "aggregate_byte_limit":MAX_JOURNAL_BYTES,"terminal_file":TERMINAL_FILE,
            "terminal_reserve_bytes":TERMINAL_RESERVE_BYTES,
        });
        if self.is_gzip() {
            value["encoding"] = json!("gzip");
            value["maximum_decoded_event_bytes"] = json!(MAX_DECODED_EVENT_BYTES);
        }
        if self.is_compact() {
            value["encoding"] = json!("gzip_compact");
            value["maximum_restored_event_bytes"] = json!(MAX_RESTORED_EVENT_BYTES);
        }
        value
    }
    pub(in crate::development_regional) fn primary_selection(
        self,
        segment_bytes: usize,
        maximum_epochs: Option<u8>,
    ) -> Value {
        self.segmented_selection("regional.journal", segment_bytes, maximum_epochs)
    }

    pub(in crate::development_regional) fn segmented_selection(
        self,
        directory: &str,
        segment_bytes: usize,
        maximum_epochs: Option<u8>,
    ) -> Value {
        let mut layout = self.selection(directory, segment_bytes);
        if let Some(maximum) = maximum_epochs {
            layout["schema_version"] = json!(self.epoch_layout_schema());
            layout["maximum_epochs"] = json!(maximum);
            layout["segment_schema_version"] = json!(self.schema());
            layout["maximum_epoch_manifest_bytes"] = json!(epochs::MAX_MANIFEST_BYTES);
        }
        if self.has_epoch_budget() {
            layout["encoding"] = json!("gzip_compact_epoch");
            layout["budget_scope"] = json!("epoch");
            layout["maximum_epoch_data_bytes"] = json!(self.data_limit());
            layout["aggregate_byte_limit"] = json!(self.total_byte_limit(maximum_epochs));
        }
        layout
    }
    pub(super) fn encode(self, source: &[u8]) -> Result<Cow<'_, [u8]>> {
        match self {
            Self::Jsonl => Ok(Cow::Borrowed(source)),
            _ => {
                let mut encoder = GzEncoder::new(Vec::new(), Compression::new(JOURNAL_GZIP_LEVEL));
                encoder.write_all(source)?;
                Ok(Cow::Owned(encoder.finish()?))
            }
        }
    }
    pub(super) fn reader<'a>(self, stored: impl Read + 'a) -> Box<dyn BufRead + 'a> {
        match self {
            Self::Jsonl => Box::new(BufReader::new(stored)),
            _ => Box::new(BufReader::new(MultiGzDecoder::new(stored))),
        }
    }
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DecodedEvents {
    pub bytes: usize,
    pub sha256: String,
}

#[derive(Default)]
pub(super) struct EventDigest {
    pub bytes: usize,
    digest: Sha256,
}

impl EventDigest {
    pub fn update(&mut self, data: &[u8]) {
        self.bytes += data.len();
        self.digest.update(data);
    }
    pub fn finish(self) -> DecodedEvents {
        DecodedEvents {
            bytes: self.bytes,
            sha256: format!("{:x}", self.digest.finalize()),
        }
    }
}

pub(super) struct HashingReader<'a, R> {
    inner: R,
    digest: &'a mut Sha256,
}
impl<'a, R> HashingReader<'a, R> {
    pub fn new(inner: R, digest: &'a mut Sha256) -> Self {
        Self { inner, digest }
    }
}
impl<R: Read> Read for HashingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.digest.update(&buf[..count]);
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_members_written_with_both_compression_levels() -> Result<()> {
        let previous_row = b"{\"kind\":\"earlier event\"}\n";
        let current_row = b"{\"kind\":\"later event\"}\n";
        let mut previous = GzEncoder::new(Vec::new(), Compression::fast());
        previous.write_all(previous_row)?;
        let mut members = previous.finish()?;
        members.extend_from_slice(&Encoding::Gzip.encode(current_row)?);

        let mut restored = Vec::new();
        Encoding::Gzip
            .reader(members.as_slice())
            .read_to_end(&mut restored)?;
        assert_eq!(restored, [previous_row.as_slice(), current_row].concat());
        Ok(())
    }
}
