//! Per-stream engineering evidence observed by the finite raw capture owner.

use eew_domain::UtcTimestamp;
use eew_ingest::WaveformSourceIdentity;
use serde::{Deserialize, Serialize};

use crate::{
    SeedLinkCaptureEvent, ValidatedSeedLinkProvider, WaveformObservation,
    config::development_selector,
};

/// Native waveform admission from one bounded development capture.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DevelopmentStreamAdmission {
    pub streams: Vec<DevelopmentStreamRow>,
    pub undecodable_source_frames: u64,
    pub unrouted_capture_frames: u64,
    pub outside_configured_stream_frames: u64,
}

/// One exact configured FDSN channel. Counts include durable raw receipts only.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DevelopmentStreamRow {
    pub canonical_source: String,
    pub configured_selector: String,
    pub admitted_waveform_frames: u64,
    pub unavailable_waveform_frames: u64,
    pub last_admitted: Option<DevelopmentStreamWitness>,
}

/// Bounded provenance of the last observed admitted frame in capture order.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DevelopmentStreamWitness {
    pub capture_record_id: String,
    pub payload_sha256: String,
    pub transport_session_id: String,
    pub sample_start_utc: Option<UtcTimestamp>,
    pub sample_end_exclusive_utc: Option<UtcTimestamp>,
    pub reported_timing_quality_percent: Option<u8>,
}

impl DevelopmentStreamAdmission {
    pub(super) fn new(provider: &ValidatedSeedLinkProvider) -> Option<Self> {
        let subscription = provider.session().subscriptions().first()?;
        let network = subscription.key().network();
        let station = subscription.key().station();
        let streams = subscription
            .selectors()
            .iter()
            .map(|selector| {
                let (location, channel) =
                    development_selector(provider.session().protocol(), selector)?;
                let source = WaveformSourceIdentity::from_fdsn_source_id(&format!(
                    "FDSN:{network}_{station}_{location}_{}_{}_{}",
                    &channel[..1],
                    &channel[1..2],
                    &channel[2..],
                ))
                .ok()?;
                Some(DevelopmentStreamRow {
                    canonical_source: source.source().canonical().to_owned(),
                    configured_selector: selector.clone(),
                    admitted_waveform_frames: 0,
                    unavailable_waveform_frames: 0,
                    last_admitted: None,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            streams,
            undecodable_source_frames: 0,
            unrouted_capture_frames: 0,
            outside_configured_stream_frames: 0,
        })
    }

    pub(super) fn observe(&mut self, event: &SeedLinkCaptureEvent) {
        let (session, capture, waveform) = match event {
            SeedLinkCaptureEvent::Captured {
                session_id,
                capture,
                waveform,
                ..
            } => (session_id, capture, waveform),
            SeedLinkCaptureEvent::CapturedUnrouted { .. } => {
                self.unrouted_capture_frames += 1;
                return;
            }
            _ => return,
        };
        let source = match waveform {
            WaveformObservation::Admitted { stream, .. }
            | WaveformObservation::AdmittedUnqualifiedClock { stream, .. }
            | WaveformObservation::Unavailable {
                stream: Some(stream),
                ..
            } => stream,
            WaveformObservation::Unavailable { stream: None, .. } => {
                self.undecodable_source_frames += 1;
                return;
            }
        };
        let Some(row) = self
            .streams
            .iter_mut()
            .find(|row| &row.canonical_source == source)
        else {
            self.outside_configured_stream_frames += 1;
            return;
        };
        let (sample_start_utc, sample_end_exclusive_utc, timing_quality_percent) = match waveform {
            WaveformObservation::AdmittedUnqualifiedClock {
                sample_start_utc,
                sample_end_exclusive_utc,
                timing_quality_percent,
                ..
            } => (
                Some(*sample_start_utc),
                Some(*sample_end_exclusive_utc),
                *timing_quality_percent,
            ),
            WaveformObservation::Admitted {
                timing_quality_percent,
                ..
            } => (None, None, *timing_quality_percent),
            WaveformObservation::Unavailable { .. } => {
                row.unavailable_waveform_frames += 1;
                return;
            }
        };
        row.admitted_waveform_frames += 1;
        row.last_admitted = Some(DevelopmentStreamWitness {
            capture_record_id: capture.record_id.clone(),
            payload_sha256: capture.payload_sha256.clone(),
            transport_session_id: session.clone(),
            sample_start_utc,
            sample_end_exclusive_utc,
            reported_timing_quality_percent: timing_quality_percent,
        });
    }
}
