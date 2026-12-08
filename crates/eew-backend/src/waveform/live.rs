//! Recent raw-count viewports sourced from verified capture admission.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

use eew_core::NormalizedWaveformRecord;
use eew_domain::{ContentHash, UtcTimestamp};
use eew_ingest::MiniSeedSamples;
use eew_protocol::{LineageKind, LineageReference, OpaqueId, Sha256Hex};
use serde::{Deserialize, Serialize};

use super::{Representation, SampleRun, ViewportRequest, WaveformViewport, build_from_runs};

pub(crate) const CHANNEL_LIMIT: usize = 16;
const RUN_LIMIT: usize = 256;
const SAMPLE_LIMIT: usize = 32_768;

pub const LIVE_WAVEFORM_SUPPORT_SCHEMA: &str = "eew.product.live-waveform-support/1";
pub const LIVE_WAVEFORM_SUPPORT_PRODUCT_ID: &str = "development.station.waveform-support";

/// The newest retained sample boundary and the revision of the bounded buffer.
/// A changed revision can fill gaps without advancing the time boundary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveWaveformSupportChannel {
    pub canonical_source: String,
    pub retained_revision: u64,
    pub end_exclusive_utc: UtcTimestamp,
}

/// Readback hints scoped to one live attachment. Waveform replies carry the
/// original capture lineage and exact sample coverage.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LiveWaveformSupport {
    pub schema_version: String,
    pub channels: Vec<LiveWaveformSupportChannel>,
}

impl LiveWaveformSupport {
    #[must_use]
    pub fn valid(&self) -> bool {
        self.schema_version == LIVE_WAVEFORM_SUPPORT_SCHEMA
            && self.channels.len() <= CHANNEL_LIMIT * crate::live_station::monitor::MAX_STATIONS
            && valid_channels(&self.channels)
    }
}

pub(crate) fn valid_channels(channels: &[LiveWaveformSupportChannel]) -> bool {
    channels.iter().all(|channel| {
        channel.retained_revision > 0
            && !channel.canonical_source.is_empty()
            && channel.canonical_source.len() <= 1024
    }) && channels
        .windows(2)
        .all(|pair| pair[0].canonical_source < pair[1].canonical_source)
}

/// Process-local raw history for a bounded live station attachment.
/// The producer can refuse a busy buffer and continue capture. Viewports
/// retain original sample instants, with gaps for unavailable intervals.
#[derive(Clone, Debug, Default)]
pub struct LiveWaveformHistory(Arc<Mutex<BTreeMap<String, Channel>>>);

#[derive(Debug, Default)]
struct Channel {
    runs: VecDeque<Arc<RetainedRun>>,
    samples: usize,
    revision: u64,
}

#[derive(Debug)]
struct RetainedRun {
    original_sha256: ContentHash,
    capture: LineageReference,
    samples: SampleRun,
    end_exclusive_utc: UtcTimestamp,
}

impl LiveWaveformHistory {
    /// Offer original integer counts after verified capture admission. Return
    /// the updated support only when the retained buffer changed.
    pub fn retain(
        &self,
        record: &NormalizedWaveformRecord,
    ) -> Result<Option<LiveWaveformSupportChannel>, &'static str> {
        let receipt = record
            .capture()
            .ok_or("live waveform requires a verified capture receipt")?;
        let MiniSeedSamples::Integer(counts) = record.original_samples() else {
            return Err("live waveform accepts original integer counts");
        };
        if counts.is_empty() || counts.len() > SAMPLE_LIMIT {
            return Err("live waveform record exceeds the supported sample count");
        }
        let original = record.admitted_miniseed();
        let run = SampleRun {
            start_utc: original.start_time_utc(),
            sample_rate_hz: original.effective_sample_rate_hz(),
            values: counts.iter().copied().map(f64::from).collect(),
        };
        let end_exclusive_utc = original.expected_next_sample_time_utc();
        if run.end_exclusive_nanos() != Some(end_exclusive_utc.unix_nanos()) {
            return Err("live waveform sample grid cannot represent the original timing");
        }
        let capture = LineageReference {
            kind: LineageKind::CaptureSegment,
            id: OpaqueId::new("capture_record_id", &receipt.record_id)
                .map_err(|_| "live waveform capture identity is invalid")?,
            sha256: Some(
                Sha256Hex::parse(&receipt.chunk_id)
                    .map_err(|_| "live waveform capture digest is invalid")?,
            ),
        };
        self.retain_run(
            original.source().source().canonical(),
            RetainedRun {
                original_sha256: original.raw_sha256(),
                capture,
                samples: run,
                end_exclusive_utc,
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn retain_authored_run(
        &self,
        source: &str,
        hash: ContentHash,
        run: SampleRun,
    ) -> Result<(), &'static str> {
        let capture = LineageReference {
            kind: LineageKind::CaptureSegment,
            id: OpaqueId::new("capture_record_id", hash.to_hex())
                .map_err(|_| "authored capture identity is invalid")?,
            sha256: None,
        };
        let end = run
            .end_exclusive_nanos()
            .ok_or("invalid authored sample range")?;
        let end_exclusive_utc =
            UtcTimestamp::from_unix_nanos(end).map_err(|_| "invalid authored sample end")?;
        self.retain_run(
            source,
            RetainedRun {
                original_sha256: hash,
                capture,
                samples: run,
                end_exclusive_utc,
            },
        )
        .map(|_| ())
    }

    fn retain_run(
        &self,
        source: &str,
        run: RetainedRun,
    ) -> Result<Option<LiveWaveformSupportChannel>, &'static str> {
        let mut history = self
            .0
            .try_lock()
            .map_err(|_| "live waveform history is busy")?;
        if history.len() == CHANNEL_LIMIT && !history.contains_key(source) {
            return Err("live waveform channel capacity reached");
        }
        let channel = history.entry(source.to_owned()).or_default();
        if channel
            .runs
            .iter()
            .any(|existing| existing.original_sha256 == run.original_sha256)
        {
            return Ok(None);
        }
        let revision = channel
            .revision
            .checked_add(1)
            .ok_or("live waveform revisions exhausted")?;
        while channel.runs.len() == RUN_LIMIT
            || channel.samples + run.samples.values.len() > SAMPLE_LIMIT
        {
            let removed = channel
                .runs
                .pop_front()
                .ok_or("live waveform exceeds sample capacity")?;
            channel.samples -= removed.samples.values.len();
        }
        channel.samples += run.samples.values.len();
        let end_exclusive_utc = channel
            .runs
            .iter()
            .fold(run.end_exclusive_utc, |latest, retained| {
                latest.max(retained.end_exclusive_utc)
            });
        channel.runs.push_back(Arc::new(run));
        channel.revision = revision;
        Ok(Some(LiveWaveformSupportChannel {
            canonical_source: source.to_owned(),
            retained_revision: revision,
            end_exclusive_utc,
        }))
    }

    /// Returns current bounded waveform support descriptors for channels matching
    /// `configured_sources`, sorted by canonical source.
    #[must_use]
    pub fn support(&self, configured_sources: &[String]) -> Vec<LiveWaveformSupportChannel> {
        let Ok(history) = self.0.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (source, channel) in history.iter() {
            if channel.revision == 0 || !configured_sources.iter().any(|s| s == source) {
                continue;
            }
            let Some(end_exclusive_utc) = channel
                .runs
                .iter()
                .map(|retained| retained.end_exclusive_utc)
                .max()
            else {
                continue;
            };
            out.push(LiveWaveformSupportChannel {
                canonical_source: source.clone(),
                retained_revision: channel.revision,
                end_exclusive_utc,
            });
        }
        out
    }

    pub(crate) fn viewport(
        &self,
        request: &ViewportRequest,
    ) -> Result<(WaveformViewport, Vec<LineageReference>), String> {
        if request.representation != Representation::RawCounts {
            return Err("the live attachment exposes retained raw counts".to_owned());
        }
        let runs = {
            let history = self
                .0
                .lock()
                .map_err(|_| "live waveform history is unavailable")?;
            let channel = history
                .get(&request.canonical_source)
                .ok_or("the live attachment has no retained counts for the requested channel")?;
            // A display filter also needs its pre-roll before the range.
            let start = request.start_utc.unix_nanos();
            let lower = request
                .display_filter
                .map_or(start, |filter| start.saturating_sub(filter.preroll_nanos()));
            channel
                .runs
                .iter()
                .filter(|run| {
                    run.samples.start_utc < request.end_exclusive_utc
                        && run.end_exclusive_utc.unix_nanos() > lower
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        let viewport = build_from_runs(request, runs.iter().map(|run| &run.samples), None)
            .map_err(|error| error.to_string())?;
        let lineage = runs.iter().map(|run| run.capture.clone()).collect();
        Ok((viewport, lineage))
    }
}
