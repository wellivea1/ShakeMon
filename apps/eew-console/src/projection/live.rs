//! Wake an idle display at the next original live lease boundary.
//!
//! These deadlines schedule presentation only. They never modify an envelope,
//! advance a backend clock, or grant scientific freshness/clock qualification.

use crate::client::{BackendView, Connection};
use eew_protocol::{BackendMode, ProductEnvelope, ProductKind};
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

pub(crate) fn next_repaint_after(backend: &BackendView, now: Instant) -> Option<Duration> {
    if backend.mode != Some(BackendMode::LiveShadow) || backend.connection != Connection::Compatible
    {
        return None;
    }
    if now < backend.publication_received_at {
        return backend.publication_received_at.checked_duration_since(now);
    }
    let elapsed = u64::try_from(
        now.checked_duration_since(backend.publication_received_at)?
            .as_nanos(),
    )
    .ok()?;
    let current = backend
        .latest_publication_monotonic?
        .nanos()
        .checked_add(elapsed)?;
    backend
        .products
        .iter()
        .filter(|product| product.lifecycle.is_current())
        .filter_map(|product| {
            let (published, expiry) = match product.product_kind {
                ProductKind::SourceRevision
                | ProductKind::EventHypothesis
                | ProductKind::ArrivalField
                | ProductKind::GroundMotionGrid => (
                    None,
                    product
                        .payload
                        .get("live_timing")?
                        .get("expiry_monotonic")?
                        .as_u64()?,
                ),
                ProductKind::SiteImpact
                    if product.payload_schema_version == eew_products::site_arrival::SCHEMA =>
                {
                    let clock = product.payload.get("clock")?;
                    (
                        clock
                            .get("published_monotonic")
                            .and_then(serde_json::Value::as_u64),
                        clock
                            .get("expiry_monotonic")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(u64::MAX),
                    )
                }
                ProductKind::StationGroundMotion => {
                    let (published, expiry) = motion_lease(product)?;
                    (Some(published), expiry)
                }
                _ => return None,
            };
            published
                .into_iter()
                .chain([expiry])
                .filter_map(|boundary| boundary.checked_sub(current))
                .filter(|remaining| *remaining > 0)
                .map(Duration::from_nanos)
                .min()
        })
        .min()
}
