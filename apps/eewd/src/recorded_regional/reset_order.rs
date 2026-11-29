//! Station-scoped sequence recovery authorized by the pinned original capture journal.

use anyhow::{Context, Result, ensure};
use eew_capture::VerifiedCapture;
use eew_domain::{ContentHash, TransportSessionId};
use eew_ingest::{
    SeedLinkProtocol, SeedLinkSessionConfig, SeedLinkStationKey, SequenceDisposition,
    parse_exact_frame,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct VerifiedOrder {
    run: ContentHash,
    line: u64,
    station: SeedLinkStationKey,
    session: TransportSessionId,
    sequence: u64,
    order: Value,
}

impl VerifiedOrder {
    pub(super) fn bind(
        run: ContentHash,
        line: u64,
        event: &Value,
        capture: &VerifiedCapture,
        config: &SeedLinkSessionConfig,
    ) -> Result<Self> {
        let identity = capture.record().metadata().identity();
        let station = wire_station(capture, config)?;
        let sequence = identity.sequence().get();
        ensure!(
            event["capture"] == json!(capture.receipt())
                && event["provider_id"] == identity.provider().as_str()
                && event["endpoint_id"] == identity.endpoint().as_str()
                && event["session_id"] == identity.session().as_str()
                && event["configured_subscription"] == identity.source().original()
                && event["wire_station_id"]
                    == format!("{}_{}", station.network(), station.station())
                && event["wire_sequence"] == sequence,
            "original captured receipt or station binding differs"
        );
        Ok(Self {
            run,
            line,
            station,
            session: identity.session().clone(),
            sequence,
            order: event["sequence"].clone(),
        })
    }

    fn explicit_reset(&self) -> bool {
        self.sequence == 0
            && self.order["previous"].as_u64().is_some_and(|previous| {
                previous > 0
                    && self.order
                        == json!(SequenceDisposition::Reset {
                            previous,
                            current: 0
                        })
            })
    }
}

fn wire_station(
    capture: &VerifiedCapture,
    config: &SeedLinkSessionConfig,
) -> Result<SeedLinkStationKey> {
    let frame = parse_exact_frame(
        SeedLinkProtocol::V4,
        capture.record().payload(),
        config.frame_limits(),
    )?;
    let (network, station) = frame
        .station_id()
        .and_then(|id| id.split_once('_'))
        .context("verified V4 capture lacks a station wire identity")?;
    let station = SeedLinkStationKey::new(network, station)?;
    ensure!(
        config
            .subscriptions()
            .iter()
            .any(|entry| entry.key() == &station),
        "original captured station is outside the recorded subscriptions"
    );
    Ok(station)
}

struct Fence {
    run: ContentHash,
    session: TransportSessionId,
    last_line: u64,
    last_original_sequence: u64,
    awaiting_covered_input: bool,
}

#[derive(Default)]
pub(super) struct Recovery {
    stations: BTreeMap<String, BTreeMap<SeedLinkStationKey, Fence>>,
}

impl Recovery {
    pub(super) fn sequence(
        &mut self,
        connection: &str,
        config: &SeedLinkSessionConfig,
        capture: &VerifiedCapture,
        original: Option<&VerifiedOrder>,
    ) -> Result<Option<(SeedLinkStationKey, SequenceDisposition)>> {
        let Some(stations) = self.stations.get_mut(connection) else {
            return Ok(None);
        };
        let station = if let Some(order) = original {
            order.station.clone()
        } else if let Ok(station) = wire_station(capture, config) {
            station
        } else {
            // Normal admission will reject an invalid frame without changing
            // this fence or interrupting the other stations on the route.
            return Ok(None);
        };
        let Some(fence) = stations.get_mut(&station) else {
            return Ok(None);
        };
        let original = original.context("recorded reset recovery lacks original captured order")?;
        ensure!(
            original.run == fence.run
                && original.session == fence.session
                && original.line > fence.last_line,
            "original receipt precedes or differs from the recorded reset fence"
        );
        let sequence = SequenceDisposition::following(
            SeedLinkProtocol::V4,
            fence.last_original_sequence,
            original.sequence,
        );
        ensure!(
            original.order == json!(sequence)
                && !matches!(sequence, SequenceDisposition::Reset { .. }),
            "original captured sequence differs from the recorded reset continuation"
        );
        fence.last_line = original.line;
        let overlap = matches!(
            sequence,
            SequenceDisposition::Duplicate { .. } | SequenceDisposition::Reordered { .. }
        );
        if !overlap {
            fence.last_original_sequence = original.sequence;
        }
        Ok((fence.awaiting_covered_input || overlap).then_some((station, sequence)))
    }

    pub(super) fn refused(
        &mut self,
        connection: &str,
        station: &SeedLinkStationKey,
        original: Option<&VerifiedOrder>,
    ) {
        if let Some(original) =
            original.filter(|order| &order.station == station && order.explicit_reset())
        {
            // The configured subscriptions and recorded topology bound this map.
            self.stations
                .entry(connection.to_owned())
                .or_default()
                .insert(
                    station.clone(),
                    Fence {
                        run: original.run,
                        session: original.session.clone(),
                        last_line: original.line,
                        last_original_sequence: 0,
                        awaiting_covered_input: true,
                    },
                );
        }
    }

    /// The verified original loss cut ends capture order for this
    /// connection. Normalized admission retains its own cursor.
    pub(super) fn end_transport(&mut self, connection: &str) {
        self.stations.remove(connection);
    }

    pub(super) fn recovered(&mut self, connection: &str, station: &SeedLinkStationKey) {
        if let Some(fence) = self
            .stations
            .get_mut(connection)
            .and_then(|items| items.get_mut(station))
        {
            fence.awaiting_covered_input = false;
        }
    }
}
