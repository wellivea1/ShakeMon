//! The regional Stations roster uses transport receipt time on the backend's monotonic clock.

use std::time::{Duration, Instant};

use eew_backend::{
    LinkState,
    live_station::{
        monitor::{Monitor, Station},
        view::{
            Channel, REGIONAL_JOURNAL_BYTE_LIMIT, REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED,
            REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
        },
    },
};

use crate::client::BackendView;

pub(crate) fn receipt_age(
    backend: &BackendView,
    station: &Station,
    channel: &Channel,
    now: Instant,
) -> Option<Duration> {
    if !backend.connection.is_current()
        || station.health.transport_link != LinkState::Connected
        || station.health.finished
        || station.health.failure_category.is_some()
        || station.health.processing.failure.is_some()
        || station.active_transport_session.as_deref() != Some(channel.transport_session.as_str())
        || backend.latest_publication_monotonic? < station.health.observed.monotonic
    {
        return None;
    }
    backend
        .publication_monotonic_at(now)?
        .checked_sub(channel.receipt_monotonic.nanos())
        .map(Duration::from_nanos)
}

pub(crate) fn receipt_remaining(
    backend: &BackendView,
    station: &Station,
    channel: &Channel,
    now: Instant,
) -> Option<Duration> {
    if !backend.waveform_viewport_supported {
        return None;
    }
    let age = receipt_age(backend, station, channel, now)?;
    Duration::from_nanos(station.health.receipt_stale_after_nanos)
        .checked_sub(age)
        .filter(|delay| !delay.is_zero())
}

fn latest_channel(station: &Station) -> Option<&Channel> {
    let active = station.active_transport_session.as_deref();
    station
        .health
        .channels
        .iter()
        .filter(|channel| Some(channel.transport_session.as_str()) == active)
        .max_by_key(|channel| channel.receipt_monotonic)
}

fn input_state(
    backend: &BackendView,
    station: &Station,
    has_current_receipt: bool,
    age: Option<Duration>,
    lease: Duration,
) -> &'static str {
    if !backend.connection.is_current() {
        return "Unavailable";
    }
    let health = &station.health;
    match health.failure_category.as_deref() {
        Some(REGIONAL_JOURNAL_BYTE_LIMIT) => return "Journal byte limit",
        Some(REGIONAL_JOURNAL_FREE_SPACE_RESERVE) => return "Journal free-space reserve",
        Some(REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED) => {
            return "Journal finalization unconfirmed";
        }
        _ => {}
    }
    if health.processing.failure.is_some() {
        return "Processing fault";
    }
    if health.failure_category.is_some() {
        return "Input fault";
    }
    if health.finished {
        return "Stopped";
    }
    match health.transport_link {
        LinkState::Connected => match age {
            Some(age) if age < lease => "Receiving",
            Some(_) => "Stale",
            None if has_current_receipt => "Receipt clock unavailable",
            None => "Awaiting input",
        },
        LinkState::Reconnecting => "Reconnecting",
        LinkState::Lost | LinkState::NotConfigured => "Unavailable",
    }
}

pub(crate) fn show(
    ui: &mut egui::Ui,
    backend: &BackendView,
    monitor: &Monitor,
    now: Instant,
) -> Option<String> {
    ui.heading("Regional station monitor");
    ui.label("Receipt age since verified transport input · host clock unqualified");
    let mut selected = None;
    egui::Grid::new("regional-station-monitor")
        .striped(true)
        .show(ui, |ui| {
            for heading in [
                "Station",
                "Input",
                "Receipt age",
                "Loss / discarded",
                "Waveform",
            ] {
                ui.strong(heading);
            }
            ui.end_row();
            for station in &monitor.stations {
                let latest = latest_channel(station);
                let age = latest.and_then(|channel| receipt_age(backend, station, channel, now));
                let lease = Duration::from_nanos(station.health.receipt_stale_after_nanos);
                let state = input_state(backend, station, latest.is_some(), age, lease);
                let identity = format!("{}.{}", station.network, station.station);
                ui.strong(&identity);
                ui.label(state);
                if let Some(age) = age {
                    ui.label(format!("{:.1} s", age.as_secs_f64()));
                    ui.ctx().request_repaint_after(Duration::from_secs(1));
                    if let Some(remaining) = lease.checked_sub(age).filter(|delay| !delay.is_zero())
                    {
                        ui.ctx().request_repaint_after(remaining);
                    }
                } else {
                    ui.label("Unavailable");
                }
                ui.label(format!(
                    "{} / {}",
                    station.health.known_loss_events, station.health.discarded_batches
                ));
                if let Some(source) = latest
                    .map(|channel| &channel.canonical_source)
                    .or_else(|| {
                        station
                            .health
                            .channels
                            .iter()
                            .max_by_key(|channel| channel.receipt_monotonic)
                            .map(|channel| &channel.canonical_source)
                    })
                    .or_else(|| station.health.configured_sources.first())
                    && ui
                        .add_enabled(
                            backend.waveform_viewport_supported,
                            egui::Button::new(format!("Open {identity} waveform")),
                        )
                        .on_hover_text(source)
                        .clicked()
                {
                    selected = Some(source.clone());
                }
                ui.end_row();
            }
        });
    selected
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::{
        client::Connection,
        projection::{Projected, development_station_health_for_tests},
    };
    use eew_backend::live_station::{
        monitor::{PRODUCT_ID, SCHEMA},
        view::Health,
    };
    use eew_domain::{EvidenceClass, MonotonicTimestamp, UtcTimestamp};

    fn station(network: &str, session: &str) -> Station {
        let mut health: Health =
            serde_json::from_value(development_station_health_for_tests().payload).unwrap();
        health.transport_link = LinkState::Connected;
        health.finished = false;
        health.failure_category = None;
        health.configured_sources = vec![format!("FDSN:{network}_DIF01_00_H_H_Z")];
        health.channels = vec![Channel {
            canonical_source: health.configured_sources[0].clone(),
            provider: "authored".to_owned(),
            endpoint: "localhost".to_owned(),
            transport_session: session.to_owned(),
            capture_record_id: format!("{network}.original"),
            payload_sha256: "a".repeat(64),
            snapshot_sha256: "b".repeat(64),
            epoch_sha256: "c".repeat(64),
            latitude_degrees: 0.0,
            longitude_degrees: 0.0,
            elevation_meters: 0.0,
            sample_start_utc: UtcTimestamp::from_unix_nanos(1).unwrap(),
            sample_end_utc: UtcTimestamp::from_unix_nanos(2).unwrap(),
            receipt_utc: health.observed.utc,
            receipt_monotonic: MonotonicTimestamp::from_nanos(10),
            evidence_class: EvidenceClass::SyntheticFaultInjection,
        }];
        Station {
            network: network.to_owned(),
            station: "DIF01".to_owned(),
            health,
            active_transport_session: Some(session.to_owned()),
        }
    }

    #[test]
    fn exact_station_rows_render_receiving_and_unavailable_and_reject_wrong_network() {
        let now = Instant::now();
        let backend = BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            waveform_viewport_supported: true,
            connection: Connection::Compatible,
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(3_000_000_010)),
            publication_received_at: now,
            ..Default::default()
        };
        let active = station("XF", "active");
        let mut lost = station("XB", "predecessor");
        lost.health.transport_link = LinkState::Lost;
        lost.active_transport_session = None;
        assert_eq!(
            receipt_age(&backend, &active, &active.health.channels[0], now),
            Some(Duration::from_secs(3))
        );
        assert_eq!(
            receipt_age(&backend, &lost, &lost.health.channels[0], now),
            None
        );
        let monitor = Monitor {
            schema_version: SCHEMA.to_owned(),
            stations: vec![lost, active],
        };
        let legacy = development_station_health_for_tests();
        let mut item = legacy.clone();
        item.product_id = eew_protocol::OpaqueId::new("product_id", PRODUCT_ID).unwrap();
        item.payload_schema_version = SCHEMA.to_owned();
        item.payload = serde_json::to_value(&monitor).unwrap();
        let projected = Projected::from_envelopes(&[legacy, item.clone()]);
        assert!(projected.development_station_health().is_some());
        assert_eq!(projected.regional_station_monitor(), Some(&monitor));
        let array = crate::station_array::stations(&projected, None);
        assert_eq!(array.len(), 2);
        for registered in &monitor.stations {
            assert!(array.iter().any(|station| {
                station.channels == registered.health.configured_sources
                    && station.location.is_some()
            }));
        }
        let held = projected.regional_station_monitor().unwrap();
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut readable = String::new();
        let mut waveform_button = None;
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let selection = show(ui, &backend, held, now);
                    assert!(selection.is_none());
                });
            });
            if let Some(tree) = output.platform_output.accesskit_update {
                waveform_button = tree
                    .nodes
                    .iter()
                    .find_map(|(id, node)| {
                        (node.label() == Some("Open XF.DIF01 waveform")).then_some(*id)
                    })
                    .or(waveform_button);
                readable = tree
                    .nodes
                    .iter()
                    .flat_map(|(_, node)| [node.label(), node.value()])
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
            }
        }
        for expected in [
            "XB.DIF01",
            "XF.DIF01",
            "Receiving",
            "Unavailable",
            "3.0 s",
            "Open XF.DIF01 waveform",
        ] {
            assert!(readable.contains(expected), "{readable}");
        }
        let mut selection = None;
        let input = egui::RawInput {
            events: vec![egui::Event::AccessKitActionRequest(
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target: waveform_button.unwrap(),
                    data: None,
                },
            )],
            ..Default::default()
        };
        let _output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                selection = show(ui, &backend, held, now);
            });
        });
        assert_eq!(selection.as_deref(), Some("FDSN:XF_DIF01_00_H_H_Z"));
        item.payload["stations"][1]["network"] = serde_json::json!("XX");
        assert!(
            Projected::from_envelopes(&[item])
                .regional_station_monitor()
                .is_none()
        );
    }

    #[test]
    fn negotiated_successor_has_no_receipt_age_for_its_predecessor() {
        let now = Instant::now();
        let backend = BackendView {
            connection: Connection::Compatible,
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(10)),
            publication_received_at: now,
            ..Default::default()
        };
        let mut station = station("XF", "predecessor");
        station.active_transport_session = Some("successor".to_owned());
        assert!(latest_channel(&station).is_none());
        assert!(receipt_age(&backend, &station, &station.health.channels[0], now).is_none());
        station.health.channels[0].transport_session = "successor".to_owned();
        assert_eq!(
            receipt_age(&backend, &station, latest_channel(&station).unwrap(), now),
            Some(Duration::ZERO)
        );
        let disconnected = BackendView {
            connection: Connection::Connecting,
            ..backend
        };
        assert!(receipt_age(&disconnected, &station, &station.health.channels[0], now).is_none());
    }

    #[test]
    fn roster_reports_input_faults_and_missing_clock_separately() {
        let now = Instant::now();
        let backend = BackendView {
            connection: Connection::Compatible,
            publication_received_at: now,
            ..Default::default()
        };
        let mut active = station("XF", "active");
        active.health.processing.failure = None;
        let mut awaiting = active.clone();
        awaiting.active_transport_session = None;
        let mut reconnecting = awaiting.clone();
        reconnecting.health.transport_link = LinkState::Reconnecting;
        let mut stopped = awaiting.clone();
        stopped.health.transport_link = LinkState::Lost;
        stopped.health.finished = true;
        let mut processing = stopped.clone();
        processing.health.processing.failure = Some("authored processing fault".to_owned());

        let check_row = |station, expected| {
            let monitor = Monitor {
                schema_version: SCHEMA.to_owned(),
                stations: vec![station],
            };
            let tree = crate::a11y::tree_of(|ui| {
                assert_eq!(show(ui, &backend, &monitor, now), None);
            });
            let labels = tree
                .nodes
                .iter()
                .flat_map(|(_, node)| [node.label(), node.value()])
                .flatten()
                .collect::<Vec<_>>();
            assert!(labels.contains(&expected), "{labels:?}");
            assert!(labels.contains(&"Unavailable"), "{labels:?}");
            assert!(!labels.contains(&"Receiving"), "{labels:?}");
        };
        check_row(active, "Receipt clock unavailable");
        check_row(awaiting, "Awaiting input");
        check_row(reconnecting, "Reconnecting");
        check_row(processing, "Processing fault");
        for (category, label) in [
            (REGIONAL_JOURNAL_BYTE_LIMIT, "Journal byte limit"),
            (
                REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
                "Journal free-space reserve",
            ),
            (
                REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED,
                "Journal finalization unconfirmed",
            ),
            ("authored transport fault", "Input fault"),
        ] {
            let mut fault = stopped.clone();
            fault.health.failure_category = Some(category.to_owned());
            check_row(fault, label);
        }
        check_row(stopped, "Stopped");
    }
}
