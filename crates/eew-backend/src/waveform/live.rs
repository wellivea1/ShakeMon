//! Recent raw-count viewports sourced from verified capture admission.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

use eew_core::NormalizedWaveformRecord;
use eew_domain::ContentHash;
use eew_ingest::MiniSeedSamples;
use eew_protocol::{LineageKind, LineageReference, OpaqueId, Sha256Hex};

use super::{Representation, SampleRun, ViewportRequest, WaveformViewport, build_from_runs};

const CHANNEL_LIMIT: usize = 16;
const RUN_LIMIT: usize = 256;
const SAMPLE_LIMIT: usize = 32_768;

/// Process-local raw history for a bounded live station attachment.
/// The producer can refuse a busy buffer and continue capture. Viewports
/// retain original sample instants, with gaps for unavailable intervals.
#[derive(Clone, Debug, Default)]
pub struct LiveWaveformHistory(Arc<Mutex<BTreeMap<String, Channel>>>);

#[derive(Debug, Default)]
struct Channel {
    runs: VecDeque<Arc<RetainedRun>>,
    samples: usize,
}

#[derive(Debug)]
struct RetainedRun {
    original_sha256: ContentHash,
    capture: LineageReference,
    samples: SampleRun,
}

impl LiveWaveformHistory {
    /// Offer original integer counts after verified capture admission.
    pub fn retain(&self, record: &NormalizedWaveformRecord) -> Result<(), &'static str> {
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
        if run.end_exclusive_nanos() != Some(original.expected_next_sample_time_utc().unix_nanos())
        {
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
        self.retain_run(
            source,
            RetainedRun {
                original_sha256: hash,
                capture,
                samples: run,
            },
        )
    }

    fn retain_run(&self, source: &str, run: RetainedRun) -> Result<(), &'static str> {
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
            return Ok(());
        }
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
        channel.runs.push_back(Arc::new(run));
        Ok(())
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
            channel
                .runs
                .iter()
                .filter(|run| {
                    run.samples.start_utc < request.end_exclusive_utc
                        && run
                            .samples
                            .end_exclusive_nanos()
                            .is_some_and(|end| end > request.start_utc.unix_nanos())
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
