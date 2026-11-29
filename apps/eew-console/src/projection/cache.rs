//! Reuse immutable projection until its inputs or original display lease change.

use super::{Projected, archive_shaking_cut_unavailable, live};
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
        // Replay clocks affect presentation, which reads BackendView directly.
        // Only live projection uses publication clocks to withhold old bodies.
        let replay = matches!(
            backend.mode,
            Some(eew_protocol::BackendMode::OfflineDemo | eew_protocol::BackendMode::ArchiveReplay)
        );
        let unchanged = self.input.as_ref().is_some_and(|prior| {
            Arc::ptr_eq(&prior.products, &backend.products)
                && prior.mode == backend.mode
                && prior.connection == backend.connection
                && prior.stream_epoch == backend.stream_epoch
                && prior.service_instance_id == backend.service_instance_id
                && (replay
                    || (prior.clock == backend.clock
                        && prior.latest_publication_monotonic
                            == backend.latest_publication_monotonic
                        && prior.publication_received_at == backend.publication_received_at))
        });
        let time_valid = self.checked_at.is_some_and(|at| now >= at)
            && self.refresh_at.is_none_or(|at| now < at);
        let same_stream = self.input.as_ref().is_some_and(|prior| {
            prior.mode == backend.mode
                && prior.stream_epoch == backend.stream_epoch
                && prior.service_instance_id == backend.service_instance_id
        });
        self.input = Some(Arc::clone(backend));
        self.checked_at = Some(now);
        if unchanged && time_valid {
            return false;
        }
        let selected = projected.map_source.take();
        *projected = Projected::from_backend(backend, now);
        if same_stream {
            projected.map_source = selected.filter(|id| {
                archive_shaking_cut_unavailable(backend)
                    || projected
                        .source_predictions()
                        .iter()
                        .any(|p| &p.payload.source.product_id == id)
                    || (projected.is_live_shadow()
                        && backend.products.iter().any(|p| {
                            p.product_id.as_str() == id
                                && p.product_kind == eew_protocol::ProductKind::SourceRevision
                                && p.payload_schema_version
                                    == eew_products::source_v2::SourceRevisionV2::LIVE_SCHEMA
                                && p.lifecycle.is_current()
                        }))
            });
        }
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

    fn replay_clock(position_ns: u64) -> eew_protocol::ClockState {
        eew_protocol::ClockState {
            state: eew_protocol::ClockRunState::Running,
            observed_at_utc: eew_protocol::ProtocolTimestamp::parse("2026-10-15T00:00:00Z")
                .unwrap(),
            data_time_utc: None,
            replay_position_ns: Some(position_ns),
            clock_uncertainty_ns: u64::MAX,
            rate: eew_protocol::Rate::ORIGINAL,
        }
    }

    #[test]
    fn replay_clock_updates_reuse_populated_projection_without_allocations() {
        for mode in [
            eew_protocol::BackendMode::OfflineDemo,
            eew_protocol::BackendMode::ArchiveReplay,
        ] {
            let now = Instant::now();
            let backend = Arc::new(BackendView {
                mode: Some(mode),
                connection: Connection::Compatible,
                clock: Some(replay_clock(0)),
                products: super::super::bundled_envelopes_for_tests(eew_backend::DURATION_NS)
                    .into(),
                publication_received_at: now,
                ..Default::default()
            });
            let mut cache = ProjectionCache::default();
            let mut projected = Projected::default();
            assert!(cache.refresh(&backend, now, &mut projected));
            let original_grid = projected.grid().unwrap().clone();
            let updates: Vec<_> = (1..=50)
                .map(|n| {
                    let mut next = backend.as_ref().clone();
                    next.clock = Some(replay_clock(n * 100_000_000));
                    next.latest_publication_monotonic =
                        Some(eew_domain::MonotonicTimestamp::from_nanos(n * 100_000_000));
                    next.publication_received_at = now + Duration::from_millis(n * 100);
                    Arc::new(next)
                })
                .collect();
            let mut refreshes = 0;
            let counts = allocation_counter::measure(|| {
                for next in &updates {
                    refreshes += usize::from(cache.refresh(
                        next,
                        next.publication_received_at,
                        &mut projected,
                    ));
                    std::hint::black_box(&projected);
                }
            });
            assert_eq!(
                (refreshes, counts.count_total, counts.bytes_total),
                (0, 0, 0),
                "{mode:?}: unchanged replay bodies must not be decoded on clock updates"
            );
            assert_eq!(projected.grid(), Some(&original_grid));
            assert!(Arc::ptr_eq(&backend.products, &updates[49].products));
            assert_eq!(
                cache.repaint_after(updates[49].publication_received_at),
                None
            );
        }
    }

    #[test]
    fn live_clock_updates_refresh_without_renewing_original_motion_lease() {
        let now = Instant::now();
        let mut backend = live_view(now);
        let original = backend.products[0].clone();
        let mut cache = ProjectionCache::default();
        let mut projected = Projected::default();
        assert!(cache.refresh(&backend, now, &mut projected));
        assert_eq!(projected.station_motion().len(), 1);
        Arc::make_mut(&mut backend).clock = Some(replay_clock(1));
        assert!(cache.refresh(&backend, now + Duration::from_secs(29), &mut projected));
        assert_eq!(projected.station_motion().len(), 1);
        assert_eq!(
            cache.repaint_after(now + Duration::from_secs(29)),
            Some(Duration::from_secs(1))
        );
        Arc::make_mut(&mut backend).clock = Some(replay_clock(2));
        assert!(cache.refresh(&backend, now + Duration::from_secs(30), &mut projected));
        assert!(projected.station_motion().is_empty());
        assert_eq!(backend.products[0], original);
    }

    #[test]
    fn replay_reuse_still_invalidates_on_identity_connection_mode_and_product_changes() {
        let now = Instant::now();
        let mut backend = Arc::new(BackendView {
            mode: Some(eew_protocol::BackendMode::ArchiveReplay),
            connection: Connection::Compatible,
            products: super::super::bundled_envelopes_for_tests(eew_backend::DURATION_NS).into(),
            ..Default::default()
        });
        let mut cache = ProjectionCache::default();
        let mut projected = Projected::default();
        assert!(cache.refresh(&backend, now, &mut projected));
        Arc::make_mut(&mut backend).stream_epoch = Some("epoch.rebuilt".to_owned());
        assert!(cache.refresh(&backend, now, &mut projected));
        Arc::make_mut(&mut backend).service_instance_id = Some("service.restarted".to_owned());
        assert!(cache.refresh(&backend, now, &mut projected));
        Arc::make_mut(&mut backend).connection = Connection::Disconnected { since: now };
        assert!(cache.refresh(&backend, now, &mut projected));
        Arc::make_mut(&mut backend).mode = Some(eew_protocol::BackendMode::OfflineDemo);
        assert!(cache.refresh(&backend, now, &mut projected));
        Arc::make_mut(&mut backend).products = backend.products.to_vec().into();
        assert!(cache.refresh(&backend, now, &mut projected));
    }

    #[test]
    fn archive_shaking_is_unavailable_until_the_projection_receives_a_coherent_cut() {
        use eew_protocol::ProductKind;

        let now = Instant::now();
        let mut original_field = super::super::bundled_envelopes_for_tests(6_000_000_000)
            .into_iter()
            .find(|product| {
                product.payload_schema_version
                    == eew_products::ground_motion::GroundMotionGrid::SCHEMA
            })
            .unwrap();
        let field_id = original_field.product_id.clone();
        original_field.payload["product_id"] = serde_json::json!(field_id.as_str());
        let mut backend = Arc::new(BackendView {
            mode: Some(eew_protocol::BackendMode::ArchiveReplay),
            connection: Connection::Compatible,
            clock: Some(replay_clock(6_000_000_000)),
            products: vec![original_field].into(),
            ..Default::default()
        });
        let original = Arc::clone(&backend.products);
        let mut cache = ProjectionCache::default();
        let mut projected = Projected::default();
        assert!(cache.refresh(&backend, now, &mut projected));
        let offered = |view: &Projected| {
            crate::field_ui::fields(view)
                .iter()
                .any(|field| field.id() == field_id.as_str())
        };
        assert!(offered(&projected));

        for connection in [
            Connection::Disconnected { since: now },
            Connection::Resnapshotting,
            Connection::CatchingUp,
        ] {
            Arc::make_mut(&mut backend).connection = connection;
            assert!(cache.refresh(&backend, now, &mut projected));
            assert!(!offered(&projected));
            assert!(projected.legacy_motion_for(crate::Measure::Pga).is_none());
            assert!(projected.direct_nowcasts().is_empty());
            assert!(projected.source_predictions().is_empty());
            let held = projected
                .current()
                .into_iter()
                .find(|product| product.product_id == field_id)
                .unwrap();
            assert_eq!(held.kind, ProductKind::GroundMotionGrid);
            assert!(!held.drawn);
            assert!(held.display_withheld_reason.is_some());
            assert_eq!(projected.display_withheld_count(), 0);
            assert!(Arc::ptr_eq(&original, &backend.products));
        }
        Arc::make_mut(&mut backend).connection = Connection::Compatible;
        assert!(cache.refresh(&backend, now, &mut projected));
        assert!(offered(&projected));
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
