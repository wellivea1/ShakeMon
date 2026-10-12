//! Later review of original causal station windows, never a warning input.

use eew_domain::UtcTimestamp;
use serde::{Deserialize, Serialize};

use crate::{ProductError, ground_motion_v2::StationMotionObservation};

pub const SCHEMA: &str = "eew.product.post-event-station-motion/1";
pub const METHOD: &str = "maximum_retained_larger_horizontal_causal_window";
pub const QUALIFICATION: &str = "experimental post-session review of retained causal 0.5–20 Hz station windows; not finalized acausal processing, broadband event maxima, JMA intensity or a damage assessment; incomplete support and unknown total uncertainty remain; original-time decisions are not revised; no warning capability";

/// The original winning window, including its original clock and provenance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewPeak {
    pub input_product_id: String,
    pub input_revision: u64,
    pub input_created_utc: UtcTimestamp,
    pub input_effective_utc: UtcTimestamp,
    pub input_payload_sha256: String,
    pub horizontal_amplitude_si: f64,
    /// Complete original payload, including fields outside the typed reader.
    pub input: serde_json::Value,
}

impl ReviewPeak {
    pub fn observation(&self) -> Result<StationMotionObservation, ProductError> {
        let input: StationMotionObservation =
            serde_json::from_value(self.input.clone()).map_err(|_| {
                ProductError::invalid(
                    "post-event original payload",
                    "must decode as the original station motion schema",
                )
            })?;
        input.validate()?;
        Ok(input)
    }
}

/// Counts describe submitted windows, not independent samples or full exposure.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewCounts {
    pub windows: u64,
    pub pga_unavailable: u64,
    pub pgv_unavailable: u64,
    pub clipped: u64,
    pub clipping_unknown: u64,
    pub conversion_resets: u64,
}

/// A separate, immutable review product released only after the session ends.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationMotionReview {
    pub schema_version: String,
    pub product_id: String,
    pub session_id: String,
    pub station_id: String,
    pub component_group: String,
    pub session_start_utc: UtcTimestamp,
    pub session_end_exclusive_utc: UtcTimestamp,
    pub available_at_utc: UtcTimestamp,
    pub input_manifest_sha256: String,
    pub counts: ReviewCounts,
    pub run_unavailable_windows: u64,
    pub run_refused_records: u64,
    pub run_not_normalized_records: u64,
    pub pga: Option<ReviewPeak>,
    pub pgv: Option<ReviewPeak>,
    pub method: String,
    pub processing_status: String,
    pub review_only: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: String,
}

impl StationMotionReview {
    pub fn validate(&self) -> Result<(), ProductError> {
        if self.schema_version != SCHEMA
            || self.product_id.is_empty()
            || self.session_id.is_empty()
            || self.station_id.is_empty()
            || self.component_group.is_empty()
            || self.session_start_utc >= self.session_end_exclusive_utc
            || self.available_at_utc < self.session_end_exclusive_utc
            || !hex_hash(&self.input_manifest_sha256)
            || self.method != METHOD
            || self.processing_status != "final_post_session_review_of_causal_windows"
            || !self.review_only
            || !self.experimental
            || self.warning_capability
            || self.qualification != QUALIFICATION
            || self.counts.windows == 0
            || [
                self.counts.pga_unavailable,
                self.counts.pgv_unavailable,
                self.counts.clipped,
                self.counts.clipping_unknown,
                self.counts.conversion_resets,
            ]
            .into_iter()
            .any(|n| n > self.counts.windows)
            || self
                .counts
                .clipped
                .checked_add(self.counts.clipping_unknown)
                .is_none_or(|n| n > self.counts.windows)
            || self.pga.is_none() != (self.counts.pga_unavailable == self.counts.windows)
            || self.pgv.is_none() != (self.counts.pgv_unavailable == self.counts.windows)
        {
            return Err(ProductError::invalid(
                "post-event review",
                "requires final review-only timing, support and qualification",
            ));
        }
        for (peak, pga) in [(&self.pga, true), (&self.pgv, false)] {
            let Some(peak) = peak else { continue };
            let input = peak.observation()?;
            let measurement = if pga { &input.pga } else { &input.pgv };
            if peak.input_product_id != input.observation_id
                || peak.input_revision == 0
                || input.station_id != self.station_id
                || input.component_group != self.component_group
                || input.session_start_utc != self.session_start_utc
                || input.available_at_utc != peak.input_created_utc
                || peak.input_created_utc < self.session_start_utc
                || peak.input_effective_utc > peak.input_created_utc
                || peak.input_created_utc > self.available_at_utc
                || input.clipped == Some(true)
                || measurement
                    .valid_grid_start_utc
                    .is_some_and(|t| t < self.session_start_utc)
                || measurement
                    .valid_grid_end_exclusive_utc
                    .is_some_and(|t| t > self.session_end_exclusive_utc)
                || !hex_hash(&peak.input_payload_sha256)
                || measurement
                    .peaks
                    .as_ref()
                    .is_none_or(|p| p.north.max(p.east) != peak.horizontal_amplitude_si)
            {
                return Err(ProductError::invalid(
                    "post-event peak",
                    "must retain a compatible original non-clipped causal window",
                ));
            }
        }
        if let (Some(pga), Some(pgv)) = (&self.pga, &self.pgv) {
            let pga_input = pga.observation()?;
            let pgv_input = pgv.observation()?;
            if pga.input_product_id != pgv.input_product_id
                || pga_input.pipeline_identity != pgv_input.pipeline_identity
                || pga_input.pipeline_configuration_sha256
                    != pgv_input.pipeline_configuration_sha256
                || pga_input.waveform_provider != pgv_input.waveform_provider
                || pga_input.waveform_endpoint != pgv_input.waveform_endpoint
            {
                return Err(ProductError::invalid(
                    "post-event bases",
                    "must retain one producer/instrument scope",
                ));
            }
        }
        Ok(())
    }
}

fn hex_hash(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
