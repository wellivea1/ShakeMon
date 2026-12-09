//! Exact descriptor assignments and process-local arrival witnesses for desktop operators.

use std::sync::Arc;

use eew_ingest::SeedLinkStationKey;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::view::{Health, View};
use crate::{BackendError, LinkState, waveform::LiveWaveformHistory};

pub const SCHEMA: &str = "eew.product.regional-station-monitor/1";
pub const PRODUCT_ID: &str = "development.regional.station-monitor";
pub const MAX_STATIONS: usize = 64;

/// Read-only subscriptions to the actual regional station owners.
pub struct Subscription {
    pub station: SeedLinkStationKey,
    pub receiver: watch::Receiver<Arc<View>>,
    pub waveforms: LiveWaveformHistory,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Monitor {
    pub schema_version: String,
    pub stations: Vec<Station>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ntp_clock: Option<eew_core::NtpClockSnapshot>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Station {
    pub network: String,
    pub station: String,
    pub health: Health,
    pub active_transport_session: Option<String>,
    /// Continuous display-only 2–5 Hz 60 s peak ratio (never a detector trigger).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_ratio: Option<super::display_ratio::DisplayRatio>,
}

impl Monitor {
    /// Confirm that each bounded health witness belongs to its exact row.
    pub fn validate(&self) -> Result<(), BackendError> {
        if self.schema_version != SCHEMA
            || !(1..=MAX_STATIONS).contains(&self.stations.len())
            || self.stations.windows(2).any(|pair| {
                (&pair[0].network, &pair[0].station) >= (&pair[1].network, &pair[1].station)
            })
        {
            return Err(invalid());
        }
        for station in &self.stations {
            let key = SeedLinkStationKey::new(&station.network, &station.station)
                .map_err(|_| invalid())?;
            let prefix = format!("FDSN:{}_{}_", key.network(), key.station());
            station.health.validate()?;
            if station
                .health
                .configured_sources
                .iter()
                .any(|source| !source.starts_with(&prefix))
                || (station.health.transport_link == LinkState::Connected)
                    != station.active_transport_session.is_some()
                || station
                    .active_transport_session
                    .as_ref()
                    .is_some_and(|session| session.is_empty() || session.len() > 1024)
                || station.display_ratio.as_ref().is_some_and(|ratio| {
                    !ratio.is_valid()
                        || !ratio.canonical_source.starts_with(&prefix)
                        || station.active_transport_session.is_none()
                })
            {
                return Err(invalid());
            }
        }
        if self.ntp_clock.as_ref().is_some_and(|ntp| !ntp.is_valid()) {
            return Err(invalid());
        }
        Ok(())
    }
}

fn invalid() -> BackendError {
    BackendError::DevelopmentStation {
        reason: "invalid regional station monitor".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_core::{Clock, NtpClock, NtpClockSnapshot, NtpMeasurement};

    #[test]
    fn ntp_clock_snapshot_serialization_is_additive_and_validated()
    -> Result<(), Box<dyn std::error::Error>> {
        let valid_synced = NtpClockSnapshot::from_measurement(&NtpMeasurement {
            server: "time.cloudflare.com:123".to_owned(),
            stratum: 3,
            offset_nanos: 8_250_000_000,
            round_trip_nanos: 18_000_000,
            root_delay_nanos: 4_000_000,
            root_dispersion_nanos: 6_000_000,
            uncertainty_nanos: 17_000_000,
        });
        assert!(valid_synced.is_valid());
        let json = serde_json::to_string(&valid_synced)?;
        let decoded: NtpClockSnapshot = serde_json::from_str(&json)?;
        assert_eq!(decoded, valid_synced);

        let mut broken = valid_synced;
        broken.stratum = Some(0);
        assert!(!broken.is_valid());

        // Legacy Monitor JSON without ntp_clock still deserializes cleanly.
        let legacy = serde_json::json!({
            "schema_version": SCHEMA,
            "stations": [],
        });
        let parsed: Monitor = serde_json::from_value(legacy)?;
        assert_eq!(parsed.ntp_clock, None);
        Ok(())
    }

    #[test]
    fn ntp_clock_corrects_lagging_host_for_station_motion_availability()
    -> Result<(), Box<dyn std::error::Error>> {
        let clock = NtpClock::new();
        let before = clock.now()?;
        // Simulate a host clock lagging 8 seconds behind GPS-disciplined waveforms.
        let sample_end_utc = eew_domain::UtcTimestamp::from_unix_nanos(
            before.utc.utc().unix_nanos() + 6_000_000_000,
        )?;
        // Before NTP sync, sample_end exceeds host UTC by > 20 ms (would fail ground_motion_v2).
        assert!(
            sample_end_utc.unix_nanos().saturating_sub(20_000_000) > before.utc.utc().unix_nanos()
        );
        clock.apply_measurement(NtpMeasurement {
            server: "127.0.0.1:123".to_owned(),
            stratum: 2,
            offset_nanos: 8_000_000_000,
            round_trip_nanos: 12_000_000,
            root_delay_nanos: 1_000_000,
            root_dispersion_nanos: 1_000_000,
            uncertainty_nanos: 8_000_000,
        })?;
        let after = clock.now()?;
        // After NTP sync, available_at_utc is ahead of sample_end_utc.
        assert!(
            sample_end_utc.unix_nanos().saturating_sub(20_000_000) <= after.utc.utc().unix_nanos()
        );
        assert!(clock.snapshot().synced);
        Ok(())
    }
}
