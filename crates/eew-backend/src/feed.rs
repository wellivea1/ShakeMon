//! What the input link is doing, as a product a client can draw.
//!
//! Campaign section 9.2 asks for visible live state before there is live
//! input: provider link, data age, processing age, clock quality, latency
//! decomposition, and station eligibility. The point of building it now is that
//! when a real feed is attached the console does not need a second reducer or a
//! second scene — the state is already something the backend publishes and the
//! console already draws.
//!
//! Every field that has not been measured is `None` and says so through
//! [`LatencyBasis::Unavailable`]. That is not a placeholder to be filled with a
//! plausible number later: telemetry latency is one of the values this project
//! must never fabricate, and a zero here would read as "no latency" rather than
//! "not measured".

use serde::{Deserialize, Serialize};

use crate::historical::HistoricalSession;

/// This product's contract.
pub const FEED_HEALTH_SCHEMA: &str = "eew.product.feed-health/1";

/// What the input link is doing.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    /// No input is configured. Not a failure: this system has no live provider.
    NotConfigured,
    /// Attached and delivering.
    Connected,
    /// Attached, not delivering, and trying again.
    Reconnecting,
    /// Was attached and is not.
    Lost,
}

/// Where the samples come from.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    /// Nothing is attached.
    None,
    /// The bundled demonstration fixture. Not a feed at all, and named so.
    BundledFixture,
    /// A verified archive on local disk, replayed.
    Archive,
    /// A live provider stream. Not reachable in this iteration.
    LiveStream,
}

/// How a latency figure was arrived at.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencyBasis {
    /// Nothing measured it. The components are absent, not zero.
    Unavailable,
    /// Measured from captured transport timestamps.
    Captured,
    /// Produced by a versioned capture-fitted model.
    Modeled,
}

/// Where the time between a ground motion and a product went.
///
/// Separate components rather than one total, because a total that cannot be
/// decomposed cannot be improved and cannot be checked. Each is milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LatencyDecomposition {
    /// Provider to this machine.
    pub transport_ms: Option<f64>,
    /// Waiting for a complete record to exist at all.
    pub recordization_ms: Option<f64>,
    /// Admission, decode, and integrity checking.
    pub admission_ms: Option<f64>,
    /// Detector and product construction.
    pub processing_ms: Option<f64>,
}

impl LatencyDecomposition {
    /// Whether any component has a value.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.transport_ms.is_none()
            && self.recordization_ms.is_none()
            && self.admission_ms.is_none()
            && self.processing_ms.is_none()
    }
}

/// How well this system knows what time it is.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockQuality {
    /// Replay time, exact by construction: the position is a cursor over
    /// material that already exists, and no wall clock participates.
    ReplayExact,
    /// Disciplined against an external reference.
    Disciplined,
    /// The host clock, with no statement about its discipline.
    HostUnqualified,
}

/// How stations are counted for eligibility.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationCensus {
    /// Named by the open input.
    pub named: u32,
    /// Delivering admitted data.
    pub delivering: u32,
    /// Delivering, but with a stated degradation.
    pub degraded: u32,
    /// Named and delivering nothing.
    pub silent: u32,
}

/// The input link, as a product.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedHealth {
    pub schema_version: String,
    /// What the link is called. Not a provider endpoint: an endpoint is
    /// deployment detail and travels to anything a client exports.
    pub feed_id: String,
    pub link_state: LinkState,
    pub source_kind: SourceKind,
    /// The newest instant any admitted sample covers, when there is one.
    ///
    /// The console subtracts this from the backend's own clock to get data age.
    /// It does not read the host clock: an age computed against a different
    /// clock than the data would be this console's opinion, not a measurement.
    pub newest_data_utc: Option<String>,
    /// The newest instant any published product is effective at.
    pub newest_product_utc: Option<String>,
    pub clock_quality: ClockQuality,
    pub latency_basis: LatencyBasis,
    pub latency: LatencyDecomposition,
    pub stations: StationCensus,
    /// Always false in this iteration, and stated rather than assumed.
    pub warning_capability: bool,
}

impl FeedHealth {
    /// The link as it stands with nothing attached.
    ///
    /// The bundled demonstration is not a feed. Calling it one, even as
    /// "connected", would put a green light beside a fixture.
    #[must_use]
    pub fn bundled() -> Self {
        Self {
            schema_version: FEED_HEALTH_SCHEMA.to_owned(),
            feed_id: "bundled".to_owned(),
            link_state: LinkState::NotConfigured,
            source_kind: SourceKind::BundledFixture,
            newest_data_utc: None,
            newest_product_utc: None,
            clock_quality: ClockQuality::ReplayExact,
            latency_basis: LatencyBasis::Unavailable,
            latency: LatencyDecomposition::default(),
            stations: StationCensus::default(),
            warning_capability: false,
        }
    }

    /// The link as it stands with a verified archive open.
    ///
    /// `delivering` is the number of named channels that produced at least one
    /// admitted sample; `silent` is the rest. An archive has no transport, so
    /// the latency components stay absent: a replay of stored objects cannot
    /// say what the live path would have cost, and inventing a figure here is
    /// exactly the mislabelling ADR-0041 refused.
    #[must_use]
    pub fn archive(
        descriptor: &HistoricalSession,
        delivering: u32,
        newest_data_utc: Option<String>,
    ) -> Self {
        let named = u32::try_from(descriptor.channels.len()).unwrap_or(u32::MAX);
        Self {
            schema_version: FEED_HEALTH_SCHEMA.to_owned(),
            feed_id: descriptor.session_id.clone(),
            link_state: LinkState::Connected,
            source_kind: SourceKind::Archive,
            newest_data_utc,
            newest_product_utc: None,
            clock_quality: ClockQuality::ReplayExact,
            latency_basis: LatencyBasis::Unavailable,
            latency: LatencyDecomposition::default(),
            stations: StationCensus {
                named,
                delivering,
                degraded: 0,
                silent: named.saturating_sub(delivering),
            },
            warning_capability: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ClockQuality, FeedHealth, LatencyBasis, LinkState, SourceKind};

    #[test]
    fn the_bundled_fixture_is_not_described_as_a_connected_feed() {
        let health = FeedHealth::bundled();
        assert_eq!(health.link_state, LinkState::NotConfigured);
        assert_eq!(health.source_kind, SourceKind::BundledFixture);
        // A green light beside a fixture is the thing this exists to prevent.
        assert!(!health.warning_capability);
    }

    #[test]
    fn no_latency_component_is_invented_for_any_source() {
        // Telemetry latency is one of the values this project must never
        // fabricate. Absent components read as "not measured"; zeros would read
        // as "no latency", which is a claim.
        for health in [
            FeedHealth::bundled(),
            FeedHealth::archive(&descriptor(), 3, None),
        ] {
            assert_eq!(health.latency_basis, LatencyBasis::Unavailable);
            assert!(health.latency.is_empty());
        }
    }

    #[test]
    fn an_archive_counts_the_channels_that_delivered_nothing() {
        let health = FeedHealth::archive(&descriptor(), 2, None);
        assert_eq!(health.stations.named, 3);
        assert_eq!(health.stations.delivering, 2);
        assert_eq!(health.stations.silent, 1);
        assert_eq!(health.clock_quality, ClockQuality::ReplayExact);
    }

    #[test]
    fn more_delivering_than_named_does_not_wrap_the_silent_count() {
        let health = FeedHealth::archive(&descriptor(), 9, None);
        assert_eq!(health.stations.silent, 0);
    }

    fn descriptor() -> crate::historical::HistoricalSession {
        crate::historical::HistoricalSession {
            metadata_parser_identity: None,
            station_motion_development: None,
            system_source_development: None,
            station_processing: None,
            source_development: None,
            schema_version: crate::historical::HISTORICAL_SESSION_SCHEMA.to_owned(),
            session_id: "session.test".to_owned(),
            evidence_class: "synthetic_fault_injection".to_owned(),
            provider: "test".to_owned(),
            endpoint: "test".to_owned(),
            start_unix_nanos: 0,
            end_exclusive_unix_nanos: 1_000_000_000,
            channels: vec!["a".to_owned(), "b".to_owned(), "c".to_owned()],
            files: Vec::new(),
            expected_stream_registry: None,
            external_reference: None,
            metadata_source_url: None,
        }
    }
}
