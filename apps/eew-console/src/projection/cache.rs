//! Reuse immutable projection until its inputs or original display lease change.

use super::{Projected, live};
use crate::client::BackendView;
use std::{sync::Arc, time::Instant};

#[derive(Default)]
pub(crate) struct ProjectionCache {
    input: Option<Arc<BackendView>>,
    checked_at: Option<Instant>,
    refresh_at: Option<Instant>,
}

impl ProjectionCache {
    pub(crate) fn repaint_after(&self, now: Instant) -> Option<std::time::Duration> {
        self.refresh_at
            .and_then(|at| at.checked_duration_since(now))
    }

    /// Returns whether decoding/eligibility was refreshed. Metadata-only updates
    /// retain the same projection; the caller keeps rendering original bodies.
    pub(crate) fn refresh(
        &mut self,
        backend: &Arc<BackendView>,
        now: Instant,
        projected: &mut Projected,
    ) -> bool {
        let unchanged = self.input.as_ref().is_some_and(|prior| {
            Arc::ptr_eq(&prior.products, &backend.products)
                && prior.mode == backend.mode
                && prior.connection == backend.connection
                && prior.clock == backend.clock
                && prior.stream_epoch == backend.stream_epoch
                && prior.service_instance_id == backend.service_instance_id
                && prior.latest_publication_monotonic == backend.latest_publication_monotonic
                && prior.publication_received_at == backend.publication_received_at
        });
        let time_valid = self.checked_at.is_some_and(|at| now >= at)
            && self.refresh_at.is_none_or(|at| now < at);
        self.input = Some(Arc::clone(backend));
        self.checked_at = Some(now);
        if unchanged && time_valid {
            return false;
        }
        *projected = Projected::from_backend(backend, now);
        self.refresh_at = live::next_repaint_after(backend, now)
            .map(|delay| now.checked_add(delay).unwrap_or(now));
        // Checked same-process arithmetic still withholds values at overflow.
        if backend.mode == Some(eew_protocol::BackendMode::LiveShadow)
            && let Some(start) = backend.latest_publication_monotonic
        {
            let delay = std::time::Duration::from_nanos(u64::MAX - start.nanos())
                + std::time::Duration::from_nanos(1);
            match backend.publication_received_at.checked_add(delay) {
                Some(overflow) if overflow > now => {
                    self.refresh_at = self.refresh_at.into_iter().chain([overflow]).min();
                }
                None => self.refresh_at = Some(now),
                _ => {}
            }
        }
        true
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::client::Connection;
    use std::time::Duration;

    fn live_view(received: Instant) -> Arc<BackendView> {
        Arc::new(BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: Connection::Compatible,
            products: vec![super::super::tests::live_motion_fixture()].into(),
            latest_publication_monotonic: Some(eew_domain::MonotonicTimestamp::from_nanos(
                1_000_000_000,
            )),
            publication_received_at: received,
            ..Default::default()
        })
    }

    #[test]
    fn unchanged_frames_and_command_metadata_reuse_populated_projection() {
        let now = Instant::now();
        let mut backend = Arc::new(BackendView {
            products: super::super::bundled_envelopes_for_tests(eew_backend::DURATION_NS).into(),
            ..Default::default()
        });
        let mut cache = ProjectionCache::default();
        let mut projected = Projected::default();
        assert!(cache.refresh(&backend, now, &mut projected));
        assert!(projected.grid().is_some());
        assert!(!projected.ledger.is_empty());
        let original_grid = projected.grid().unwrap() as *const _;
        for n in 1..100 {
            Arc::make_mut(&mut backend).pending_commands = n;
            assert!(!cache.refresh(
                &backend,
                now + Duration::from_millis(u64::try_from(n).unwrap()),
                &mut projected
            ));
            assert_eq!(projected.grid().unwrap() as *const _, original_grid);
        }
        Arc::make_mut(&mut backend).products =
            backend.products.iter().cloned().collect::<Vec<_>>().into();
        assert!(cache.refresh(&backend, now + Duration::from_secs(1), &mut projected));
    }

    #[test]
    fn idle_motion_expiry_disconnect_and_reconnect_match_uncached_projection() {
        let now = Instant::now();
        let mut backend = live_view(now);
        let original = backend.products[0].clone();
        let mut cache = ProjectionCache::default();
        let mut projected = Projected::default();
        assert!(cache.refresh(&backend, now, &mut projected));
        assert_eq!(projected.station_motion().len(), 1);
        assert_eq!(cache.repaint_after(now), Some(Duration::from_secs(30)));
        assert!(!cache.refresh(&backend, now + Duration::from_secs(29), &mut projected));
        assert!(cache.refresh(&backend, now + Duration::from_secs(30), &mut projected));
        assert!(projected.station_motion().is_empty());
        assert_eq!(
            projected.ledger[0].drawn,
            Projected::from_backend(&backend, now + Duration::from_secs(30)).ledger[0].drawn
        );
        assert!(!cache.refresh(&backend, now + Duration::from_secs(31), &mut projected));
        Arc::make_mut(&mut backend).connection = Connection::Disconnected { since: now };
        assert!(cache.refresh(&backend, now + Duration::from_secs(32), &mut projected));
        Arc::make_mut(&mut backend).connection = Connection::Compatible;
        // Reconnect cannot renew the original same-process publication lease.
        assert!(cache.refresh(&backend, now + Duration::from_secs(33), &mut projected));
        assert!(projected.station_motion().is_empty());
        assert_eq!(backend.products[0], original);
        // A newly received clock boundary is reconsidered without renewing old bodies.
        let next = Arc::make_mut(&mut backend);
        next.publication_received_at = now + Duration::from_secs(33);
        next.latest_publication_monotonic =
            Some(eew_domain::MonotonicTimestamp::from_nanos(34_000_000_000));
        assert!(cache.refresh(&backend, now + Duration::from_secs(33), &mut projected));
        assert!(projected.station_motion().is_empty());
    }

    #[test]
    fn future_publication_and_backwards_display_time_are_not_cached_as_fresh() {
        let now = Instant::now();
        let mut backend = live_view(now);
        Arc::make_mut(&mut backend).latest_publication_monotonic =
            Some(eew_domain::MonotonicTimestamp::from_nanos(0));
        let mut cache = ProjectionCache::default();
        let mut projected = Projected::default();
        assert!(cache.refresh(&backend, now, &mut projected));
        assert!(projected.station_motion().is_empty());
        assert_eq!(cache.repaint_after(now), Some(Duration::from_secs(1)));
        assert!(cache.refresh(&backend, now + Duration::from_secs(1), &mut projected));
        assert_eq!(projected.station_motion().len(), 1);
        assert!(cache.refresh(&backend, now - Duration::from_millis(1), &mut projected));
        assert!(projected.station_motion().is_empty());
        assert_eq!(
            cache.repaint_after(now - Duration::from_millis(1)),
            Some(Duration::from_millis(1))
        );
    }
}
