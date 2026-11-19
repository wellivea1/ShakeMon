//! Adjacency evidence for a planned handoff between verified captures.

use eew_capture::CaptureReceipt;
use serde::Serialize;
use thiserror::Error;

use crate::NormalizedWaveformRecord;
use crate::components::component_grid_rate;
use crate::waveform_health::DQ_QUESTIONABLE_TIME;

/// The transport sessions remain distinct. This proves adjacency on the
/// admitted sample grid for one exact pair of captures, using their encoded
/// time precision. It does not qualify either clock or assert transport
/// continuity beyond this channel and pair.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct VerifiedCaptureHandoff {
    previous_capture_record_id: String,
    previous_capture_manifest_sha256: String,
    current_capture_record_id: String,
    current_capture_manifest_sha256: String,
    residual_nanos: i64,
    allowed_residual_nanos: u64,
}

impl VerifiedCaptureHandoff {
    #[must_use]
    pub fn previous_capture_record_id(&self) -> &str {
        &self.previous_capture_record_id
    }

    pub(crate) fn matches_previous_capture(&self, receipt: &CaptureReceipt) -> bool {
        self.previous_capture_record_id == receipt.record_id
            && self.previous_capture_manifest_sha256 == receipt.manifest_sha256
    }

    /// Checks the two immutable captures without attaching the proof to either
    /// record. A station owner can check its whole selected set before admitting it.
    pub fn between(
        previous: &NormalizedWaveformRecord,
        current: &NormalizedWaveformRecord,
    ) -> Result<Self, CaptureHandoffRefusal> {
        let (Some(prior_capture), Some(next_capture)) = (
            previous.verified_seedlink_capture(),
            current.verified_seedlink_capture(),
        ) else {
            return Err(CaptureHandoffRefusal::UnverifiedCapture);
        };
        let previous_raw = previous.raw_transport();
        let current_raw = current.raw_transport();
        let prior_identity = previous_raw.identity();
        let next_identity = current_raw.identity();
        let prior = previous.admitted_miniseed();
        let next = current.admitted_miniseed();
        if prior_identity.provider() != next_identity.provider()
            || prior_identity.endpoint() != next_identity.endpoint()
            || prior_identity.source() != next_identity.source()
            || prior.source() != next.source()
            || previous_raw.evidence_class() != current_raw.evidence_class()
        {
            return Err(CaptureHandoffRefusal::SourceChanged);
        }
        if prior_identity.session() == next_identity.session()
            || prior_capture.record_id == next_capture.record_id
            || previous_raw.arrival_monotonic() >= current_raw.arrival_monotonic()
        {
            return Err(CaptureHandoffRefusal::CaptureOrder);
        }
        let prior_metadata = previous.metadata();
        let next_metadata = current.metadata();
        if prior_metadata.snapshot() != next_metadata.snapshot()
            || prior_metadata.epoch().epoch_sha256() != next_metadata.epoch().epoch_sha256()
            || prior_metadata.epoch().response_sha256() != next_metadata.epoch().response_sha256()
        {
            return Err(CaptureHandoffRefusal::MetadataChanged);
        }
        if prior.version() != next.version()
            || prior.encoding() != next.encoding()
            || prior.effective_sample_rate_hz().to_bits()
                != next.effective_sample_rate_hz().to_bits()
        {
            return Err(CaptureHandoffRefusal::SampleRepresentationChanged);
        }
        let prior_quality = prior.timing_quality();
        let next_quality = next.timing_quality();
        if (prior_quality.data_quality_flags | next_quality.data_quality_flags)
            & DQ_QUESTIONABLE_TIME
            != 0
            || prior_quality.io_clock_flags != next_quality.io_clock_flags
            || prior_quality.v3_flags != next_quality.v3_flags
        {
            return Err(CaptureHandoffRefusal::ClockEvidenceChanged);
        }

        let rate = component_grid_rate(next.effective_sample_rate_hz())
            .map_err(|_| CaptureHandoffRefusal::AmbiguousSampleGrid)?;
        let allowed_residual_nanos = prior
            .timing_precision()
            .allowed_boundary_residual_nanos(next.timing_precision());
        if allowed_residual_nanos * 2 >= rate.period_nanos().unsigned_abs() {
            return Err(CaptureHandoffRefusal::AmbiguousSampleGrid);
        }
        let residual_nanos = next
            .start_time_utc()
            .unix_nanos()
            .checked_sub(prior.expected_next_sample_time_utc().unix_nanos())
            .ok_or(CaptureHandoffRefusal::SampleDiscontinuity)?;
        if residual_nanos.unsigned_abs() > allowed_residual_nanos {
            return Err(CaptureHandoffRefusal::SampleDiscontinuity);
        }
        Ok(Self {
            previous_capture_record_id: prior_capture.record_id.clone(),
            previous_capture_manifest_sha256: prior_capture.manifest_sha256.clone(),
            current_capture_record_id: next_capture.record_id.clone(),
            current_capture_manifest_sha256: next_capture.manifest_sha256.clone(),
            residual_nanos,
            allowed_residual_nanos,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum CaptureHandoffRefusal {
    #[error("both handoff records must have verified SeedLink captures")]
    UnverifiedCapture,
    #[error("handoff source, provider, endpoint or evidence class changed")]
    SourceChanged,
    #[error("handoff requires distinct captures and sessions in receipt order")]
    CaptureOrder,
    #[error("handoff metadata snapshot, epoch or response changed")]
    MetadataChanged,
    #[error("handoff waveform format, encoding or sample rate changed")]
    SampleRepresentationChanged,
    #[error("handoff clock flags changed or a sample timestamp was flagged questionable")]
    ClockEvidenceChanged,
    #[error("handoff timestamp precision does not identify a unique sample boundary")]
    AmbiguousSampleGrid,
    #[error("handoff records are separated by a sample gap or overlap")]
    SampleDiscontinuity,
}
