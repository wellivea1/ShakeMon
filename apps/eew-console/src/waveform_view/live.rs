//! Operator inspection of recent retained raw samples from an attached backend.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use eew_backend::{
    FEED_HEALTH_SCHEMA, FeedHealth, LinkState, Representation, WaveformViewport,
    live_station::view::{Channel, Health},
};

use super::{MarkerProjection, TimeScope, Trace, utc_label};
use crate::{Console, client::BackendView, nanos_points};

const WINDOW_NANOS: i64 = 30_000_000_000;
const REFRESH_INTERVAL: Duration = Duration::from_millis(500);

type Window = (i64, i64);

#[derive(Default)]
pub(crate) struct LiveWaveform {
    selected: Option<String>,
    request: Option<Refresh>,
}

struct Refresh {
    generation: u64,
    source: String,
    window: Window,
    chosen_at: Instant,
}

impl LiveWaveform {
    pub(crate) fn select(&mut self, source: String) {
        self.selected = Some(source);
    }

    /// Keep one replaceable viewport intent per selected channel. Bursts of
    /// admitted samples are coalesced to the most recent published window.
    fn request_window(
        &mut self,
        backend: &BackendView,
        source: &str,
        latest: Window,
        now: Instant,
    ) -> Option<(Window, Option<Duration>)> {
        if !backend.waveform_viewport_supported {
            return None;
        }
        let generation = backend.coherent_replay_generation()?;
        if let Some(prior) = &self.request
            && prior.generation == generation
            && prior.source == source
        {
            if latest == prior.window {
                return Some((prior.window, None));
            }
            let elapsed = now.saturating_duration_since(prior.chosen_at);
            if let Some(remaining) = REFRESH_INTERVAL.checked_sub(elapsed)
                && !remaining.is_zero()
            {
                return Some((prior.window, Some(remaining)));
            }
        }
        self.request = Some(Refresh {
            generation,
            source: source.to_owned(),
            window: latest,
            chosen_at: now,
        });
        Some((latest, None))
    }
}

fn latest_window(channel: &Channel) -> Window {
    let end = channel.sample_end_utc.unix_nanos();
    ((end - WINDOW_NANOS).max(0), end)
}

fn viewport_window(viewport: &WaveformViewport) -> Window {
    (
        viewport.requested_start_unix_nanos,
        viewport.requested_end_exclusive_unix_nanos,
    )
}

/// The station census counts only deliveries from one active transport
/// session, but names no session. Each reported channel is a possible witness
/// only if it was still inside the lease when the station state was observed.
fn delivering_session<'a>(health: &'a Health, feed: Option<&FeedHealth>) -> Option<&'a str> {
    let feed = feed?;
    if feed.feed_id != "development.station"
        || feed.schema_version != FEED_HEALTH_SCHEMA
        || feed.link_state != LinkState::Connected
        || feed.stations.delivering == 0
        || usize::try_from(feed.stations.named).ok()? != health.configured_sources.len()
    {
        return None;
    }
    let mut possible_counts = BTreeMap::new();
    for channel in &health.channels {
        if health
            .observed
            .monotonic
            .nanos()
            .checked_sub(channel.receipt_monotonic.nanos())
            .is_some_and(|age| age <= health.receipt_stale_after_nanos)
        {
            *possible_counts
                .entry(channel.transport_session.as_str())
                .or_insert(0) += 1;
        }
    }
    let mut possible_sessions = possible_counts
        .into_iter()
        .filter_map(|(session, count)| (count >= feed.stations.delivering).then_some(session));
    let identified = possible_sessions.next()?;
    possible_sessions.next().is_none().then_some(identified)
}

/// Expire retained data from the backend's original receipt boundary. Local
/// elapsed time only schedules and clears presentation freshness.
fn receipt_remaining(
    backend: &BackendView,
    health: &Health,
    feed: Option<&FeedHealth>,
    channel: &Channel,
    now: Instant,
) -> Option<Duration> {
    if !backend.connection.is_current()
        || !backend.waveform_viewport_supported
        || health.transport_link != LinkState::Connected
        || health.finished
        || health.failure_category.is_some()
        || health.processing.failure.is_some()
        || delivering_session(health, feed) != Some(channel.transport_session.as_str())
    {
        return None;
    }
    let published = backend.latest_publication_monotonic?;
    if published < health.observed.monotonic {
        return None;
    }
    let source_now = backend.publication_monotonic_at(now)?;
    let age = source_now.checked_sub(channel.receipt_monotonic.nanos())?;
    let remaining = health.receipt_stale_after_nanos.checked_sub(age)?;
    (remaining > 0).then(|| Duration::from_nanos(remaining))
}

pub(crate) fn show(console: &mut Console, ui: &mut egui::Ui, now: Instant) {
    ui.heading("Live waveforms");
    ui.label("Experimental station input · raw counts · host clock unqualified");
    let backend = &console.backend;
    let unsupported = "The backend has not advertised live waveform reads.";
    let monitor = console.projected.regional_station_monitor();
    let fixed = console.projected.development_station_health();
    let configured: Vec<_> = if let Some(monitor) = monitor {
        monitor
            .stations
            .iter()
            .flat_map(|station| &station.health.configured_sources)
            .collect()
    } else {
        fixed
            .into_iter()
            .flat_map(|health| &health.configured_sources)
            .collect()
    };
    let live = &mut console.live_waveform;
    if live
        .selected
        .as_ref()
        .is_none_or(|selected| !configured.contains(&selected))
    {
        let first_admitted = if let Some(monitor) = monitor {
            monitor
                .stations
                .iter()
                .find_map(|station| station.health.channels.first())
        } else {
            fixed.and_then(|health| health.channels.first())
        };
        live.selected = first_admitted
            .map(|channel| &channel.canonical_source)
            .or_else(|| configured.first().copied())
            .cloned();
    }
    if !configured.is_empty() {
        egui::ComboBox::from_label("Live channel")
            .selected_text(live.selected.as_deref().unwrap_or("Select a channel"))
            .show_ui(ui, |ui| {
                for source in configured {
                    ui.selectable_value(&mut live.selected, Some(source.clone()), source);
                }
            });
    }

    let regional = live.selected.as_ref().and_then(|source| {
        monitor?
            .stations
            .iter()
            .find(|station| station.health.configured_sources.contains(source))
    });
    let health = regional.map(|station| &station.health).or(fixed);
    let Some(channel) = health.and_then(|health| {
        health
            .channels
            .iter()
            .find(|channel| Some(&channel.canonical_source) == live.selected.as_ref())
    }) else {
        ui.label(if backend.waveform_viewport_supported {
            "Waiting for admitted live channel samples."
        } else {
            unsupported
        });
        return;
    };
    let source = &channel.canonical_source;
    let latest = latest_window(channel);
    let retained = console.projected.viewport(source).filter(|viewport| {
        viewport.representation == Representation::RawCounts
            && viewport.units.as_deref() == Some("counts")
    });
    if let Some((window, repaint_after)) = live.request_window(backend, source, latest, now) {
        if let Some(delay) = repaint_after {
            ui.ctx().request_repaint_after(delay);
        }
        if console.requests.viewports(
            &console.client,
            backend,
            std::slice::from_ref(source),
            window,
            nanos_points(ui.available_width()),
            |_| retained.is_some_and(|viewport| viewport_window(viewport) == window),
        ) {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
    }
    let remaining = if let Some(station) = regional {
        backend
            .waveform_viewport_supported
            .then(|| crate::station_monitor::receipt_age(backend, station, channel, now))
            .flatten()
            .and_then(|age| {
                Duration::from_nanos(station.health.receipt_stale_after_nanos).checked_sub(age)
            })
            .filter(|delay| !delay.is_zero())
    } else {
        health.and_then(|health| {
            receipt_remaining(backend, health, console.projected.feed(), channel, now)
        })
    };
    if let Some(delay) = remaining {
        ui.ctx().request_repaint_after(delay);
    }
    if !backend.waveform_viewport_supported {
        ui.label(unsupported);
    }
    let Some(viewport) = retained else {
        if backend.waveform_viewport_supported {
            ui.label(if backend.connection.is_current() {
                "No raw waveform viewport received for this channel."
            } else {
                "Backend connection interrupted. No last observed waveform."
            });
        }
        return;
    };
    let window = viewport_window(viewport);
    ui.label(if remaining.is_none() {
        "Last observed waveform · live input stale or unavailable"
    } else if window != latest {
        "Last observed waveform · waiting for latest admitted window"
    } else {
        "Latest admitted waveform window"
    });
    ui.label(format!(
        "Requested UTC {} to {} (exclusive). Shaded gaps show intervals without returned samples.",
        utc_label(window.0),
        utc_label(window.1),
    ));
    super::show(
        ui,
        &[Trace {
            canonical_source: source,
            viewport,
        }],
        &MarkerProjection::default(),
        TimeScope::Live,
        &mut live.selected,
        &mut false,
        None,
    );
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::{client::Connection, projection::development_station_health_for_tests};
    use eew_domain::{MonotonicTimestamp, UtcTimestamp};

    fn health() -> Health {
        let original = development_station_health_for_tests();
        let mut health: Health = serde_json::from_value(original.payload).unwrap();
        health.finished = false;
        health.transport_link = LinkState::Connected;
        health.failure_category = None;
        health.channels.push(Channel {
            canonical_source: health.configured_sources[0].clone(),
            provider: "authored".to_owned(),
            endpoint: "authored.local".to_owned(),
            transport_session: "authored.session".to_owned(),
            capture_record_id: "original.1".to_owned(),
            payload_sha256: "a".repeat(64),
            snapshot_sha256: "b".repeat(64),
            epoch_sha256: "c".repeat(64),
            latitude_degrees: 60.0,
            longitude_degrees: -150.0,
            elevation_meters: 10.0,
            sample_start_utc: UtcTimestamp::from_unix_nanos(40_000_000_000).unwrap(),
            sample_end_utc: UtcTimestamp::from_unix_nanos(42_000_000_000).unwrap(),
            receipt_utc: health.observed.utc,
            receipt_monotonic: MonotonicTimestamp::from_nanos(8),
            evidence_class: eew_domain::EvidenceClass::SyntheticFaultInjection,
        });
        health.validate().unwrap();
        health
    }

    fn feed(named: u32, delivering: u32) -> FeedHealth {
        FeedHealth {
            feed_id: "development.station".to_owned(),
            link_state: LinkState::Connected,
            stations: eew_backend::StationCensus {
                named,
                delivering,
                degraded: delivering,
                silent: named - delivering,
            },
            ..FeedHealth::bundled()
        }
    }

    #[test]
    fn only_coherent_advertisement_can_choose_a_live_viewport_window() {
        let now = Instant::now();
        let channel = &health().channels[0];
        let source = &channel.canonical_source;
        let mut backend = BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: Connection::Compatible,
            ..Default::default()
        };
        let mut ui = LiveWaveform::default();
        let original = latest_window(channel);
        assert_eq!(original, (12_000_000_000, 42_000_000_000));
        assert_eq!(ui.request_window(&backend, source, original, now), None);
        backend.waveform_viewport_supported = true;
        assert_eq!(
            ui.request_window(&backend, source, original, now),
            Some((original, None))
        );
        let next = (13_000_000_000, 43_000_000_000);
        assert_eq!(
            ui.request_window(&backend, source, next, now + Duration::from_millis(125)),
            Some((original, Some(Duration::from_millis(375))))
        );
        assert_eq!(
            ui.request_window(&backend, source, next, now + REFRESH_INTERVAL),
            Some((next, None))
        );
        backend.connection = Connection::Connecting;
        assert_eq!(ui.request_window(&backend, source, next, now), None);
    }

    #[test]
    fn receipt_lease_expires_while_compatible_and_cannot_be_restored_by_a_quiet_heartbeat() {
        let now = Instant::now();
        let mut health = health();
        health.receipt_stale_after_nanos = 50;
        let feed = Some(&feed(1, 1));
        let mut backend = BackendView {
            connection: Connection::Compatible,
            waveform_viewport_supported: true,
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(18)),
            publication_received_at: now,
            ..Default::default()
        };
        let channel = &health.channels[0];
        assert_eq!(
            receipt_remaining(&backend, &health, feed, channel, now),
            Some(Duration::from_nanos(40))
        );
        let deadline = now + Duration::from_nanos(40);
        assert_eq!(
            receipt_remaining(&backend, &health, feed, channel, deadline),
            None
        );
        backend.latest_publication_monotonic = Some(MonotonicTimestamp::from_nanos(58));
        backend.publication_received_at = deadline;
        assert_eq!(
            receipt_remaining(&backend, &health, feed, channel, deadline),
            None
        );
        backend.latest_publication_monotonic = Some(MonotonicTimestamp::from_nanos(9));
        assert_eq!(
            receipt_remaining(&backend, &health, feed, channel, deadline),
            None
        );
        backend.latest_publication_monotonic = Some(MonotonicTimestamp::from_nanos(18));
        health.transport_link = LinkState::Reconnecting;
        assert_eq!(
            receipt_remaining(&backend, &health, feed, &health.channels[0], deadline),
            None
        );
    }

    #[test]
    fn connected_successor_requires_delivery_evidence_for_the_selected_channel() {
        let now = Instant::now();
        let backend = BackendView {
            connection: Connection::Compatible,
            waveform_viewport_supported: true,
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(12)),
            publication_received_at: now,
            ..Default::default()
        };
        let mut health = health();
        let age_if_current = |health: &Health, feed: Option<&FeedHealth>, index: usize| {
            receipt_remaining(&backend, health, feed, &health.channels[index], now)
        };

        // The predecessor's locally unexpired receipt is current while it is
        // the unique witness. A new connected transport may deliver nothing.
        assert!(age_if_current(&health, Some(&feed(1, 1)), 0).is_some());
        assert!(age_if_current(&health, Some(&feed(1, 0)), 0).is_none());
        assert!(age_if_current(&health, None, 0).is_none());

        let mut successor = health.channels[0].clone();
        successor.canonical_source = "FDSN:XF_DIF01_00_H_H_E".to_owned();
        successor.transport_session = "successor.session".to_owned();
        successor.receipt_monotonic = MonotonicTimestamp::from_nanos(10);
        health
            .configured_sources
            .push(successor.canonical_source.clone());
        health.channels.push(successor.clone());
        health.validate().unwrap();

        // One reported delivery cannot identify which of two plausible
        // sessions is active. Neither trace may use a fresh label.
        assert!(age_if_current(&health, Some(&feed(2, 1)), 0).is_none());
        assert!(age_if_current(&health, Some(&feed(2, 1)), 1).is_none());

        successor.canonical_source = "FDSN:XF_DIF01_00_H_H_N".to_owned();
        health
            .configured_sources
            .push(successor.canonical_source.clone());
        health.channels.push(successor);
        health.validate().unwrap();
        assert!(age_if_current(&health, Some(&feed(3, 2)), 0).is_none());
        assert!(age_if_current(&health, Some(&feed(3, 2)), 1).is_some());

        // Once the selected channel itself has a successor receipt, it can
        // regain freshness through the now-unambiguous station census.
        health.channels[0].transport_session = "successor.session".to_owned();
        health.channels[0].receipt_monotonic = MonotonicTimestamp::from_nanos(10);
        assert!(age_if_current(&health, Some(&feed(3, 3)), 0).is_some());
    }
}
