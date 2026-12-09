//! Continuous display-only 2–5 Hz short/long ratio tracking for live map labels.
//!
//! This tracker uses the same causal 2–5 Hz Butterworth band-pass and 0.5 s /
//! 200 s short/long ratio recurrence (with hold above 4.0) as the console's
//! Ratio waveform view ([`crate::waveform::DisplayFilter::ShortLongRatio2To5Hz`]),
//! summarized over a 60-second sliding peak window per station. It is strictly
//! a display cue for operator visibility on the map and station monitor and
//! publishes no scientific pick, detection, source, or alert product.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
};

use eew_core::{
    CausalPassbandConfig, CausalPassbandDesign, CausalPassbandStream, NormalizedWaveformRecord,
};
use eew_domain::MonotonicTimestamp;
use eew_ingest::MiniSeedSamples;
use serde::{Deserialize, Serialize};

use crate::waveform::{
    DISPLAY_FILTER_WARMUP_NANOS, DisplayFilter, RATIO_HOLD, RATIO_LONG_WINDOW_NANOS,
    RATIO_SHORT_WINDOW_NANOS,
};

/// Visual display reference threshold (6.18x, in thousandths) matching the
/// desktop map visual emphasis convention. Display-only, never a detector gate.
pub const DISPLAY_RATIO_THRESHOLD_MILLIS: u64 = 6_180;

/// Sliding peak retention window for live map labels (60 seconds).
pub const DISPLAY_RATIO_PEAK_WINDOW_SECS: i64 = 60;

/// Maximum serialized ratio (10,000.000x) to keep wire values strictly bounded.
pub const MAX_DISPLAY_RATIO_MILLIS: u64 = 10_000_000;

const MAX_TRACKED_CHANNELS: usize = 16;
const NANOS_PER_SEC: i64 = 1_000_000_000;
const RECEIPT_ACTIVE_WINDOW_NANOS: u64 = 60_000_000_000;

/// Client-visible summary of a station's continuous 2–5 Hz display ratio.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayRatio {
    /// Trailing 60-second sliding peak ratio across active channels (thousandths).
    pub peak_60s_millis: u64,
    /// Peak ratio from the latest admitted packet across active channels (thousandths).
    pub latest_millis: u64,
    /// Visual reference threshold in thousandths (display-only).
    pub threshold_millis: u64,
    /// True while the 200 s long-average baseline is still settling (< 201 s).
    pub settling: bool,
    /// Monotonic receipt time of the latest contributing packet.
    pub updated_monotonic: MonotonicTimestamp,
    /// Canonical channel source that produced `peak_60s_millis`.
    pub canonical_source: String,
}

impl DisplayRatio {
    /// Validates bounded fields for protocol transport.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.threshold_millis > 0
            && self.threshold_millis <= MAX_DISPLAY_RATIO_MILLIS
            && self.peak_60s_millis <= MAX_DISPLAY_RATIO_MILLIS
            && self.latest_millis <= MAX_DISPLAY_RATIO_MILLIS
            && !self.canonical_source.is_empty()
            && self.canonical_source.len() <= 1024
    }
}

/// Streaming per-station 2–5 Hz display-ratio tracker shared across packets and
/// optionally carried over across contiguous rolling runs.
#[derive(Clone, Debug, Default)]
pub struct LiveDisplayRatioTracker {
    channels: Arc<Mutex<BTreeMap<String, ChannelState>>>,
}

#[derive(Clone, Debug)]
struct ChannelState {
    sample_rate_hz: f64,
    period_nanos: i64,
    next_expected_utc: i64,
    segment_start_utc: i64,
    filter: CausalPassbandStream,
    short: Option<f64>,
    long: f64,
    learned: f64,
    settled: bool,
    buckets: VecDeque<(i64, u64)>,
    last_packet_peak_millis: u64,
    last_receipt_monotonic: MonotonicTimestamp,
}

impl ChannelState {
    fn new(sample_rate_hz: f64, period_nanos: i64, start_utc: i64) -> Option<Self> {
        let (high_pass_hz, low_pass_hz) = DisplayFilter::ShortLongRatio2To5Hz.band_hz();
        let config = CausalPassbandConfig::bounded(
            high_pass_hz,
            low_pass_hz,
            DISPLAY_FILTER_WARMUP_NANOS.unsigned_abs(),
        )
        .ok()?;
        let design = CausalPassbandDesign::for_sample_rate(config, sample_rate_hz).ok()?;
        Some(Self {
            sample_rate_hz,
            period_nanos,
            next_expected_utc: start_utc,
            segment_start_utc: start_utc,
            filter: CausalPassbandStream::new(design),
            short: None,
            long: 0.0,
            learned: 0.0,
            settled: false,
            buckets: VecDeque::with_capacity(64),
            last_packet_peak_millis: 0,
            last_receipt_monotonic: MonotonicTimestamp::from_nanos(0),
        })
    }

    fn process_packet(
        &mut self,
        start_utc: i64,
        values: &[f64],
        receipt_monotonic: MonotonicTimestamp,
    ) -> Option<u64> {
        let filtered = self.filter.process(values).ok()?;
        let short_divisor =
            (nanos_to_seconds(RATIO_SHORT_WINDOW_NANOS) * self.sample_rate_hz).max(1.0);
        let long_divisor =
            (nanos_to_seconds(RATIO_LONG_WINDOW_NANOS) * self.sample_rate_hz).max(1.0);
        let band_settled_utc = self
            .segment_start_utc
            .saturating_add(DISPLAY_FILTER_WARMUP_NANOS);
        let long_settled_utc = self
            .segment_start_utc
            .saturating_add(DISPLAY_FILTER_WARMUP_NANOS)
            .saturating_add(RATIO_LONG_WINDOW_NANOS);

        let mut packet_peak_millis = 0_u64;
        let mut any_after_band_warmup = false;
        let mut last_sample_utc = start_utc;

        for (index, output) in filtered.into_iter().enumerate() {
            let offset = i64::try_from(index).ok()?.checked_mul(self.period_nanos)?;
            let instant = start_utc.checked_add(offset)?;
            last_sample_utc = instant;
            if instant < band_settled_utc {
                continue;
            }
            any_after_band_warmup = true;
            let magnitude = output.abs();
            let short_now = self
                .short
                .map_or(magnitude, |held| held + (magnitude - held) / short_divisor);
            self.short = Some(short_now);
            if self.long <= 0.0 || short_now / self.long < RATIO_HOLD {
                self.learned += 1.0;
                self.long += (magnitude - self.long) / self.learned.min(long_divisor);
            }
            let ratio = if self.long > 0.0 {
                short_now / self.long
            } else {
                0.0
            };
            let millis = ratio_to_millis(ratio);
            if millis > packet_peak_millis {
                packet_peak_millis = millis;
            }
            if instant >= long_settled_utc {
                self.settled = true;
            }
            let sec = instant.div_euclid(NANOS_PER_SEC);
            self.record_bucket(sec, millis);
        }

        self.next_expected_utc = last_sample_utc.saturating_add(self.period_nanos);
        self.last_receipt_monotonic = receipt_monotonic;
        if any_after_band_warmup {
            self.last_packet_peak_millis = packet_peak_millis;
            self.peak_60s_millis()
        } else {
            None
        }
    }

    fn record_bucket(&mut self, sec: i64, millis: u64) {
        if let Some((last_sec, last_peak)) = self.buckets.back_mut() {
            if *last_sec == sec {
                if millis > *last_peak {
                    *last_peak = millis;
                }
            } else if sec > *last_sec {
                self.buckets.push_back((sec, millis));
            } else {
                // Out-of-order second within segment (should not happen after continuity check).
                if let Some((_, existing)) = self.buckets.iter_mut().find(|(s, _)| *s == sec)
                    && millis > *existing
                {
                    *existing = millis;
                }
            }
        } else {
            self.buckets.push_back((sec, millis));
        }
        let floor = sec.saturating_sub(DISPLAY_RATIO_PEAK_WINDOW_SECS - 1);
        while self
            .buckets
            .front()
            .is_some_and(|(oldest, _)| *oldest < floor)
        {
            self.buckets.pop_front();
        }
    }

    fn peak_60s_millis(&self) -> Option<u64> {
        self.buckets.iter().map(|(_, peak)| *peak).max()
    }
}

impl LiveDisplayRatioTracker {
    /// Creates an empty tracker with no prior channel state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds one admitted waveform record into its channel's incremental filter
    /// and returns the station's updated 60-second sliding peak display ratio.
    #[must_use]
    pub fn observe(&self, record: &NormalizedWaveformRecord) -> Option<DisplayRatio> {
        let original = record.admitted_miniseed();
        let sample_rate_hz = original.effective_sample_rate_hz();
        let period_nanos = sample_period_nanos(sample_rate_hz)?;
        let values = extract_samples(record.original_samples())?;
        if values.is_empty() {
            return self.current_at(record.raw_transport().arrival_monotonic());
        }
        let canonical = original.source().source().canonical().to_owned();
        let start_utc = original.start_time_utc().unix_nanos();
        let receipt_monotonic = record.raw_transport().arrival_monotonic();

        self.observe_samples(
            &canonical,
            sample_rate_hz,
            period_nanos,
            start_utc,
            &values,
            receipt_monotonic,
        )
    }

    /// Feeds raw contiguous samples for one channel (used by [`Self::observe`]
    /// and unit tests).
    #[must_use]
    pub fn observe_samples(
        &self,
        canonical_source: &str,
        sample_rate_hz: f64,
        period_nanos: i64,
        start_utc: i64,
        values: &[f64],
        receipt_monotonic: MonotonicTimestamp,
    ) -> Option<DisplayRatio> {
        if values.is_empty() || period_nanos <= 0 || !sample_rate_hz.is_finite() {
            return None;
        }
        let mut channels = self.channels.lock().ok()?;
        let reset_needed = match channels.get(canonical_source) {
            Some(state) => {
                let rate_changed = (state.sample_rate_hz - sample_rate_hz).abs() > 1e-6
                    || state.period_nanos != period_nanos;
                // Allow half-sample jitter; any larger gap or overlap restarts cleanly from rest.
                let gap = (start_utc.saturating_sub(state.next_expected_utc)).abs();
                rate_changed || gap > (period_nanos / 2).max(1)
            }
            None => true,
        };
        if reset_needed {
            if !channels.contains_key(canonical_source) && channels.len() >= MAX_TRACKED_CHANNELS {
                return summarize(&channels, receipt_monotonic);
            }
            let fresh = ChannelState::new(sample_rate_hz, period_nanos, start_utc)?;
            channels.insert(canonical_source.to_owned(), fresh);
        }
        let state = channels.get_mut(canonical_source)?;
        let _updated = state.process_packet(start_utc, values, receipt_monotonic);
        summarize(&channels, receipt_monotonic)
    }

    /// Returns the station's current summary if any active channel has settled
    /// past the 1 s band-pass warmup.
    #[must_use]
    pub fn current_at(&self, now_monotonic: MonotonicTimestamp) -> Option<DisplayRatio> {
        let channels = self.channels.lock().ok()?;
        summarize(&channels, now_monotonic)
    }

    /// Clears all retained channel state (for example on a transport loss).
    pub fn clear(&self) {
        if let Ok(mut channels) = self.channels.lock() {
            channels.clear();
        }
    }
}

fn summarize(
    channels: &BTreeMap<String, ChannelState>,
    now_monotonic: MonotonicTimestamp,
) -> Option<DisplayRatio> {
    let mut best: Option<(u64, &str, bool)> = None;
    let mut latest_millis = 0_u64;
    let mut latest_monotonic = MonotonicTimestamp::from_nanos(0);

    for (source, state) in channels {
        let age = now_monotonic
            .nanos()
            .saturating_sub(state.last_receipt_monotonic.nanos());
        if age > RECEIPT_ACTIVE_WINDOW_NANOS {
            continue;
        }
        let Some(peak) = state.peak_60s_millis() else {
            continue;
        };
        if state.last_packet_peak_millis > latest_millis {
            latest_millis = state.last_packet_peak_millis;
        }
        if state.last_receipt_monotonic > latest_monotonic {
            latest_monotonic = state.last_receipt_monotonic;
        }
        let take = match best {
            None => true,
            Some((best_peak, _, _)) => peak > best_peak,
        };
        if take {
            best = Some((peak, source.as_str(), !state.settled));
        }
    }

    let (peak_60s_millis, source, settling) = best?;
    let ratio = DisplayRatio {
        peak_60s_millis,
        latest_millis,
        threshold_millis: DISPLAY_RATIO_THRESHOLD_MILLIS,
        settling,
        updated_monotonic: latest_monotonic,
        canonical_source: source.to_owned(),
    };
    ratio.is_valid().then_some(ratio)
}

fn sample_period_nanos(sample_rate_hz: f64) -> Option<i64> {
    if !sample_rate_hz.is_finite() || sample_rate_hz <= 10.0 {
        return None;
    }
    let period = (1_000_000_000.0 / sample_rate_hz).round();
    if !period.is_finite() || period <= 0.0 || period > 1_000_000_000.0 {
        return None;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "bounded to 1..=1_000_000_000 before conversion"
    )]
    Some(period as i64)
}

fn extract_samples(samples: &MiniSeedSamples) -> Option<Vec<f64>> {
    match samples {
        MiniSeedSamples::Integer(values) => Some(values.iter().copied().map(f64::from).collect()),
        MiniSeedSamples::Float32(values) => {
            let mut out = Vec::with_capacity(values.len());
            for &value in values {
                if !value.is_finite() {
                    return None;
                }
                out.push(f64::from(value));
            }
            Some(out)
        }
        MiniSeedSamples::Float64(values) => {
            if values.iter().any(|value| !value.is_finite()) {
                return None;
            }
            Some(values.clone())
        }
    }
}

fn nanos_to_seconds(nanos: i64) -> f64 {
    f64::from(i32::try_from(nanos / 1_000_000).unwrap_or(i32::MAX)) / 1_000.0
}

fn ratio_to_millis(ratio: f64) -> u64 {
    if !ratio.is_finite() || ratio <= 0.0 {
        return 0;
    }
    let scaled = (ratio * 1_000.0).round();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 0..=MAX_DISPLAY_RATIO_MILLIS before conversion"
    )]
    let clamped = scaled.clamp(0.0, 10_000_000.0) as u64;
    clamped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::waveform::{
        DisplayFilter, Reduction, Representation, SampleRun, ViewportRequest, build_viewport,
    };
    use eew_domain::UtcTimestamp;

    fn sine_wave(
        rate_hz: f64,
        seconds: usize,
        freq_hz: f64,
        amplitude: f64,
        offset: f64,
    ) -> Vec<f64> {
        let count = seconds * 100;
        (0..count)
            .map(|i| {
                #[expect(clippy::cast_precision_loss, reason = "small test index")]
                let t = i as f64 / rate_hz;
                offset + amplitude * (2.0 * std::f64::consts::PI * freq_hz * t).sin()
            })
            .collect()
    }

    #[test]
    fn streaming_ratio_matches_viewport_short_long_ratio_and_tracks_60s_peak()
    -> Result<(), Box<dyn std::error::Error>> {
        let rate_hz = 100.0;
        let period = 10_000_000_i64;
        // 30 seconds of steady 3 Hz noise + 1 second 12x burst at t=20s.
        let mut values = sine_wave(rate_hz, 30, 3.0, 10.0, 500.0);
        for sample in &mut values[2_000..2_100] {
            *sample = 500.0 + (*sample - 500.0) * 12.0;
        }
        let start = 1_700_000_000_000_000_000_i64;

        // Reference via waveform::build_viewport(ShortLongRatio2To5Hz).
        let run = SampleRun {
            start_utc: UtcTimestamp::from_unix_nanos(start)?,
            sample_rate_hz: rate_hz,
            values: values.clone(),
        };
        let viewport = build_viewport(
            &ViewportRequest {
                canonical_source: "FDSN:CI_PASC_00_H_N_Z".to_owned(),
                start_utc: UtcTimestamp::from_unix_nanos(start)?,
                end_exclusive_utc: UtcTimestamp::from_unix_nanos(start + 30 * NANOS_PER_SEC)?,
                maximum_points: 4_096,
                representation: Representation::RawCounts,
                display_filter: Some(DisplayFilter::ShortLongRatio2To5Hz),
            },
            &[run],
            None,
        )?;
        let expected_peak = viewport.samples.iter().copied().fold(0.0_f64, f64::max);
        let expected_peak_millis = ratio_to_millis(expected_peak);

        // Stream in 5-second packets (matching EarthScope Steim-2 chunks).
        let tracker = LiveDisplayRatioTracker::new();
        let mut last = None;
        for chunk_idx in 0..6 {
            let first = chunk_idx * 500;
            let chunk = &values[first..first + 500];
            let chunk_start = start + i64::try_from(first)? * period;
            let receipt =
                MonotonicTimestamp::from_nanos(u64::try_from(chunk_idx + 1)? * 5_000_000_000);
            last = tracker.observe_samples(
                "FDSN:CI_PASC_00_H_N_Z",
                rate_hz,
                period,
                chunk_start,
                chunk,
                receipt,
            );
        }
        let summary = last.ok_or("expected display ratio after 30 s")?;
        assert!(summary.is_valid());
        assert!(summary.settling, "30 s < 201 s should report settling");
        assert!(
            summary.peak_60s_millis.abs_diff(expected_peak_millis) <= 1,
            "streaming peak {} differed from viewport peak {}",
            summary.peak_60s_millis,
            expected_peak_millis
        );
        assert!(
            summary.peak_60s_millis >= DISPLAY_RATIO_THRESHOLD_MILLIS,
            "12x burst should exceed 6.18 visual threshold: {}",
            summary.peak_60s_millis
        );
        assert_eq!(viewport.reduction, Reduction::ExactSamples);
        Ok(())
    }

    #[test]
    fn sliding_peak_decays_after_60_seconds_and_settles_after_201_seconds()
    -> Result<(), Box<dyn std::error::Error>> {
        let rate_hz = 100.0;
        let period = 10_000_000_i64;
        let start = 1_700_000_000_000_000_000_i64;
        let tracker = LiveDisplayRatioTracker::new();

        // Feed 210 seconds of steady 3 Hz signal with a 10x spike at second 10.
        let mut latest = None;
        let mut peak_at_20s = 0_u64;
        for sec in 0..210_i64 {
            let mut chunk = sine_wave(rate_hz, 1, 3.0, 10.0, 0.0);
            if sec == 10 {
                for s in &mut chunk {
                    *s *= 10.0;
                }
            }
            let receipt = MonotonicTimestamp::from_nanos(u64::try_from(sec + 1)? * 1_000_000_000);
            latest = tracker.observe_samples(
                "FDSN:CI_USC_00_H_N_E",
                rate_hz,
                period,
                start + sec * NANOS_PER_SEC,
                &chunk,
                receipt,
            );
            if sec == 20 {
                peak_at_20s = latest.as_ref().map_or(0, |r| r.peak_60s_millis);
            }
            if sec == 80 {
                let decayed = latest.as_ref().map_or(0, |r| r.peak_60s_millis);
                assert!(
                    decayed < 2_500 && peak_at_20s > 5_000,
                    "expected spike {peak_at_20s} to decay after 60 s, got {decayed}"
                );
            }
        }
        let settled = latest.ok_or("expected settled ratio")?;
        assert!(!settled.settling, "210 s >= 201 s should be settled");
        assert!(
            settled.peak_60s_millis < 2_000,
            "quiet steady tone ratio should be ~1.0"
        );
        Ok(())
    }

    #[test]
    fn gap_resets_channel_and_multi_channel_station_picks_highest_peak()
    -> Result<(), Box<dyn std::error::Error>> {
        let rate_hz = 100.0;
        let period = 10_000_000_i64;
        let start = 1_700_000_000_000_000_000_i64;
        let tracker = LiveDisplayRatioTracker::new();
        let quiet = sine_wave(rate_hz, 5, 3.0, 10.0, 0.0);
        let mut loud = sine_wave(rate_hz, 5, 3.0, 10.0, 0.0);
        for s in &mut loud[300..400] {
            *s *= 9.0;
        }
        let r1 = tracker.observe_samples(
            "FDSN:CI_RPV_00_H_N_Z",
            rate_hz,
            period,
            start,
            &quiet,
            MonotonicTimestamp::from_nanos(5_000_000_000),
        );
        let r2 = tracker.observe_samples(
            "FDSN:CI_RPV_00_H_N_E",
            rate_hz,
            period,
            start,
            &loud,
            MonotonicTimestamp::from_nanos(5_500_000_000),
        );
        let quiet_peak = r1.ok_or("quiet ratio")?.peak_60s_millis;
        let loud_ratio = r2.ok_or("loud ratio")?;
        assert_eq!(loud_ratio.canonical_source, "FDSN:CI_RPV_00_H_N_E");
        assert!(loud_ratio.peak_60s_millis > quiet_peak * 2);

        // A 5-second gap on the loud channel resets its filter cleanly (1 s warmup -> no peak yet).
        let after_gap = tracker.observe_samples(
            "FDSN:CI_RPV_00_H_N_E",
            rate_hz,
            period,
            start + 10 * NANOS_PER_SEC,
            &quiet[..50],
            MonotonicTimestamp::from_nanos(11_000_000_000),
        );
        // Quiet Z channel is still active so station falls back to Z's quiet ratio.
        let fallback = after_gap.ok_or("expected quiet Z channel fallback")?;
        assert_eq!(fallback.canonical_source, "FDSN:CI_RPV_00_H_N_Z");
        Ok(())
    }
}
