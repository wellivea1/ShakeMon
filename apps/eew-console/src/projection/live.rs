//! Wake an idle display at the next original live lease boundary.
//!
//! These deadlines schedule presentation only. They never modify an envelope,
//! advance a backend clock, or grant scientific freshness/clock qualification.

use crate::client::{BackendView, Connection};
use eew_protocol::{BackendMode, ProductKind};
use std::time::{Duration, Instant};

pub(crate) fn next_repaint_after(backend: &BackendView, now: Instant) -> Option<Duration> {
    if backend.mode != Some(BackendMode::LiveShadow) || backend.connection != Connection::Compatible
    {
        return None;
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
            let expiry = match product.product_kind {
                ProductKind::SourceRevision
                | ProductKind::EventHypothesis
                | ProductKind::ArrivalField
                | ProductKind::GroundMotionGrid => product
                    .payload
                    .get("live_timing")?
                    .get("expiry_monotonic")?
                    .as_u64()?,
                ProductKind::SiteImpact
                    if product.payload_schema_version == eew_products::site_arrival::SCHEMA =>
                {
                    product
                        .payload
                        .get("clock")?
                        .get("expiry_monotonic")?
                        .as_u64()?
                }
                _ => return None,
            };
            expiry
                .checked_sub(current)
                .filter(|remaining| *remaining > 0)
                .map(Duration::from_nanos)
        })
        .min()
}
