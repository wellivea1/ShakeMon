//! The concrete station-consumer bridge and its client-visible input health.

use std::sync::Arc;

use eew_core::{ClockReading, NormalizedWaveformRecord};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_protocol::ProductEnvelope;
use serde::{Deserialize, Serialize};

pub const SCHEMA: &str = "eew.product.development-station-health/1";
pub const PRODUCT_ID: &str = "development.station.health";
pub const REGIONAL_JOURNAL_BYTE_LIMIT: &str = "regional_journal_byte_capacity";
pub const REGIONAL_JOURNAL_FREE_SPACE_RESERVE: &str = "regional_journal_free_space_reserve";
pub const REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED: &str =
    "regional_journal_finalization_unconfirmed";
pub const MOTION_SCHEMA: &str = "eew.product.development-station-health/2";
pub const NOWCAST_SCHEMA: &str = "eew.product.development-station-health/3";
pub const SOURCE_SCHEMA: &str = "eew.product.development-station-health/4";
pub const MAX_CHANNELS: usize = 64;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    DevelopmentProvider,
    InjectedFixture,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    pub canonical_source: String,
    pub provider: String,
    pub endpoint: String,
    pub transport_session: String,
    pub capture_record_id: String,
    pub payload_sha256: String,
    pub snapshot_sha256: String,
    pub epoch_sha256: String,
    pub latitude_degrees: f64,
    pub longitude_degrees: f64,
    pub elevation_meters: f64,
    pub sample_start_utc: UtcTimestamp,
    pub sample_end_utc: UtcTimestamp,
    pub receipt_utc: ServerReceiptTimestamp,
    pub receipt_monotonic: MonotonicTimestamp,
    pub evidence_class: eew_domain::EvidenceClass,
}

impl Channel {
    pub fn from_record(record: &NormalizedWaveformRecord) -> Self {
        let raw = record.raw_transport();
        let identity = raw.identity();
        let epoch = record.metadata().epoch();
        Self {
            canonical_source: epoch.source().canonical().to_owned(),
            provider: identity.provider().as_str().to_owned(),
            endpoint: identity.endpoint().as_str().to_owned(),
            transport_session: identity.session().as_str().to_owned(),
            capture_record_id: record.input_record_id().to_owned(),
            payload_sha256: record.input_payload_sha256().to_owned(),
            snapshot_sha256: epoch.snapshot_sha256().to_hex(),
            epoch_sha256: epoch.epoch_sha256().to_hex(),
            latitude_degrees: epoch.latitude_degrees(),
            longitude_degrees: epoch.longitude_degrees(),
            elevation_meters: epoch.elevation_meters(),
            sample_start_utc: record.admitted_miniseed().start_time_utc(),
            sample_end_utc: record.admitted_miniseed().expected_next_sample_time_utc(),
            receipt_utc: raw.arrival_utc(),
            receipt_monotonic: raw.arrival_monotonic(),
            evidence_class: raw.evidence_class(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Health {
    pub observed: ClockReading,
    pub schema_version: String,
    pub input_mode: InputMode,
    pub processing: super::Summary,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion: Option<super::motion::Summary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nowcast: Option<super::nowcast::Summary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::source::live::Summary>,
    pub channels: Vec<Channel>,
    pub configured_sources: Vec<String>,
    pub receipt_stale_after_nanos: u64,
    pub transport_link: crate::LinkState,
    pub known_loss_events: u64,
    pub retained_products: usize,
    pub discarded_batches: u64,
    pub failure_category: Option<String>,
    pub finished: bool,
    pub clock_quality: crate::ClockQuality,
    pub data_age_qualified: bool,
    pub warning_capability: bool,
}

impl Health {
    pub fn validate(&self) -> Result<(), crate::BackendError> {
        let bad = || crate::BackendError::DevelopmentStation {
            reason: "invalid development station health".to_owned(),
        };
        let motion = self.motion.is_some();
        let nowcast = self.nowcast.is_some();
        let source = self.source.is_some();
        if !matches!(
            self.schema_version.as_str(),
            SCHEMA | MOTION_SCHEMA | NOWCAST_SCHEMA | SOURCE_SCHEMA
        ) || (self.schema_version == SCHEMA && (motion || nowcast || source))
            || (self.schema_version == MOTION_SCHEMA && (!motion || nowcast || source))
            || (self.schema_version == NOWCAST_SCHEMA && (!motion || !nowcast || source))
            || (self.schema_version == SOURCE_SCHEMA && !source)
            || (nowcast && !motion)
            || self.channels.len() > MAX_CHANNELS
            || self.configured_sources.len() > MAX_CHANNELS
            || self.configured_sources.is_empty()
            || self.receipt_stale_after_nanos == 0
            || self.retained_products
                > if source {
                    crate::source::live::MAX_PRODUCTS
                } else if nowcast {
                    super::nowcast::MAX_PRODUCTS
                } else if motion {
                    super::motion::MAX_PRODUCTS
                } else {
                    128
                }
            || self.warning_capability
            || self.processing.warning_capability
            || self.data_age_qualified
            || self.clock_quality != crate::ClockQuality::HostUnqualified
            || self.processing.frames_available > self.processing.frames_consumed
            || self
                .failure_category
                .as_ref()
                .is_some_and(|f| f.is_empty() || f.len() > 256)
            || eew_protocol::Sha256Hex::parse(&self.processing.configuration_sha256).is_err()
            || self.motion.as_ref().is_some_and(|m| {
                eew_protocol::Sha256Hex::parse(&m.configuration_sha256).is_err()
                    || m.pga_available > m.windows
                    || m.pgv_available > m.windows
            })
            || self.nowcast.as_ref().is_some_and(|n| {
                n.config.validate().is_err()
                    || eew_protocol::Sha256Hex::parse(&n.configuration_sha256).is_err()
                    || eew_protocol::Sha256Hex::parse(&n.original_config_sha256).is_err()
                    || n.pga_supported_cells
                        > n.window_products
                            .saturating_mul(u64::from(eew_products::direct_motion::MAX_CELLS))
                    || n.pgv_supported_cells
                        > n.window_products
                            .saturating_mul(u64::from(eew_products::direct_motion::MAX_CELLS))
            })
            || self.source.as_ref().is_some_and(|s| {
                s.config.validate().is_err()
                    || s.config.source.ground_motion.is_some()
                    || s.config.source.intensity.is_some()
                    || eew_protocol::Sha256Hex::parse(&s.configuration_sha256).is_err()
                    || eew_protocol::Sha256Hex::parse(&s.original_config_sha256).is_err()
                    || s.source.configuration_sha256.as_ref() != Some(&s.configuration_sha256)
                    || s.registered_epochs > 256
                    || s.active_hypotheses > s.config.source.fitting.maximum_hypotheses
                    || s.source.updates > s.config.source.maximum_updates
                    || s.source.evaluations > s.config.source.maximum_total_evaluations
                    || s.source.admitted_observations > 512
            })
        {
            return Err(bad());
        }
        let mut sources = std::collections::BTreeSet::new();
        let expected: std::collections::BTreeSet<_> = self.configured_sources.iter().collect();
        if expected.len() != self.configured_sources.len()
            || expected.iter().any(|s| s.is_empty() || s.len() > 1024)
        {
            return Err(bad());
        }
        for channel in &self.channels {
            if !expected.contains(&channel.canonical_source)
                || !sources.insert(&channel.canonical_source)
                || channel.sample_end_utc <= channel.sample_start_utc
                || channel.receipt_monotonic > self.observed.monotonic
                || !channel.elevation_meters.is_finite()
                || eew_products::geometry::GeoPoint::new(
                    channel.latitude_degrees,
                    channel.longitude_degrees,
                    0.0,
                )
                .is_err()
                || [
                    &channel.canonical_source,
                    &channel.provider,
                    &channel.endpoint,
                    &channel.transport_session,
                    &channel.capture_record_id,
                ]
                .iter()
                .any(|s| s.is_empty() || s.len() > 1024)
                || [
                    &channel.payload_sha256,
                    &channel.snapshot_sha256,
                    &channel.epoch_sha256,
                ]
                .iter()
                .any(|s| eew_protocol::Sha256Hex::parse(s).is_err())
            {
                return Err(bad());
            }
        }
        Ok(())
    }
}

/// Process-local coalescing view. Native envelopes retain their original bodies;
/// this bridge is not another external product or inference format.
#[derive(Clone, Debug)]
pub struct View {
    pub version: u64,
    pub health: Health,
    pub products: Arc<[ProductEnvelope]>,
    /// Exact negotiated session used to evaluate current delivery. Retained
    /// channels can still witness earlier sessions.
    pub active_transport_session: Option<Arc<str>>,
    pub count_lane: Option<RegionalCountLane>,
    /// Declared vertical-only station motion (ADR-0114 stage 1b).
    pub vertical_motion: Option<super::vertical_motion::Lane>,
    /// Continuous display-only 2–5 Hz short/long ratio for map labels.
    pub display_ratio: Option<super::display_ratio::DisplayRatio>,
    pub waveform_support: Vec<crate::waveform::LiveWaveformSupportChannel>,
}

/// Process-local count witnesses with different intake and completion lifetimes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RegionalCountLane {
    pub canonical_source: String,
    pub last_completed: Option<super::count_window::CompletedBatch>,
    pub latest_closed_prefix: Option<super::count_window::ClosedPrefix>,
}
