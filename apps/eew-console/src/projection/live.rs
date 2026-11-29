//! Wake an idle display at the next original live lease boundary.
//!
//! These deadlines schedule presentation only. They never modify an envelope,
//! advance a backend clock, or grant scientific freshness/clock qualification.

use crate::client::{BackendView, Connection};
use eew_products::{
    local_magnitude::SourceMagnitudeObservation,
    source_prediction::SourcePredictionField,
    source_v2::{LiveSourceTiming, SourceRevisionV2},
};
use eew_protocol::{BackendMode, LineageKind, ProductEnvelope, ProductKind};
use std::time::{Duration, Instant};

// Read original clock fields without a production scientific-core dependency.
fn motion_clock(
    value: &serde_json::Value,
) -> Option<(
    eew_domain::ServerReceiptTimestamp,
    eew_domain::MonotonicTimestamp,
)> {
    Some((
        serde_json::from_value(value.get("utc")?.clone()).ok()?,
        serde_json::from_value(value.get("monotonic")?.clone()).ok()?,
    ))
}

/// Original /2 motion publishers record the processing completion and a UTC
/// expiry separated by the declared lease duration. Apply that duration to the
/// original same-process monotonic completion, never to the host wall clock.
/// Older historical /2 readers remain supported; live display needs this basis.
pub(crate) fn motion_lease(product: &ProductEnvelope) -> Option<(u64, u64)> {
    if product.payload_schema_version != eew_products::ground_motion_v2::STATION_MOTION_SCHEMA
        || product.payload["lease_clock_basis"].as_str()?
            != "same-process monotonic; host UTC presentation unqualified"
    {
        return None;
    }
    let (_, started) = motion_clock(product.payload.get("motion_processing_started")?)?;
    let (completed_utc, completed) =
        motion_clock(product.payload.get("motion_processing_completed")?)?;
    if started > completed || completed_utc.utc() != product.created_utc.utc() {
        return None;
    }
    let duration = product
        .expiry_utc?
        .unix_nanos()
        .checked_sub(product.created_utc.unix_nanos())?;
    let duration = u64::try_from(duration)
        .ok()
        .filter(|duration| *duration > 0)?;
    let published = completed.nanos();
    Some((published, published.checked_add(duration)?))
}

pub(super) fn in_source_lease(timing: &LiveSourceTiming, now: Option<u64>) -> bool {
    timing.validate().is_ok()
        && now.is_some_and(|now| {
            now >= timing.published_monotonic.nanos() && now < timing.expiry_monotonic.nanos()
        })
}

fn original_source<'a>(
    backend: &'a BackendView,
    id: &str,
    revision: u32,
) -> Option<&'a ProductEnvelope> {
    backend.products.iter().find(|p| {
        p.product_kind == ProductKind::SourceRevision
            && p.product_id.as_str() == id
            && p.revision.get() == u64::from(revision)
            && p.payload_schema_version == SourceRevisionV2::LIVE_SCHEMA
            && p.lifecycle.is_current()
    })
}

/// The live magnitude companion borrows the same-cut source's monotonic lease.
pub(super) fn magnitude_has_current_source(
    backend: &BackendView,
    magnitude: &SourceMagnitudeObservation,
    now: Option<u64>,
) -> bool {
    use sha2::{Digest, Sha256};

    if !backend.connection.is_current() || now.is_none() {
        return false;
    }
    let Some((product, parent)) = backend
        .products
        .iter()
        .find(|p| p.product_id.as_str() == magnitude.product_id)
        .zip(original_source(
            backend,
            &magnitude.source_product_id,
            magnitude.source_revision,
        ))
    else {
        return false;
    };
    if parent.lifecycle != product.lifecycle
        || parent.created_utc != product.created_utc
        || parent.expiry_utc.is_none()
        || parent.expiry_utc != product.expiry_utc
    {
        return false;
    }
    let Ok(source) = serde_json::from_value::<SourceRevisionV2>(parent.payload.clone()) else {
        return false;
    };
    source.validate().is_ok()
        && source.product_id == magnitude.source_product_id
        && source.revision == magnitude.source_revision
        && source.live_timing.as_ref().is_some_and(|timing| {
            timing.published_utc == parent.created_utc.utc() && in_source_lease(timing, now)
        })
        && product.lineage.first().is_some_and(|pin| {
            pin.kind == LineageKind::Product
                && pin.id.as_str() == format!("{}:{}", parent.product_id, parent.revision)
                && pin.sha256.is_some_and(|hash| {
                    serde_json::to_vec(&parent.payload)
                        .is_ok_and(|bytes| hash.to_hex() == format!("{:x}", Sha256::digest(bytes)))
                })
        })
}

/// A native live forecast is current only alongside its exact original parent.
pub(super) fn prediction_has_current_source(
    backend: &BackendView,
    field: &SourcePredictionField,
    now: Option<u64>,
) -> bool {
    use sha2::{Digest, Sha256};

    let Some(timing) = field.source.live_timing.as_ref() else {
        return false;
    };
    if backend.mode != Some(BackendMode::LiveShadow)
        || !backend.connection.is_current()
        || !in_source_lease(timing, now)
    {
        return false;
    }
    let Some((prediction, parent)) = backend
        .products
        .iter()
        .find(|p| p.product_id.as_str() == field.product_id)
        .zip(original_source(
            backend,
            &field.source.product_id,
            field.source.revision,
        ))
    else {
        return false;
    };
    timing.published_utc == parent.created_utc.utc()
        && prediction.created_utc >= parent.created_utc
        && prediction.effective_utc == prediction.created_utc
        && prediction
            .expiry_utc
            .zip(parent.expiry_utc)
            .is_some_and(|(field, source)| field <= source)
        && serde_json::to_vec(&parent.payload).is_ok_and(|bytes| {
            format!("{:x}", Sha256::digest(&bytes)) == field.source_payload_sha256
                && prediction
                    .payload
                    .get("source")
                    .and_then(|value| serde_json::to_vec(value).ok())
                    .is_some_and(|embedded| bytes == embedded)
        })
        && serde_json::to_vec(parent).is_ok_and(|bytes| {
            let digest = format!("{:x}", Sha256::digest(bytes));
            prediction.lineage.iter().any(|pin| {
                pin.kind == LineageKind::Product
                    && pin.id == parent.product_id
                    && pin.sha256.is_some_and(|hash| hash.to_hex() == digest)
            })
        })
}

pub(crate) fn next_repaint_after(backend: &BackendView, now: Instant) -> Option<Duration> {
    if backend.mode != Some(BackendMode::LiveShadow) || backend.connection != Connection::Compatible
    {
        return None;
    }
    if now < backend.publication_received_at {
        return backend.publication_received_at.checked_duration_since(now);
    }
    let current = backend.publication_monotonic_at(now)?;
    backend
        .products
        .iter()
        .filter(|product| product.lifecycle.is_current())
        .filter_map(|product| {
            let (published, expiry) = match product.product_kind {
                ProductKind::GroundMotionGrid
                    if product.payload_schema_version
                        == eew_products::direct_motion::LIVE_SCHEMA =>
                {
                    let timing = product.payload.get("live_timing")?;
                    (
                        Some(timing.get("completed_monotonic")?.as_u64()?),
                        Some(timing.get("expiry_monotonic")?.as_u64()?),
                    )
                }
                // Live predictions and magnitude companions inherit these
                // boundaries from the exact source required for display.
                ProductKind::SourceRevision
                | ProductKind::EventHypothesis
                | ProductKind::ArrivalField
                | ProductKind::GroundMotionGrid => {
                    let timing = product.payload.get("live_timing")?;
                    (
                        timing
                            .get("published_monotonic")
                            .and_then(serde_json::Value::as_u64),
                        Some(timing.get("expiry_monotonic")?.as_u64()?),
                    )
                }
                ProductKind::SiteImpact
                    if product.payload_schema_version == eew_products::site_arrival::SCHEMA =>
                {
                    let clock = product.payload.get("clock")?;
                    (
                        Some(clock.get("published_monotonic")?.as_u64()?),
                        clock
                            .get("expiry_monotonic")
                            .and_then(serde_json::Value::as_u64),
                    )
                }
                ProductKind::StationGroundMotion => {
                    let (published, expiry) = motion_lease(product)?;
                    (Some(published), Some(expiry))
                }
                _ => return None,
            };
            published
                .into_iter()
                .chain(expiry)
                .filter_map(|boundary| boundary.checked_sub(current))
                .filter(|remaining| *remaining > 0)
                .map(Duration::from_nanos)
                .min()
        })
        .min()
}
