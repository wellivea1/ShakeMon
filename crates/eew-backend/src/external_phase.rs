//! Admission of uncertain external phases against the session's exact metadata.
//! These inputs have no scientific authority or measured availability clock.

use eew_domain::{ContentHash, UtcTimestamp};
use eew_ingest::{
    AdmittedStationXmlSnapshot,
    stp_phase::{StpEventReference, StpPhaseObservation},
};
use eew_products::geometry::GeoPoint;

use crate::{BackendError, historical::HistoricalSession, preparation::checkpoint};
use std::sync::Arc;

/// Metadata support for one external observation; coordinates never come from
/// provider phase-row geometry or a nearby epoch.
#[derive(Clone, Debug, PartialEq)]
pub enum ExternalPhaseSupport {
    Ready {
        metadata_snapshot_sha256: ContentHash,
        metadata_epoch_sha256: ContentHash,
        station_position: GeoPoint,
        elevation_meters: f64,
        sensor_depth_meters: f64,
    },
    OutsideSession,
    MissingMetadataEpoch,
    AmbiguousMetadataEpoch,
    InvalidMetadataCoordinates,
}

/// Retained reference with provider, exact origin and explicit admission outcome.
#[derive(Clone, Debug, PartialEq)]
pub struct HistoricalPhaseInput {
    pub provider: Arc<str>,
    pub endpoint: Arc<str>,
    pub raw_file_sha256: ContentHash,
    pub event: Arc<StpEventReference>,
    pub observation: StpPhaseObservation,
    /// A disagreement with the optional separately authored catalogue reference.
    /// This never rebases the observation's arrival time.
    pub catalog_difference: Option<ExternalPhaseCatalogDifference>,
    pub support: ExternalPhaseSupport,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExternalPhaseCatalogDifference {
    pub event_id_matches: bool,
    pub phase_origin_utc: UtcTimestamp,
    pub catalog_origin_unix_nanos: i64,
}

pub(crate) fn resolve(
    descriptor: &HistoricalSession,
    file: &eew_ingest::stp_phase::StpPhaseFile,
    snapshots: &[AdmittedStationXmlSnapshot],
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<HistoricalPhaseInput>, BackendError> {
    let difference = descriptor.external_reference.as_ref().and_then(|catalog| {
        (catalog.event_id != file.event.event_id
            || catalog.origin_unix_nanos != file.event.origin_utc.unix_nanos())
        .then_some(ExternalPhaseCatalogDifference {
            event_id_matches: catalog.event_id == file.event.event_id,
            phase_origin_utc: file.event.origin_utc,
            catalog_origin_unix_nanos: catalog.origin_unix_nanos,
        })
    });
    let provider: Arc<str> = Arc::from(descriptor.provider.as_str());
    let endpoint: Arc<str> = Arc::from(descriptor.endpoint.as_str());
    let event = Arc::new(file.event.clone());
    let mut inputs = Vec::with_capacity(file.observations.len());
    for observation in &file.observations {
        checkpoint(cancelled)?;
        inputs.push(HistoricalPhaseInput {
            provider: Arc::clone(&provider),
            endpoint: Arc::clone(&endpoint),
            raw_file_sha256: file.raw_sha256,
            event: Arc::clone(&event),
            observation: observation.clone(),
            catalog_difference: difference.clone(),
            support: support(descriptor, observation, snapshots),
        });
    }
    Ok(inputs)
}

fn support(
    descriptor: &HistoricalSession,
    observation: &StpPhaseObservation,
    snapshots: &[AdmittedStationXmlSnapshot],
) -> ExternalPhaseSupport {
    let time = observation.arrival_utc;
    if time.unix_nanos() < descriptor.start_unix_nanos
        || time.unix_nanos() >= descriptor.end_exclusive_unix_nanos
    {
        return ExternalPhaseSupport::OutsideSession;
    }
    let source = observation.source.canonical();
    let mut epoch = None;
    for snapshot in snapshots {
        let Some(candidate) = snapshot.catalog().resolve(source, time) else {
            continue;
        };
        if epoch.is_some() {
            // Even matching coordinates in two snapshots do not authorize a
            // first-match policy. The consumer needs an explicit epoch identity.
            return ExternalPhaseSupport::AmbiguousMetadataEpoch;
        }
        epoch = Some(candidate);
    }
    let Some(epoch) = epoch else {
        return ExternalPhaseSupport::MissingMetadataEpoch;
    };
    let position = GeoPoint::new(epoch.latitude_degrees(), epoch.longitude_degrees(), 0.0);
    let Ok(station_position) = position else {
        return ExternalPhaseSupport::InvalidMetadataCoordinates;
    };
    ExternalPhaseSupport::Ready {
        metadata_snapshot_sha256: epoch.snapshot_sha256(),
        metadata_epoch_sha256: epoch.epoch_sha256(),
        station_position,
        elevation_meters: epoch.elevation_meters(),
        sensor_depth_meters: epoch.depth_meters(),
    }
}
