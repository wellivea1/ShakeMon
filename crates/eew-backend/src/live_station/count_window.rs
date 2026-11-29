//! One completed count-detector window per configured regional count lane.

use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use eew_protocol::{LineageKind, LineageReference, OpaqueId, Sha256Hex};
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "eew.product.regional-count-detector-windows/1";
pub const PRODUCT_ID: &str = "development.regional.count-detector-windows";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub capture_record_id: OpaqueId,
    pub capture_chunk_sha256: Sha256Hex,
    pub miniseed_sha256: Sha256Hex,
    pub transport_session: String,
    pub metadata_snapshot_sha256: Sha256Hex,
    pub metadata_epoch_sha256: Sha256Hex,
    pub configuration_sha256: Sha256Hex,
    pub receipt_monotonic: MonotonicTimestamp,
    pub detector_input_completed_monotonic: MonotonicTimestamp,
    pub start_utc: UtcTimestamp,
    pub end_exclusive_utc: UtcTimestamp,
    pub source_first_sample_index: u32,
    pub window_first_sample_index: u32,
    pub source_sample_count: u32,
    pub samples_offered: u32,
    pub warmup_samples: u32,
    pub opening_tests: u32,
}

impl Observation {
    #[must_use]
    pub fn capture_parent(&self) -> LineageReference {
        LineageReference {
            kind: LineageKind::CaptureSegment,
            id: self.capture_record_id.clone(),
            sha256: Some(self.capture_chunk_sha256),
        }
    }

    #[must_use]
    pub fn matches_channel(&self, channel: &super::view::Channel) -> bool {
        self.transport_session == channel.transport_session
            && self.receipt_monotonic <= channel.receipt_monotonic
            && Sha256Hex::parse(&channel.snapshot_sha256).ok()
                == Some(self.metadata_snapshot_sha256)
            && Sha256Hex::parse(&channel.epoch_sha256).ok() == Some(self.metadata_epoch_sha256)
    }

    pub(crate) fn valid(&self) -> bool {
        Sha256Hex::parse(self.capture_record_id.as_str()).is_ok()
            && !self.transport_session.is_empty()
            && self.transport_session.len() <= 1024
            && self.receipt_monotonic <= self.detector_input_completed_monotonic
            && self.start_utc < self.end_exclusive_utc
            && self.source_sample_count > 0
            && self
                .source_first_sample_index
                .checked_add(self.source_sample_count)
                .is_some()
            && self.samples_offered <= self.source_sample_count
            && self.warmup_samples <= self.samples_offered
            && self.opening_tests <= self.samples_offered
    }
}

/// The optional witness stays empty until a selected session completes a window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    pub canonical_source: String,
    pub last_completed: Option<Observation>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Windows {
    pub schema_version: String,
    pub lanes: Vec<Lane>,
}

impl Windows {
    #[must_use]
    pub fn valid(&self) -> bool {
        self.schema_version == SCHEMA
            && (1..=super::vertical_counts::SOURCES.len()).contains(&self.lanes.len())
            && self
                .lanes
                .windows(2)
                .all(|pair| pair[0].canonical_source < pair[1].canonical_source)
            && self.lanes.iter().all(|lane| {
                super::vertical_counts::SOURCES.contains(&lane.canonical_source.as_str())
                    && lane.last_completed.as_ref().is_none_or(Observation::valid)
            })
    }

    #[must_use]
    pub fn capture_parents(&self) -> Vec<LineageReference> {
        self.lanes
            .iter()
            .filter_map(|lane| {
                lane.last_completed
                    .as_ref()
                    .map(Observation::capture_parent)
            })
            .collect()
    }
}
