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
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Station {
    pub network: String,
    pub station: String,
    pub health: Health,
    pub active_transport_session: Option<String>,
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
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

fn invalid() -> BackendError {
    BackendError::DevelopmentStation {
        reason: "invalid regional station monitor".to_owned(),
    }
}
