//! Bounded miniSEED admission over a complete acquired object.
//!
//! `admit_miniseed` admits exactly one record and rejects trailing bytes, so an
//! archive day-file has to be walked record by record. This module does that
//! walk: it reads each record's declared length, admits the exact slice through
//! the production path, and accumulates a per-channel inventory including the
//! gaps, overlaps, and identity mismatches the records actually contain.
//!
//! Nothing here decodes into the DSP chain. It establishes what a real object
//! contains and whether the production admission path accepts it.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use eew_ingest::{
    AdmittedMiniSeedRecord, MiniSeedLimits, admit_miniseed, declared_record_length,
    sha256_lower_hex,
};
use serde::Serialize;

use super::{INVENTORY_SCHEMA, storage::read_bounded};

/// An archive channel-day is tens of megabytes. This bound keeps an
/// incorrectly specified path from being read without limit.
const MAX_INVENTORY_OBJECT_BYTES: u64 = 128 * 1_048_576;

/// A malformed length field must not produce an unbounded record walk.
const MAX_RECORDS_PER_OBJECT: usize = 2_000_000;

/// Rejections are recorded, but a pathological file should not produce an
/// unbounded report.
const MAX_REPORTED_REJECTIONS: usize = 64;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RecordRejection {
    pub(crate) record_index: usize,
    pub(crate) byte_offset: usize,
    pub(crate) declared_length: Option<usize>,
    pub(crate) reason: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ChannelInventory {
    pub(crate) network: String,
    pub(crate) station: String,
    pub(crate) location: String,
    pub(crate) channel: String,
    pub(crate) record_count: usize,
    pub(crate) sample_count: u64,
    pub(crate) sample_rates_hz: Vec<String>,
    pub(crate) encodings: Vec<String>,
    pub(crate) byte_orders: Vec<String>,
    pub(crate) miniseed_versions: Vec<String>,
    pub(crate) earliest_start_unix_nanos: i64,
    pub(crate) latest_end_unix_nanos: i64,
    pub(crate) span_nanos: i64,
    pub(crate) contiguous_transitions: usize,
    pub(crate) gap_count: usize,
    pub(crate) overlap_count: usize,
    pub(crate) total_gap_nanos: i64,
    pub(crate) total_overlap_nanos: i64,
    pub(crate) largest_gap_nanos: i64,
    /// Fraction of the observed span actually covered by samples.
    pub(crate) coverage_ratio: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ObjectInventory {
    pub(crate) schema_version: &'static str,
    pub(crate) object_path: String,
    pub(crate) file_bytes: u64,
    pub(crate) content_sha256: String,
    pub(crate) record_count: usize,
    pub(crate) admitted_record_count: usize,
    pub(crate) rejected_record_count: usize,
    pub(crate) admitted_sample_count: u64,
    pub(crate) distinct_channel_count: usize,
    pub(crate) channels: Vec<ChannelInventory>,
    pub(crate) rejections: Vec<RecordRejection>,
    pub(crate) truncated_rejection_list: bool,
    pub(crate) qualification: &'static str,
}

/// Walk one acquired object and report what the production admission path makes
/// of every record in it.
pub(crate) fn inventory_object(path: &Path) -> Result<Vec<u8>> {
    let bytes = read_bounded(path, MAX_INVENTORY_OBJECT_BYTES, "miniSEED object")?;
    ensure!(!bytes.is_empty(), "object is empty");
    let content_sha256 = sha256_lower_hex(&bytes);
    let limits = MiniSeedLimits::default();

    let mut accumulators: BTreeMap<ChannelKey, ChannelAccumulator> = BTreeMap::new();
    let mut rejections = Vec::new();
    let mut truncated_rejection_list = false;
    let mut offset = 0_usize;
    let mut record_index = 0_usize;
    let mut admitted = 0_usize;

    while offset < bytes.len() {
        ensure!(
            record_index < MAX_RECORDS_PER_OBJECT,
            "object declares more than {MAX_RECORDS_PER_OBJECT} records"
        );
        let remaining = &bytes[offset..];
        let declared = match declared_record_length(remaining) {
            Ok(length) => length,
            Err(error) => {
                // Without a length there is no way to advance safely, so the
                // walk stops rather than guessing a record boundary.
                push_rejection(
                    &mut rejections,
                    &mut truncated_rejection_list,
                    RecordRejection {
                        record_index,
                        byte_offset: offset,
                        declared_length: None,
                        reason: format!("record length unreadable: {error}"),
                    },
                );
                break;
            }
        };
        if declared == 0 || declared > remaining.len() {
            push_rejection(
                &mut rejections,
                &mut truncated_rejection_list,
                RecordRejection {
                    record_index,
                    byte_offset: offset,
                    declared_length: Some(declared),
                    reason: format!(
                        "declared length {declared} exceeds the {} remaining bytes",
                        remaining.len()
                    ),
                },
            );
            break;
        }

        match admit_miniseed(&remaining[..declared], limits) {
            Ok(record) => {
                admitted = admitted.saturating_add(1);
                let key = ChannelKey::of(&record);
                accumulators.entry(key).or_default().absorb(&record)?;
            }
            Err(error) => {
                push_rejection(
                    &mut rejections,
                    &mut truncated_rejection_list,
                    RecordRejection {
                        record_index,
                        byte_offset: offset,
                        declared_length: Some(declared),
                        reason: error.to_string(),
                    },
                );
            }
        }

        offset = offset
            .checked_add(declared)
            .context("record offset overflow")?;
        record_index = record_index.saturating_add(1);
    }

    let channels = accumulators
        .into_iter()
        .map(|(key, accumulator)| accumulator.finish(key))
        .collect::<Result<Vec<_>>>()?;
    let admitted_sample_count = channels
        .iter()
        .try_fold(0_u64, |total, channel| {
            total.checked_add(channel.sample_count)
        })
        .context("sample-count total overflow")?;

    let inventory = ObjectInventory {
        schema_version: INVENTORY_SCHEMA,
        object_path: display_path(path),
        file_bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        content_sha256,
        record_count: record_index,
        admitted_record_count: admitted,
        rejected_record_count: record_index.saturating_sub(admitted),
        admitted_sample_count,
        distinct_channel_count: channels.len(),
        channels,
        rejections,
        truncated_rejection_list,
        qualification: concat!(
            "record-level admission, identity, and continuity accounting only; ",
            "metadata joins, DSP correctness, and detector accuracy remain unverified"
        ),
    };
    super::serialize_pretty(&inventory)
}

fn push_rejection(
    rejections: &mut Vec<RecordRejection>,
    truncated: &mut bool,
    rejection: RecordRejection,
) {
    if rejections.len() < MAX_REPORTED_REJECTIONS {
        rejections.push(rejection);
    } else {
        *truncated = true;
    }
}

fn display_path(path: &Path) -> String {
    PathBuf::from(path).display().to_string().replace('\\', "/")
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ChannelKey {
    network: String,
    station: String,
    location: String,
    channel: String,
}

impl ChannelKey {
    fn of(record: &AdmittedMiniSeedRecord) -> Self {
        let source = record.source();
        Self {
            network: source.network().to_owned(),
            station: source.station().to_owned(),
            location: source.location().to_owned(),
            channel: source.channel().to_owned(),
        }
    }
}

#[derive(Debug, Default)]
struct ChannelAccumulator {
    record_count: usize,
    sample_count: u64,
    sample_rates: std::collections::BTreeSet<String>,
    encodings: std::collections::BTreeSet<String>,
    byte_orders: std::collections::BTreeSet<String>,
    versions: std::collections::BTreeSet<String>,
    earliest_start: Option<i64>,
    latest_end: Option<i64>,
    previous_expected_next: Option<i64>,
    covered_nanos: i64,
    contiguous_transitions: usize,
    gap_count: usize,
    overlap_count: usize,
    total_gap_nanos: i64,
    total_overlap_nanos: i64,
    largest_gap_nanos: i64,
}

impl ChannelAccumulator {
    fn absorb(&mut self, record: &AdmittedMiniSeedRecord) -> Result<()> {
        let start = record.start_time_utc().unix_nanos();
        let end = record.expected_next_sample_time_utc().unix_nanos();
        self.record_count = self.record_count.saturating_add(1);
        self.sample_count = self
            .sample_count
            .checked_add(u64::try_from(record.samples().len()).unwrap_or(0))
            .context("channel sample-count overflow")?;
        // Rendered as text so a report never depends on float formatting.
        self.sample_rates
            .insert(format!("{:.6}", record.effective_sample_rate_hz()));
        self.encodings.insert(format!("{:?}", record.encoding()));
        self.byte_orders
            .insert(format!("{:?}", record.byte_order()));
        self.versions.insert(format!("{:?}", record.version()));

        self.earliest_start = Some(self.earliest_start.map_or(start, |value| value.min(start)));
        self.latest_end = Some(self.latest_end.map_or(end, |value| value.max(end)));
        self.covered_nanos = self
            .covered_nanos
            .saturating_add(end.saturating_sub(start).max(0));

        if let Some(previous_end) = self.previous_expected_next {
            let delta = start.saturating_sub(previous_end);
            if delta == 0 {
                self.contiguous_transitions = self.contiguous_transitions.saturating_add(1);
            } else if delta > 0 {
                self.gap_count = self.gap_count.saturating_add(1);
                self.total_gap_nanos = self.total_gap_nanos.saturating_add(delta);
                self.largest_gap_nanos = self.largest_gap_nanos.max(delta);
            } else {
                self.overlap_count = self.overlap_count.saturating_add(1);
                self.total_overlap_nanos = self.total_overlap_nanos.saturating_add(-delta);
            }
        }
        self.previous_expected_next = Some(end);
        Ok(())
    }

    fn finish(self, key: ChannelKey) -> Result<ChannelInventory> {
        let earliest = self.earliest_start.context("channel observed no record")?;
        let latest = self.latest_end.context("channel observed no record")?;
        let span = latest.saturating_sub(earliest);
        let coverage = if span > 0 {
            #[expect(
                clippy::cast_precision_loss,
                reason = "a reported coverage ratio does not need full integer precision"
            )]
            let ratio = self.covered_nanos as f64 / span as f64;
            format!("{ratio:.6}")
        } else {
            "0.000000".to_owned()
        };
        Ok(ChannelInventory {
            network: key.network,
            station: key.station,
            location: key.location,
            channel: key.channel,
            record_count: self.record_count,
            sample_count: self.sample_count,
            sample_rates_hz: self.sample_rates.into_iter().collect(),
            encodings: self.encodings.into_iter().collect(),
            byte_orders: self.byte_orders.into_iter().collect(),
            miniseed_versions: self.versions.into_iter().collect(),
            earliest_start_unix_nanos: earliest,
            latest_end_unix_nanos: latest,
            span_nanos: span,
            contiguous_transitions: self.contiguous_transitions,
            gap_count: self.gap_count,
            overlap_count: self.overlap_count,
            total_gap_nanos: self.total_gap_nanos,
            total_overlap_nanos: self.total_overlap_nanos,
            largest_gap_nanos: self.largest_gap_nanos,
            coverage_ratio: coverage,
        })
    }
}
