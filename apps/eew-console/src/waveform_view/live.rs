//! Operator inspection of recent retained raw samples from an attached backend.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use eew_backend::{
    FEED_HEALTH_SCHEMA, FeedHealth, LinkState, Representation, WaveformViewport,
    live_station::{
        count_window::Lane,
        view::{Channel, Health},
    },
};

use eew_protocol::{LineageReference, Sha256Hex};

use super::{MarkerProjection, TimeScope, Trace, utc_label};
use crate::{Console, client::BackendView, nanos_points, requests::LIVE_REFRESH_INTERVAL, theme};

const WINDOW_NANOS: i64 = 30_000_000_000;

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
    pub(crate) fn select(&mut self, source: &str) {
        self.selected = Some(source.to_owned());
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
            if let Some(remaining) = LIVE_REFRESH_INTERVAL.checked_sub(elapsed)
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

fn latest_window(end: i64) -> Window {
    (end.saturating_sub(WINDOW_NANOS), end)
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
pub(crate) fn receipt_remaining(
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

fn show_custody(
    ui: &mut egui::Ui,
    active_transport_session: Option<&str>,
    channel: &Channel,
    capture_parents: &[LineageReference],
) {
    theme::stacked_field(
        ui,
        "Active transport session",
        active_transport_session.unwrap_or("Unavailable"),
    );
    ui.strong("Latest admitted channel receipt");
    theme::stacked_field(ui, "Receipt transport session", &channel.transport_session);
    theme::stacked_field(ui, "Capture record", &channel.capture_record_id);
    theme::stacked_field(
        ui,
        "Host receipt UTC",
        &utc_label(channel.receipt_utc.utc().unix_nanos()),
    );

    ui.strong("Capture parents in displayed window");
    if capture_parents.is_empty() {
        ui.label("Unavailable");
    } else {
        egui::ScrollArea::vertical()
            .id_salt("window capture parents")
            .max_height(160.0)
            .show(ui, |ui| {
                for parent in capture_parents {
                    theme::stacked_field(ui, "Capture record", parent.id.as_str());
                    let digest = parent.sha256.map(Sha256Hex::to_hex);
                    theme::stacked_field(
                        ui,
                        "Chunk SHA-256",
                        digest.as_deref().unwrap_or("Unavailable"),
                    );
                }
            });
    }
}

fn show_count_window(
    ui: &mut egui::Ui,
    projected: &crate::projection::Projected,
    lane: &Lane,
    channel: &Channel,
    backend: &BackendView,
    receiving: bool,
) {
    egui::CollapsingHeader::new("Count detector").show(ui, |ui| {
        let Some(frame) = lane.last_completed.as_ref().filter(|frame| {
            receiving
                && frame.matches_channel(channel)
                && backend
                    .latest_publication_monotonic
                    .is_some_and(|published| frame.detector_input_completed_monotonic <= published)
        }) else {
            ui.label("No current completed detector window");
            return;
        };
        ui.strong("Last completed detector window");
        ui.label(format!(
            "Sample UTC {} to {} (exclusive)",
            utc_label(frame.start_utc.unix_nanos()),
            utc_label(frame.end_exclusive_utc.unix_nanos()),
        ));
        ui.label(format!(
            "{} samples offered · {} opening tests",
            frame.samples_offered, frame.opening_tests
        ));
        if let Some(startup) = crate::station_monitor::detector_startup_text(frame) {
            ui.label(startup);
        }
        if let Some(ratio) = crate::station_monitor::detector_ratio_text(frame) {
            ui.label(ratio);
        }
        let batch = projected.regional_count_batch(&lane.canonical_source, frame);
        let disposition = batch.and_then(|batch| batch.latest.disposition.as_ref());
        if let Some(explanation) =
            crate::station_monitor::count_window_explanation(disposition, frame)
        {
            ui.label(explanation);
        }
        theme::stacked_field(
            ui,
            "Window capture record",
            frame.capture_record_id.as_str(),
        );
        if frame.capture_record_id.as_str() != channel.capture_record_id {
            theme::stacked_field(
                ui,
                "Latest channel intake record",
                &channel.capture_record_id,
            );
        }
        theme::stacked_field(
            ui,
            "Window metadata epoch",
            &frame.metadata_epoch_sha256.to_hex(),
        );
        if let Some(batch) = batch
            && (!batch.earlier_refusals.is_empty() || batch.earlier_refusals_truncated)
        {
            ui.collapsing("Earlier count refusals in this update", |ui| {
                for earlier in &batch.earlier_refusals {
                    let observation = &earlier.observation;
                    if let Some(explanation) = crate::station_monitor::count_window_explanation(
                        earlier.disposition.as_ref(),
                        observation,
                    ) {
                        ui.label(explanation);
                    }
                    ui.label(format!(
                        "Sample UTC {} to {} (exclusive)",
                        utc_label(observation.start_utc.unix_nanos()),
                        utc_label(observation.end_exclusive_utc.unix_nanos()),
                    ));
                    theme::stacked_field(
                        ui,
                        "Window capture record",
                        observation.capture_record_id.as_str(),
                    );
                }
                if batch.earlier_refusals_truncated {
                    ui.label("Some earlier refusals unavailable in this cut");
                }
            });
        }
    });
}

pub(crate) fn show(console: &mut Console, ui: &mut egui::Ui, now: Instant) {
    ui.horizontal(|ui| {
        ui.heading("Live waveforms");
        super::display_filter_toggle(ui, &mut console.requests.display_filter);
    });
    ui.label(format!(
        "Experimental station input · {} · host clock unqualified",
        super::drawn_counts(console.requests.display_filter)
    ));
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
    let support = console.projected.live_waveform_channel(source);
    let latest_end = if backend.live_waveform_support_advertised {
        support.map(|c| c.end_exclusive_utc.unix_nanos())
    } else {
        Some(channel.sample_end_utc.unix_nanos())
    };
    let retained = console
        .projected
        .viewport_with_capture_parents(source)
        .filter(|(viewport, _)| {
            viewport.representation == Representation::RawCounts
                && viewport.units.as_deref() == Some("counts")
        });
    if let Some((window, repaint_after)) =
        latest_end.and_then(|end| live.request_window(backend, source, latest_window(end), now))
    {
        if let Some(delay) = repaint_after {
            ui.ctx().request_repaint_after(delay);
        }
        let wanted = console.requests.display_filter;
        if console.requests.viewports(
            &console.client,
            backend,
            std::slice::from_ref(source),
            window,
            nanos_points(ui.available_width()),
            |_, points| {
                (
                    retained.is_some_and(|(viewport, _)| {
                        viewport_window(viewport) == window
                            && viewport.envelope_bin_count.is_none_or(|n| n >= points)
                            && super::matches_display_filter(viewport, wanted)
                    }),
                    support.map(|c| c.retained_revision),
                )
            },
        ) {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
    }
    let remaining = if let Some(station) = regional {
        crate::station_monitor::receipt_remaining(backend, station, channel, now)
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
    if let Some(lane) = console.projected.regional_count_lane(source) {
        show_count_window(
            ui,
            &console.projected,
            lane,
            channel,
            backend,
            remaining.is_some(),
        );
    }
    let Some((viewport, capture_parents)) = retained else {
        if backend.waveform_viewport_supported {
            ui.label(if backend.connection.is_current() && latest_end.is_none() {
                "No retained original counts for this channel."
            } else if backend.connection.is_current() {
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
    } else if Some(window) != latest_end.map(latest_window) {
        "Last observed waveform · waiting for latest admitted window"
    } else {
        "Last received viewport for the retained window"
    });
    ui.label(format!(
        "Requested UTC {} to {} (exclusive). Shaded gaps show intervals without returned samples.",
        utc_label(window.0),
        utc_label(window.1),
    ));
    if let Some(station) = regional {
        let active_transport_session = station
            .active_transport_session
            .as_deref()
            .filter(|_| backend.connection.is_current());
        egui::CollapsingHeader::new("Capture records").show(ui, |ui| {
            show_custody(ui, active_transport_session, channel, capture_parents);
        });
    }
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
    use crate::{
        View,
        client::Connection,
        projection::{Projected, authored_motion_fixture, development_station_health_for_tests},
    };
    use eew_backend::waveform::{SampleRun, ViewportRequest, build_viewport};
    use eew_domain::{MonotonicTimestamp, UtcTimestamp};
    use eew_protocol::{LineageKind, OpaqueId, ProductEnvelope, Revision};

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

    fn capture_parent(id: &str, sha256: &str) -> LineageReference {
        LineageReference {
            kind: LineageKind::CaptureSegment,
            id: OpaqueId::new("capture_record_id", id).unwrap(),
            sha256: Some(Sha256Hex::parse(sha256).unwrap()),
        }
    }

    fn viewport_envelope(
        source: &str,
        starts: &[i64],
        parents: &[LineageReference],
    ) -> ProductEnvelope {
        let at_second = |second| UtcTimestamp::from_unix_nanos(second * 1_000_000_000).unwrap();
        let runs = starts
            .iter()
            .map(|&second| SampleRun {
                start_utc: at_second(second),
                sample_rate_hz: 100.0,
                values: vec![1.0; 100],
            })
            .collect::<Vec<_>>();
        let request = ViewportRequest {
            canonical_source: source.to_owned(),
            representation: Representation::RawCounts,
            start_utc: at_second(12),
            end_exclusive_utc: at_second(42),
            maximum_points: 300,
            display_filter: None,
        };
        let viewport = build_viewport(&request, &runs, None).unwrap();
        let fixture = development_station_health_for_tests();
        let mut envelope = eew_backend::scenario::viewport_envelope(
            &fixture.producer,
            fixture.created_utc,
            &format!("viewport.{source}"),
            Revision::FIRST,
            &viewport,
        )
        .unwrap();
        envelope.lineage.extend_from_slice(parents);
        envelope
    }

    fn custody_text(
        active_session: Option<&str>,
        channel: &Channel,
        parents: &[LineageReference],
    ) -> String {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut text = String::new();
        for _ in 0..2 {
            let frame = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    show_custody(ui, active_session, channel, parents);
                });
            });
            if let Some(tree) = frame.platform_output.accesskit_update {
                text = tree
                    .nodes
                    .iter()
                    .flat_map(|(_, node)| [node.label(), node.value()])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
            }
        }
        text
    }

    #[test]
    fn motion_input_action_selects_the_original_channel_in_live_and_replay() {
        use eew_protocol::BackendMode;

        let prior = "FDSN:XF_DIF01_00_H_H_Z";
        let source = "FDSN:XF_DIF01_00_H_H_E";
        let mut motion = authored_motion_fixture();
        motion.payload["inputs"][2]["canonical_source"] = source.into();
        let gap = viewport_envelope(source, &[39, 41], &[]);
        let root = tempfile::tempdir().unwrap();
        let endpoint = root.path().join("motion-waveform.sock");
        for mode in [BackendMode::LiveShadow, BackendMode::ArchiveReplay] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            ctx.enable_accesskit();
            ctx.style_mut(|style| style.animation_time = 0.0);
            let mut console = Console::new(&ctx, endpoint.to_string_lossy().into_owned(), false);
            console.backend = std::sync::Arc::new(BackendView {
                connection: Connection::Compatible,
                mode: Some(mode),
                ..Default::default()
            });
            console.projected = Projected::from_envelopes(&[motion.clone(), gap.clone()]);
            console.view = View::Stations;
            console.selected_motion = Some(motion.product_id.clone());
            console.selected_channel = Some(prior.to_owned());
            console.live_waveform.select(prior);
            let retained = console.projected.viewport(source).unwrap().clone();
            assert!(retained.gaps.iter().any(|gap| {
                gap.start_unix_nanos == 40_000_000_000
                    && gap.end_exclusive_unix_nanos == 41_000_000_000
            }));

            let render = |console: &mut Console, events| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(960.0, 1_800.0),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| console.inspector_panel(ui));
                    },
                )
                .platform_output
                .accesskit_update
                .unwrap()
            };
            let button = |tree: &accesskit::TreeUpdate, label: &str| {
                tree.nodes
                    .iter()
                    .find_map(|(id, node)| (node.label() == Some(label)).then_some(*id))
                    .unwrap()
            };
            let click = |target| {
                vec![egui::Event::AccessKitActionRequest(
                    accesskit::ActionRequest {
                        action: accesskit::Action::Click,
                        target,
                        data: None,
                    },
                )]
            };
            let collapsed = render(&mut console, Vec::new());
            let open = render(
                &mut console,
                click(button(&collapsed, "Original window and inputs")),
            );
            let input = button(&open, &format!("Open waveform {source}"));
            drop(render(&mut console, click(input)));
            assert_eq!(console.view, View::Waveforms);
            assert_eq!(console.selected_channel.as_deref(), Some(source));
            assert_eq!(console.live_waveform.selected.as_deref(), Some(source));
            assert!(console.reveal_waveform_channel);
            assert_eq!(console.projected.viewport(source), Some(&retained));
        }
    }

    #[test]
    fn warm_waveform_custody_reports_both_parents_and_the_independent_latest_receipt() {
        let mut channel = health().channels.remove(0);
        channel.transport_session = "warm.successor.session".to_owned();
        channel.capture_record_id = "latest.admitted.record".to_owned();
        let predecessor = capture_parent("predecessor.record", &"a".repeat(64));
        let successor = capture_parent("successor.record", &"b".repeat(64));
        let originals = [predecessor, successor];
        let source = &channel.canonical_source;
        let envelope = viewport_envelope(source, &[39, 41], &originals);
        let projected = Projected::from_envelopes(&[envelope]);
        let (viewport, parents) = projected.viewport_with_capture_parents(source).unwrap();
        assert_eq!(projected.viewport(source), Some(viewport));
        assert_eq!(viewport.input_sample_count, 200);
        assert_eq!(viewport.gaps.len(), 2);
        assert_eq!(viewport.gaps[1].start_unix_nanos, 40_000_000_000);
        assert_eq!(viewport.gaps[1].end_exclusive_unix_nanos, 41_000_000_000);
        assert_eq!(parents, &originals);

        let text = custody_text(Some(&channel.transport_session), &channel, parents);
        for expected in [
            "Latest admitted channel receipt",
            "Capture parents in displayed window",
            "Host receipt UTC",
            "warm.successor.session",
            "latest.admitted.record",
            "predecessor.record",
            "successor.record",
            &"a".repeat(64),
            &"b".repeat(64),
        ] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!text.contains("session.open"), "{text}");
    }

    #[test]
    fn cold_waveform_custody_reports_only_the_selected_fresh_parent() {
        let mut channel = health().channels.remove(0);
        channel.transport_session = "cold.new.session".to_owned();
        channel.capture_record_id = "cold.fresh.record".to_owned();
        let source = &channel.canonical_source;
        let other = viewport_envelope(
            "FDSN:XF_DIF01_00_H_H_E",
            &[39],
            &[capture_parent("unrelated.channel.record", &"c".repeat(64))],
        );
        let awaiting = Projected::from_envelopes(std::slice::from_ref(&other));
        assert!(awaiting.viewport_with_capture_parents(source).is_none());

        let fresh = [capture_parent(&channel.capture_record_id, &"d".repeat(64))];
        let response = viewport_envelope(source, &[41], &fresh);
        let projected = Projected::from_envelopes(&[other, response]);
        let (viewport, parents) = projected.viewport_with_capture_parents(source).unwrap();
        assert_eq!(projected.viewport(source), Some(viewport));
        assert_eq!(viewport.input_sample_count, 100);
        assert_eq!(viewport.gaps.len(), 1);
        assert_eq!(viewport.gaps[0].end_exclusive_unix_nanos, 41_000_000_000);
        assert_eq!(parents, &fresh);

        let text = custody_text(Some(&channel.transport_session), &channel, parents);
        for expected in ["cold.new.session", "cold.fresh.record", &"d".repeat(64)] {
            assert!(text.contains(expected), "{text}");
        }
        assert!(!text.contains("unrelated.channel.record"), "{text}");
        assert!(!text.contains("predecessor.record"), "{text}");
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
        let original = latest_window(channel.sample_end_utc.unix_nanos());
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
            ui.request_window(&backend, source, next, now + LIVE_REFRESH_INTERVAL),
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
