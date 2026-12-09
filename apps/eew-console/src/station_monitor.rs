//! The regional Stations roster uses transport receipt time on the backend's monotonic clock.

use std::{
    borrow::Cow,
    time::{Duration, Instant},
};

use eew_backend::{
    LinkState,
    live_station::{
        count_window::{Disposition, Observation, QualifiedCountUnavailableReason},
        monitor::{Monitor, Station},
        view::{
            Channel, REGIONAL_JOURNAL_BYTE_LIMIT, REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED,
            REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
        },
    },
};

use crate::{client::BackendView, projection::Projected};

/// Distinguishes transport progress from verified waveform receipts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum FeedActivity {
    #[default]
    AwaitingStatus,
    Connecting,
    AwaitingData,
    Receiving {
        stations: usize,
        configured: usize,
        refresh_after: Duration,
    },
    Delayed,
    Disconnected,
    Unavailable(&'static str),
}

impl FeedActivity {
    pub(crate) const fn in_progress(self) -> bool {
        matches!(
            self,
            Self::AwaitingStatus | Self::Connecting | Self::AwaitingData
        )
    }

    pub(crate) const fn refresh_after(self) -> Option<Duration> {
        match self {
            Self::Receiving { refresh_after, .. } => Some(refresh_after),
            _ => None,
        }
    }

    pub(crate) fn readout(self) -> (&'static str, Cow<'static, str>) {
        match self {
            Self::AwaitingStatus => (
                "Waiting for station status",
                "ShakeMon is waiting for its station monitor to report.".into(),
            ),
            Self::Connecting => (
                "Connecting to station feed",
                "ShakeMon will connect automatically.".into(),
            ),
            Self::AwaitingData => (
                "Waiting for station data",
                "The feed is connected. ShakeMon is waiting for fresh readings.".into(),
            ),
            Self::Receiving {
                stations,
                configured,
                ..
            } => (
                "Receiving station data",
                format!("Current data from {stations} of {configured} configured stations.").into(),
            ),
            Self::Delayed => (
                "Station data delayed",
                "The feed is connected. The last readings are too old to use.".into(),
            ),
            Self::Disconnected => (
                "Station feed disconnected",
                "ShakeMon is disconnected from the station feed.".into(),
            ),
            Self::Unavailable(reason) => ("Station status unavailable", reason.into()),
        }
    }
}

pub(crate) fn feed_activity(
    backend: &BackendView,
    projected: &Projected,
    now: Instant,
) -> FeedActivity {
    if let Some(reason) = projected.live_station_healths().find_map(|health| {
        if health.processing.failure.is_some() || health.failure_category.is_some() {
            Some("A monitored input reported a processing fault")
        } else if health.finished {
            Some("A monitored input stopped processing")
        } else {
            None
        }
    }) {
        return FeedActivity::Unavailable(reason);
    }
    if let Some(monitor) = projected.regional_station_monitor() {
        return regional_feed_activity(backend, monitor, now);
    }
    if backend
        .products
        .iter()
        .any(|p| p.payload_schema_version == eew_backend::live_station::monitor::SCHEMA)
    {
        return FeedActivity::Unavailable("Current regional station status could not be verified.");
    }
    let Some(feed) = projected.feed().filter(|feed| {
        feed.feed_id == "development.station"
            && feed.schema_version == eew_backend::FEED_HEALTH_SCHEMA
    }) else {
        return FeedActivity::AwaitingStatus;
    };
    match feed.link_state {
        LinkState::Connected
            if feed.stations.named > 0
                && feed.stations.delivering == 0
                && feed.stations.silent == feed.stations.named =>
        {
            FeedActivity::AwaitingData
        }
        LinkState::Connected => {
            FeedActivity::Unavailable("ShakeMon could not verify recent station readings.")
        }
        LinkState::Reconnecting => FeedActivity::Connecting,
        LinkState::Lost => FeedActivity::Disconnected,
        LinkState::NotConfigured => FeedActivity::AwaitingStatus,
    }
}

fn regional_feed_activity(backend: &BackendView, monitor: &Monitor, now: Instant) -> FeedActivity {
    let mut stations = 0;
    let mut refresh_after = None;
    let mut connected = false;
    let mut connecting = false;
    let mut earlier_receipt = false;
    let mut missing_clock = false;
    for station in &monitor.stations {
        if station.health.transport_link != LinkState::Connected {
            connecting |= station.health.transport_link == LinkState::Reconnecting;
            continue;
        }
        connected = true;
        let lease = Duration::from_nanos(station.health.receipt_stale_after_nanos);
        let mut station_expiry = None;
        for channel in station.health.channels.iter().filter(|channel| {
            station.active_transport_session.as_deref() == Some(channel.transport_session.as_str())
        }) {
            earlier_receipt = true;
            if let Some(age) = receipt_age(backend, station, channel, now) {
                station_expiry =
                    station_expiry.max(lease.checked_sub(age).filter(|delay| !delay.is_zero()));
            } else {
                missing_clock = true;
            }
        }
        if let Some(expiry) = station_expiry {
            stations += 1;
            refresh_after =
                Some(refresh_after.map_or(expiry, |previous: Duration| previous.min(expiry)));
        }
    }
    if let Some(refresh_after) = refresh_after {
        FeedActivity::Receiving {
            stations,
            configured: monitor.stations.len(),
            refresh_after,
        }
    } else if missing_clock {
        FeedActivity::Unavailable(
            "ShakeMon could not verify when the latest station readings arrived.",
        )
    } else if earlier_receipt {
        FeedActivity::Delayed
    } else if connected {
        FeedActivity::AwaitingData
    } else if connecting {
        FeedActivity::Connecting
    } else {
        FeedActivity::Disconnected
    }
}

pub(crate) fn receipt_age(
    backend: &BackendView,
    station: &Station,
    channel: &Channel,
    now: Instant,
) -> Option<Duration> {
    receipt_age_at(
        backend,
        station,
        channel,
        backend.publication_monotonic_at(now)?,
    )
}

fn receipt_age_at(
    backend: &BackendView,
    station: &Station,
    channel: &Channel,
    monotonic_nanos: u64,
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
    monotonic_nanos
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
    current_receipt_remaining(backend, station, channel, now)
}

fn current_receipt_remaining(
    backend: &BackendView,
    station: &Station,
    channel: &Channel,
    now: Instant,
) -> Option<Duration> {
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

/// Compact Station explorer lines for a declared vertical-only station.
pub(crate) fn vertical_motion_lines(
    lane: &eew_backend::live_station::vertical_motion::Lane,
) -> Vec<String> {
    let response = match lane.response_profile.as_str() {
        Some("compensated_anchor_v5") => "anchor (/5) response",
        Some("nyquist_regularized_v6") => "regularized (/6) response",
        _ => "response unknown",
    };
    let mut lines = vec![format!("Vertical only · {response}")];
    let peak =
        |label: &str, unit: &str, peak: &eew_backend::live_station::vertical_motion::Peak| match (
            peak.value,
            peak.unavailable
                .as_ref()
                .and_then(serde_json::Value::as_str),
        ) {
            (Some(value), _) => format!("{label} {value:.2e} {unit}"),
            (None, Some(reason)) => format!("{label} unavailable ({})", reason.replace('_', " ")),
            (None, None) => format!("{label} unavailable"),
        };
    match lane.latest() {
        Some(window) => lines.push(format!(
            "{} · {}",
            peak("PGA", "m/s²", &window.pga),
            peak("PGV", "m/s", &window.pgv)
        )),
        None => lines.push("No vertical window yet".to_owned()),
    }
    let counters = &lane.counters;
    lines.push(format!(
        "{} windows · {} with PGA · {} with PGV · {} resets",
        counters.windows, counters.pga_available, counters.pgv_available, counters.resets
    ));
    lines.push("Vertical motion understates horizontal shaking; no intensity".to_owned());
    lines
}

/// Detector startup after the window, when the producer reported it.
pub(crate) fn detector_startup_text(observation: &Observation) -> Option<String> {
    let since = observation.detector_samples_since_reset?;
    let required = observation.detector_startup_samples?;
    Some(if since < required {
        format!("Detector startup {since}/{required} samples since reset")
    } else {
        format!("Detector started · {since} samples since reset")
    })
}

/// Largest tested STA/LTA ratio against the opening threshold, when reported.
pub(crate) fn detector_ratio_text(observation: &Observation) -> Option<String> {
    let peak = observation.peak_tested_ratio_millis?;
    let threshold = observation.opening_threshold_millis?;
    #[expect(clippy::cast_precision_loss, reason = "display of a thousandths ratio")]
    let (peak, threshold) = (peak as f64 / 1000.0, threshold as f64 / 1000.0);
    Some(format!("Peak STA/LTA {peak:.2} of {threshold:.2} to open"))
}

/// Largest tested STA/LTA ratio of a station's current detector windows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DetectorRatio {
    pub(crate) peak_millis: u64,
    pub(crate) threshold_millis: u64,
}

impl DetectorRatio {
    pub(crate) const fn open(self) -> bool {
        self.peak_millis >= self.threshold_millis
    }

    /// Map label text. The word carries the threshold state, not colour.
    pub(crate) fn label(self) -> String {
        #[expect(clippy::cast_precision_loss, reason = "display of a thousandths ratio")]
        let peak = self.peak_millis as f64 / 1000.0;
        if self.open() {
            format!("{peak:.2} open")
        } else {
            format!("{peak:.2}")
        }
    }
}

/// The largest peak among the current completed detector windows of `sources`.
///
/// A window counts only while its channel's receipt is fresh, it belongs to
/// the channel's latest intake and its frame has been published, as in the
/// monitor and trace views. Without opening tests there is no ratio; that is
/// reported as absent, never as zero.
pub(crate) fn current_detector_ratio(
    backend: &BackendView,
    projected: &Projected,
    sources: &[String],
    now: Instant,
) -> Option<DetectorRatio> {
    let monitor = projected.regional_station_monitor()?;
    sources
        .iter()
        .filter_map(|source| {
            let lane = projected.regional_count_lane(source)?;
            let (station, channel) = monitor.stations.iter().find_map(|station| {
                let channel = station
                    .health
                    .channels
                    .iter()
                    .find(|channel| channel.canonical_source == *source)?;
                Some((station, channel))
            })?;
            receipt_remaining(backend, station, channel, now)?;
            let frame = lane.last_completed.as_ref().filter(|frame| {
                frame.matches_channel(channel)
                    && backend
                        .latest_publication_monotonic
                        .is_some_and(|published| {
                            frame.detector_input_completed_monotonic <= published
                        })
            })?;
            Some(DetectorRatio {
                peak_millis: frame.peak_tested_ratio_millis?,
                threshold_millis: frame.opening_threshold_millis?,
            })
        })
        .max_by_key(|ratio| ratio.peak_millis)
}

/// Live ratio shown on a map label: either a count-detector tested ratio or
/// the continuous 2–5 Hz 60-second sliding peak display ratio.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MapRatio {
    pub(crate) peak_millis: u64,
    pub(crate) threshold_millis: u64,
    pub(crate) settling: bool,
    pub(crate) display_only: bool,
}

impl MapRatio {
    pub(crate) const fn open(self) -> bool {
        self.peak_millis >= self.threshold_millis
    }

    /// Map label text. The word carries the threshold state, not colour alone.
    pub(crate) fn label(self) -> String {
        #[expect(clippy::cast_precision_loss, reason = "display of a thousandths ratio")]
        let peak = self.peak_millis as f64 / 1000.0;
        let prefix = if self.settling { "~" } else { "" };
        if self.open() {
            format!("{prefix}{peak:.2} open")
        } else {
            format!("{prefix}{peak:.2}")
        }
    }
}

/// Returns the freshest live ratio for a station's map label.
///
/// Uses a current count-detector window ratio when available, and otherwise
/// falls back to the station's continuous 2–5 Hz 60-second display ratio while
/// at least one channel receipt is fresh. Requests a repaint at the remaining
/// receipt lease so labels never silently linger past staleness.
pub(crate) fn current_map_ratio(
    backend: &BackendView,
    projected: &Projected,
    sources: &[String],
    now: Instant,
    ctx: Option<&egui::Context>,
) -> Option<MapRatio> {
    if let Some(ratio) = current_detector_ratio(backend, projected, sources, now) {
        return Some(MapRatio {
            peak_millis: ratio.peak_millis,
            threshold_millis: ratio.threshold_millis,
            settling: false,
            display_only: false,
        });
    }
    let monitor = projected.regional_station_monitor()?;
    let published = backend.latest_publication_monotonic?;
    let station = monitor.stations.iter().find(|station| {
        station
            .health
            .configured_sources
            .iter()
            .any(|configured| sources.iter().any(|s| s == configured))
    })?;
    let fresh_remaining = station
        .health
        .channels
        .iter()
        .filter_map(|channel| current_receipt_remaining(backend, station, channel, now))
        .max()?;
    if let Some(ctx) = ctx {
        ctx.request_repaint_after(fresh_remaining);
    }
    let display = station.display_ratio.as_ref()?;
    if display.updated_monotonic > published {
        return None;
    }
    Some(MapRatio {
        peak_millis: display.peak_60s_millis,
        threshold_millis: display.threshold_millis,
        settling: display.settling,
        display_only: true,
    })
}

/// Concise human-readable live display-ratio line for the station popup and roster.
pub(crate) fn display_ratio_line(
    backend: &BackendView,
    projected: &Projected,
    sources: &[String],
    now: Instant,
) -> Option<String> {
    let ratio = current_map_ratio(backend, projected, sources, now, None)?;
    if !ratio.display_only {
        return None;
    }
    #[expect(clippy::cast_precision_loss, reason = "display of a thousandths ratio")]
    let peak = ratio.peak_millis as f64 / 1000.0;
    let settling = if ratio.settling { " · settling" } else { "" };
    let elevated = if ratio.open() { " · elevated" } else { "" };
    Some(format!(
        "2–5 Hz 60 s peak · {peak:.2}{elevated}{settling} (display)"
    ))
}

pub(crate) fn count_window_explanation(
    disposition: Option<&Disposition>,
    observation: &Observation,
) -> Option<String> {
    let text = match disposition {
        Some(Disposition::InputRefused { reason }) => match reason {
            QualifiedCountUnavailableReason::ComponentProcessingBasisUnavailable => {
                "Input refused · component basis unavailable".to_owned()
            }
            QualifiedCountUnavailableReason::IncompleteVerticalCoverage { covered, required } => {
                format!("Input refused · {covered}/{required} vertical samples covered")
            }
            QualifiedCountUnavailableReason::NonIntegerSourceSamples => {
                "Input refused · non-integer source samples".to_owned()
            }
            QualifiedCountUnavailableReason::UnqualifiedHeaderProfile { .. } => {
                "Input refused · unqualified header profile".to_owned()
            }
            QualifiedCountUnavailableReason::UnqualifiedSecondaryDomain => {
                "Input refused · unqualified secondary domain".to_owned()
            }
            QualifiedCountUnavailableReason::UnsupportedSampleRate => {
                "Input refused · unsupported sample rate".to_owned()
            }
            QualifiedCountUnavailableReason::UnsupportedDeclaredUnits => {
                "Input refused · unsupported declared units".to_owned()
            }
            QualifiedCountUnavailableReason::MissingOrInvalidSensitivity => {
                "Input refused · invalid or missing sensitivity".to_owned()
            }
            QualifiedCountUnavailableReason::MissingResponseIdentity => {
                "Input refused · missing response identity".to_owned()
            }
        },
        Some(Disposition::HealthWithheld {
            detector_held: false,
        }) => "Input withheld by waveform health".to_owned(),
        Some(Disposition::HealthWithheld {
            detector_held: true,
        }) => "Input withheld by waveform health · research hold kept the detector".to_owned(),
        Some(Disposition::FilterWarmup {
            samples_after_frame,
            required_samples,
        }) => format!("No filter-valid samples · {samples_after_frame}/{required_samples} warmup"),
        Some(Disposition::Offered) | None if observation.warmup_samples > 0 => format!(
            "{} offered samples in detector warmup",
            observation.warmup_samples
        ),
        None if observation.samples_offered == 0 => "Offer reason unavailable".to_owned(),
        Some(Disposition::Offered) | None => return None,
    };
    Some(text)
}

/// Concise operator-facing summary of the daemon's SNTP clock offset state.
///
/// Public SNTP corrects PC clock drift for live motion validation without
/// mutating the OS clock, while keeping prospective scientific latency
/// explicitly unqualified.
pub(crate) fn ntp_clock_summary(monitor: &Monitor) -> Option<(String, bool)> {
    let ntp = monitor.ntp_clock.as_ref()?;
    if ntp.synced {
        let offset_ms = ntp.offset_nanos.unwrap_or(0) / 1_000_000;
        let uncertainty_ms = ntp.uncertainty_nanos.unwrap_or(0) / 1_000_000;
        let server = ntp.server.as_deref().unwrap_or("NTP");
        let stratum = ntp.stratum.unwrap_or(0);
        Some((
            format!(
                "Clock sync · NTP {offset_ms:+} ms (±{uncertainty_ms} ms, {server}, stratum {stratum})"
            ),
            true,
        ))
    } else {
        let reason = ntp
            .failure_reason
            .as_deref()
            .unwrap_or("waiting for NTP response");
        Some((
            format!("Clock sync · host clock fallback ({reason})"),
            false,
        ))
    }
}

pub(crate) fn show(
    ui: &mut egui::Ui,
    backend: &BackendView,
    monitor: &Monitor,
    projected: &Projected,
    now: Instant,
) -> Option<String> {
    ui.heading("Regional station monitor");
    ui.label("Receipt age since verified transport input · host clock unqualified");
    if let Some((summary, synced)) = ntp_clock_summary(monitor) {
        if synced {
            ui.small(summary);
        } else {
            ui.colored_label(crate::theme::paint(eew_viz::tokens::status::WARN), summary);
        }
    }
    let monotonic = backend.station_roster_monotonic_at(now);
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
                let age = latest
                    .and_then(|channel| receipt_age_at(backend, station, channel, monotonic?));
                let lease = Duration::from_nanos(station.health.receipt_stale_after_nanos);
                let state = input_state(backend, station, latest.is_some(), age, lease);
                let identity = format!("{}.{}", station.network, station.station);
                ui.vertical(|ui| {
                    ui.add(egui::Label::new(egui::RichText::new(&identity).strong()).extend());
                    if let Some(display) = &station.display_ratio
                        && age.is_some_and(|a| a < lease)
                        && backend
                            .latest_publication_monotonic
                            .is_some_and(|published| display.updated_monotonic <= published)
                    {
                        #[expect(
                            clippy::cast_precision_loss,
                            reason = "display of a thousandths ratio"
                        )]
                        let peak = display.peak_60s_millis as f64 / 1000.0;
                        let tag = if display.settling {
                            "settling · display"
                        } else {
                            "display"
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!("2–5 Hz 60 s peak · {peak:.2} ({tag})"))
                                    .small(),
                            )
                            .extend(),
                        );
                    }
                    for lane in station
                        .health
                        .configured_sources
                        .iter()
                        .filter_map(|source| projected.regional_vertical_motion(source))
                    {
                        for line in vertical_motion_lines(lane) {
                            ui.small(line);
                        }
                    }
                    for lane in station
                        .health
                        .configured_sources
                        .iter()
                        .filter_map(|source| projected.regional_count_lane(source))
                    {
                        let receipt = station.health.channels.iter()
                            .find(|channel| channel.canonical_source == lane.canonical_source)
                            .and_then(|channel| {
                                let age = receipt_age_at(backend, station, channel, monotonic?)?;
                                let remaining = lease.checked_sub(age).filter(|delay| !delay.is_zero())?;
                                Some((channel, remaining))
                            });
                        let current = receipt.and_then(|(channel, remaining)| {
                            let frame = lane.last_completed.as_ref()?;
                            if !frame.matches_channel(channel)
                                || frame.detector_input_completed_monotonic
                                    > backend.latest_publication_monotonic?
                            {
                                return None;
                            }
                            let age = monotonic?.checked_sub(frame.receipt_monotonic.nanos())?;
                            Some((frame, remaining, Duration::from_nanos(age)))
                        });
                        if let Some((frame, remaining, window_age)) = current {
                            ui.small(format!(
                                "Last count window · {}/{} offered",
                                frame.samples_offered, frame.source_sample_count
                            ));
                            ui.small(format!(
                                "{} opening tests · {:.1} s since receipt",
                                frame.opening_tests,
                                window_age.as_secs_f64(),
                            ));
                            let batch =
                                projected.regional_count_batch(&lane.canonical_source, frame);
                            let disposition =
                                batch.and_then(|batch| batch.latest.disposition.as_ref());
                            if let Some(explanation) = count_window_explanation(disposition, frame)
                            {
                                ui.small(explanation);
                            }
                            if let Some(startup) = detector_startup_text(frame) {
                                ui.small(startup);
                            }
                            if let Some(ratio) = detector_ratio_text(frame) {
                                ui.small(ratio);
                            }
                            if let Some(batch) = batch {
                                if !batch.earlier_refusals.is_empty() {
                                    ui.small(format!(
                                        "Earlier refusals · {}",
                                        batch.earlier_refusals.len()
                                    ));
                                }
                                if batch.earlier_refusals_truncated {
                                    ui.small("Some earlier refusals unavailable");
                                }
                            }
                            ui.ctx().request_repaint_after(remaining);
                        } else {
                            ui.small("No current count window");
                        }
                        if let Some((channel, remaining)) = receipt
                            && let Some(prefix) = projected.regional_count_closed_prefix(station, channel)
                        {
                            ui.small(format!(
                                "Latest intake · {} original samples arrived after assembly closed their window",
                                prefix.closed_prefix_samples,
                            ));
                            ui.ctx().request_repaint_after(remaining);
                        }
                    }
                });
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
    use crate::{client::Connection, projection::development_station_health_for_tests};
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
            display_ratio: None,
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
            ntp_clock: None,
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
                    let selection = show(ui, &backend, held, &projected, now);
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
                selection = show(ui, &backend, held, &projected, now);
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
    fn roster_reports_only_count_windows_bound_to_the_current_station_cut() {
        use eew_backend::live_station::{count_window, vertical_counts};
        use eew_protocol::{OpaqueId, Revision, Sha256Hex};

        let now = Instant::now();
        let backend = BackendView {
            connection: Connection::Compatible,
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(3_000_000_010)),
            publication_received_at: now,
            ..Default::default()
        };
        let source = vertical_counts::SOURCES[0].to_owned();
        let mut station = station("CI", "original");
        station.station = "PASC".to_owned();
        station.health.configured_sources = vec![source.clone()];
        station.health.channels[0].canonical_source = source.clone();
        station.health.channels[0].capture_record_id = "a".repeat(64);
        station.health.channels[0].receipt_monotonic =
            MonotonicTimestamp::from_nanos(2_000_000_010);
        station.health.observed.monotonic = MonotonicTimestamp::from_nanos(2_000_000_012);
        let channel = &station.health.channels[0];
        let observation = count_window::Observation {
            capture_record_id: OpaqueId::new("capture_record_id", "d".repeat(64)).unwrap(),
            capture_chunk_sha256: Sha256Hex::parse(&"e".repeat(64)).unwrap(),
            miniseed_sha256: Sha256Hex::parse(&channel.payload_sha256).unwrap(),
            transport_session: channel.transport_session.clone(),
            metadata_snapshot_sha256: Sha256Hex::parse(&channel.snapshot_sha256).unwrap(),
            metadata_epoch_sha256: Sha256Hex::parse(&channel.epoch_sha256).unwrap(),
            configuration_sha256: Sha256Hex::parse(&"f".repeat(64)).unwrap(),
            receipt_monotonic: MonotonicTimestamp::from_nanos(10),
            detector_input_completed_monotonic: MonotonicTimestamp::from_nanos(2_000_000_020),
            start_utc: channel.sample_start_utc,
            end_exclusive_utc: channel.sample_end_utc,
            source_first_sample_index: 0,
            window_first_sample_index: 0,
            source_sample_count: 100,
            samples_offered: 0,
            warmup_samples: 0,
            opening_tests: 0,
            detector_samples_since_reset: None,
            detector_startup_samples: None,
            peak_tested_ratio_millis: None,
            opening_threshold_millis: None,
        };
        assert_eq!(detector_startup_text(&observation), None);
        let mut startup = observation.clone();
        startup.detector_samples_since_reset = Some(482);
        startup.detector_startup_samples = Some(1_000);
        assert_eq!(
            detector_startup_text(&startup).as_deref(),
            Some("Detector startup 482/1000 samples since reset")
        );
        assert_eq!(detector_ratio_text(&startup), None);
        startup.opening_threshold_millis = Some(4_000);
        startup.peak_tested_ratio_millis = Some(2_310);
        assert_eq!(
            detector_ratio_text(&startup).as_deref(),
            Some("Peak STA/LTA 2.31 of 4.00 to open")
        );
        startup.detector_samples_since_reset = Some(3_100);
        assert_eq!(
            detector_startup_text(&startup).as_deref(),
            Some("Detector started · 3100 samples since reset")
        );
        let windows = count_window::Windows {
            schema_version: count_window::SCHEMA.to_owned(),
            lanes: vec![count_window::Lane {
                canonical_source: source.clone(),
                last_completed: Some(observation.clone()),
            }],
        };
        let mut monitor = Monitor {
            schema_version: SCHEMA.to_owned(),
            stations: vec![station],
            ntp_clock: None,
        };
        let mut station_cut = development_station_health_for_tests();
        station_cut.product_id = OpaqueId::new("product_id", PRODUCT_ID).unwrap();
        station_cut.payload_schema_version = SCHEMA.to_owned();
        station_cut.payload = serde_json::to_value(&monitor).unwrap();
        let mut detector_cut = station_cut.clone();
        detector_cut.product_id = OpaqueId::new("product_id", count_window::PRODUCT_ID).unwrap();
        detector_cut.payload_schema_version = count_window::SCHEMA.to_owned();
        detector_cut.payload = serde_json::to_value(&windows).unwrap();
        detector_cut.lineage = windows.capture_parents();

        let labels = |projected: &Projected, time| {
            let monitor = projected.regional_station_monitor().unwrap();
            let tree = crate::a11y::tree_of(|ui| {
                assert_eq!(show(ui, &backend, monitor, projected, time), None);
            });
            tree.nodes
                .iter()
                .flat_map(|(_, node)| [node.label(), node.value()])
                .flatten()
                .collect::<Vec<_>>()
                .join("\n")
        };
        let original = Projected::from_envelopes(&[station_cut.clone(), detector_cut.clone()]);
        let readable = labels(&original, now);
        assert!(
            readable.contains("Last count window · 0/100 offered"),
            "{readable}"
        );
        assert!(
            readable.contains("0 opening tests · 3.0 s since receipt"),
            "{readable}"
        );
        assert!(readable.lines().any(|line| line == "1.0 s"), "{readable}");
        assert!(readable.contains("Offer reason unavailable"), "{readable}");

        let message =
            "Latest intake · 28 original samples arrived after assembly closed their window";
        assert!(!readable.contains(message));
        let current = &monitor.stations[0].health.channels[0];
        let prefix = count_window::ClosedPrefix {
            canonical_source: source.clone(),
            capture_record_id: OpaqueId::new("capture_record_id", &current.capture_record_id)
                .unwrap(),
            capture_chunk_sha256: Sha256Hex::parse(&"b".repeat(64)).unwrap(),
            capture_payload_sha256: Sha256Hex::parse(&current.payload_sha256).unwrap(),
            miniseed_sha256: Sha256Hex::parse(&"c".repeat(64)).unwrap(),
            transport_session: current.transport_session.clone(),
            metadata_snapshot_sha256: Sha256Hex::parse(&current.snapshot_sha256).unwrap(),
            metadata_epoch_sha256: Sha256Hex::parse(&current.epoch_sha256).unwrap(),
            receipt_monotonic: current.receipt_monotonic,
            record_start_utc: current.sample_start_utc,
            source_sample_count: 100,
            closed_prefix_samples: 28,
            finalized_through_start_utc: current.sample_start_utc,
        };
        let intake = count_window::Intake {
            schema_version: count_window::INTAKE_SCHEMA.to_owned(),
            prefixes: vec![prefix],
        };
        let mut intake_cut = station_cut.clone();
        intake_cut.product_id =
            OpaqueId::new("product_id", count_window::INTAKE_PRODUCT_ID).unwrap();
        intake_cut.payload_schema_version = count_window::INTAKE_SCHEMA.to_owned();
        intake_cut.payload = serde_json::to_value(&intake).unwrap();
        intake_cut.lineage = intake.capture_parents();
        let both = Projected::from_envelopes(&[
            station_cut.clone(),
            detector_cut.clone(),
            intake_cut.clone(),
        ]);
        let readable = labels(&both, now);
        assert!(readable.contains(message), "{readable}");
        assert!(
            readable.contains("Last count window · 0/100 offered"),
            "{readable}"
        );
        assert!(!labels(&both, now + Duration::from_secs(5)).contains(message));

        let mut unrelated = station_cut.clone();
        unrelated.payload["stations"][0]["health"]["channels"][0]["capture_record_id"] =
            serde_json::json!("d".repeat(64));
        let wrong_parent =
            Projected::from_envelopes(&[unrelated, detector_cut.clone(), intake_cut.clone()]);
        assert!(!labels(&wrong_parent, now).contains(message));
        intake_cut.revision = intake_cut.revision.next().unwrap();
        let wrong_cut =
            Projected::from_envelopes(&[station_cut.clone(), detector_cut.clone(), intake_cut]);
        assert!(!labels(&wrong_cut, now).contains(message));

        let detail_cut = |observation, disposition, earlier: &[count_window::CompletedWindow]| {
            let details = count_window::Details {
                schema_version: count_window::DETAILS_SCHEMA.to_owned(),
                lanes: vec![count_window::Lane {
                    canonical_source: source.clone(),
                    last_completed: Some(count_window::CompletedBatch {
                        latest: count_window::CompletedWindow {
                            observation,
                            disposition: Some(disposition),
                        },
                        earlier_refusals: earlier.to_vec(),
                        earlier_refusals_truncated: false,
                    }),
                }],
            };
            let mut envelope = detector_cut.clone();
            envelope.product_id =
                OpaqueId::new("product_id", count_window::DETAILS_PRODUCT_ID).unwrap();
            envelope.payload_schema_version = count_window::DETAILS_SCHEMA.to_owned();
            envelope.lineage = details.capture_parents();
            envelope.payload = serde_json::to_value(details).unwrap();
            envelope
        };
        for (disposition, expected) in [
            (
                Disposition::HealthWithheld {
                    detector_held: false,
                },
                "Input withheld by waveform health",
            ),
            (
                Disposition::HealthWithheld {
                    detector_held: true,
                },
                "Input withheld by waveform health · research hold kept the detector",
            ),
            (
                Disposition::FilterWarmup {
                    samples_after_frame: 150,
                    required_samples: 150,
                },
                "No filter-valid samples · 150/150 warmup",
            ),
            (
                Disposition::InputRefused {
                    reason: QualifiedCountUnavailableReason::UnsupportedSampleRate,
                },
                "Input refused · unsupported sample rate",
            ),
        ] {
            let detail = detail_cut(observation.clone(), disposition, &[]);
            let projected =
                Projected::from_envelopes(&[station_cut.clone(), detector_cut.clone(), detail]);
            let readable = labels(&projected, now);
            assert!(readable.contains(expected), "{readable}");
            assert!(!readable.contains("Offer reason unavailable"), "{readable}");
        }
        let earlier = |id: &str| {
            let mut observation = observation.clone();
            let identity = id.repeat(64);
            observation.miniseed_sha256 = Sha256Hex::parse(&identity).unwrap();
            observation.capture_record_id = OpaqueId::new("capture_record_id", identity).unwrap();
            observation.detector_input_completed_monotonic = MonotonicTimestamp::from_nanos(12);
            count_window::CompletedWindow {
                observation,
                disposition: Some(Disposition::InputRefused {
                    reason: QualifiedCountUnavailableReason::ComponentProcessingBasisUnavailable,
                }),
            }
        };
        let warmup_cut = |earlier: &[count_window::CompletedWindow]| {
            detail_cut(
                observation.clone(),
                Disposition::FilterWarmup {
                    samples_after_frame: 100,
                    required_samples: 150,
                },
                earlier,
            )
        };
        let older_refusals = [earlier("8"), earlier("9")];
        let batch = Projected::from_envelopes(&[
            station_cut.clone(),
            detector_cut.clone(),
            warmup_cut(&older_refusals),
        ]);
        assert_eq!(
            batch
                .regional_count_batch(&source, &observation)
                .unwrap()
                .earlier_refusals
                .as_slice(),
            older_refusals.as_slice()
        );
        let readable = labels(&batch, now);
        assert!(readable.contains("Earlier refusals · 2"), "{readable}");
        assert!(
            readable.contains("No filter-valid samples · 100/150 warmup"),
            "{readable}"
        );

        let mut rewritten_duplicate = older_refusals[0].clone();
        rewritten_duplicate
            .observation
            .detector_input_completed_monotonic = MonotonicTimestamp::from_nanos(13);
        let mut reversed_first = older_refusals[1].clone();
        reversed_first
            .observation
            .detector_input_completed_monotonic = MonotonicTimestamp::from_nanos(13);
        let mut outside_intake = older_refusals[1].clone();
        outside_intake.observation.receipt_monotonic =
            MonotonicTimestamp::from_nanos(2_000_000_011);
        outside_intake
            .observation
            .detector_input_completed_monotonic = MonotonicTimestamp::from_nanos(2_000_000_013);
        let latest_slice_as_earlier = earlier("d");
        for (case, refusals) in [
            (
                "repeated original slice",
                [older_refusals[0].clone(), rewritten_duplicate],
            ),
            (
                "reversed completion order",
                [reversed_first, older_refusals[0].clone()],
            ),
            (
                "outside channel intake",
                [older_refusals[0].clone(), outside_intake],
            ),
            (
                "latest slice repeated earlier",
                [older_refusals[0].clone(), latest_slice_as_earlier],
            ),
        ] {
            let projected = Projected::from_envelopes(&[
                station_cut.clone(),
                detector_cut.clone(),
                warmup_cut(&refusals),
            ]);
            assert!(
                projected
                    .regional_count_batch(&source, &observation)
                    .is_none(),
                "{case}"
            );
            assert_eq!(
                projected
                    .regional_count_lane(&source)
                    .unwrap()
                    .last_completed
                    .as_ref(),
                Some(&observation),
                "{case}"
            );
            let readable = labels(&projected, now);
            assert!(
                readable.contains("Offer reason unavailable"),
                "{case}: {readable}"
            );
            assert!(!readable.contains("Earlier refusals"), "{case}: {readable}");
        }

        let mut wrong_origin = observation.clone();
        wrong_origin.source_first_sample_index += 1;
        let wrong = detail_cut(
            wrong_origin,
            Disposition::HealthWithheld {
                detector_held: false,
            },
            &[],
        );
        let mut wrong_cut = detail_cut(
            observation,
            Disposition::HealthWithheld {
                detector_held: false,
            },
            &[],
        );
        wrong_cut.revision = Revision::new(wrong_cut.revision.get() + 1).unwrap();
        for detail in [wrong, wrong_cut] {
            let projected =
                Projected::from_envelopes(&[station_cut.clone(), detector_cut.clone(), detail]);
            let readable = labels(&projected, now);
            assert!(readable.contains("Offer reason unavailable"), "{readable}");
            assert!(
                !readable.contains("Input withheld by waveform health"),
                "{readable}"
            );
        }
        let stale = labels(
            &original,
            now + Duration::from_nanos(monitor.stations[0].health.receipt_stale_after_nanos),
        );
        assert!(stale.contains("No current count window"), "{stale}");
        assert!(!stale.contains("0/100 offered"), "{stale}");

        let mut future_cut = detector_cut.clone();
        future_cut.payload["lanes"][0]["last_completed"]["detector_input_completed_monotonic"] =
            serde_json::to_value(MonotonicTimestamp::from_nanos(3_000_000_011)).unwrap();
        let future = Projected::from_envelopes(&[station_cut.clone(), future_cut]);
        let readable = labels(&future, now);
        assert!(readable.contains("No current count window"), "{readable}");
        assert!(!readable.contains("0/100 offered"), "{readable}");

        monitor.stations[0].active_transport_session = Some("successor".to_owned());
        monitor.stations[0].health.channels[0].transport_session = "successor".to_owned();
        station_cut.payload = serde_json::to_value(&monitor).unwrap();
        let successor = Projected::from_envelopes(&[station_cut.clone(), detector_cut.clone()]);
        let readable = labels(&successor, now);
        assert!(readable.contains("Receiving"), "{readable}");
        assert!(readable.contains("No current count window"), "{readable}");
        assert!(!readable.contains("0/100 offered"), "{readable}");

        detector_cut.revision = Revision::new(station_cut.revision.get() + 1).unwrap();
        let mixed = Projected::from_envelopes(&[station_cut, detector_cut]);
        let readable = labels(&mixed, now);
        assert!(!readable.contains("count window"), "{readable}");
        assert!(!readable.contains("0/100 offered"), "{readable}");
    }

    #[test]
    fn map_ratio_needs_a_fresh_published_tested_window() {
        use eew_backend::live_station::{count_window, vertical_counts};
        use eew_protocol::{OpaqueId, Sha256Hex};

        let now = Instant::now();
        let mut backend = BackendView {
            connection: Connection::Compatible,
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(3_000_000_010)),
            publication_received_at: now,
            waveform_viewport_supported: true,
            ..Default::default()
        };
        let source = vertical_counts::SOURCES[0].to_owned();
        let mut station = station("CI", "original");
        station.station = "PASC".to_owned();
        station.health.configured_sources = vec![source.clone()];
        station.health.channels[0].canonical_source = source.clone();
        station.health.channels[0].receipt_monotonic =
            MonotonicTimestamp::from_nanos(2_000_000_010);
        station.health.observed.monotonic = MonotonicTimestamp::from_nanos(2_000_000_012);
        let channel = &station.health.channels[0];
        let tested = count_window::Observation {
            capture_record_id: OpaqueId::new("capture_record_id", "d".repeat(64)).unwrap(),
            capture_chunk_sha256: Sha256Hex::parse(&"e".repeat(64)).unwrap(),
            miniseed_sha256: Sha256Hex::parse(&channel.payload_sha256).unwrap(),
            transport_session: channel.transport_session.clone(),
            metadata_snapshot_sha256: Sha256Hex::parse(&channel.snapshot_sha256).unwrap(),
            metadata_epoch_sha256: Sha256Hex::parse(&channel.epoch_sha256).unwrap(),
            configuration_sha256: Sha256Hex::parse(&"f".repeat(64)).unwrap(),
            receipt_monotonic: MonotonicTimestamp::from_nanos(10),
            detector_input_completed_monotonic: MonotonicTimestamp::from_nanos(2_000_000_020),
            start_utc: channel.sample_start_utc,
            end_exclusive_utc: channel.sample_end_utc,
            source_first_sample_index: 0,
            window_first_sample_index: 0,
            source_sample_count: 100,
            samples_offered: 100,
            warmup_samples: 0,
            opening_tests: 100,
            detector_samples_since_reset: Some(3_100),
            detector_startup_samples: Some(1_000),
            peak_tested_ratio_millis: Some(2_310),
            opening_threshold_millis: Some(4_000),
        };
        let projected = |observation: &count_window::Observation| {
            let windows = count_window::Windows {
                schema_version: count_window::SCHEMA.to_owned(),
                lanes: vec![count_window::Lane {
                    canonical_source: source.clone(),
                    last_completed: Some(observation.clone()),
                }],
            };
            let monitor = Monitor {
                schema_version: SCHEMA.to_owned(),
                stations: vec![station.clone()],
                ntp_clock: None,
            };
            let mut station_cut = development_station_health_for_tests();
            station_cut.product_id = OpaqueId::new("product_id", PRODUCT_ID).unwrap();
            station_cut.payload_schema_version = SCHEMA.to_owned();
            station_cut.payload = serde_json::to_value(&monitor).unwrap();
            let mut detector_cut = station_cut.clone();
            detector_cut.product_id =
                OpaqueId::new("product_id", count_window::PRODUCT_ID).unwrap();
            detector_cut.payload_schema_version = count_window::SCHEMA.to_owned();
            detector_cut.payload = serde_json::to_value(&windows).unwrap();
            detector_cut.lineage = windows.capture_parents();
            Projected::from_envelopes(&[station_cut, detector_cut])
        };
        let sources = [source.clone()];
        let below = projected(&tested);
        let ratio = current_detector_ratio(&backend, &below, &sources, now);
        assert_eq!(
            ratio,
            Some(DetectorRatio {
                peak_millis: 2_310,
                threshold_millis: 4_000
            })
        );
        assert_eq!(ratio.map(DetectorRatio::label).as_deref(), Some("2.31"));
        assert_eq!(
            current_detector_ratio(&backend, &below, &["FDSN:CI_OTHER__H_H_Z".to_owned()], now),
            None
        );
        // A stale receipt, an unpublished frame and a window without opening
        // tests all leave the ratio absent rather than showing zero.
        assert_eq!(
            current_detector_ratio(&backend, &below, &sources, now + Duration::from_secs(3_600)),
            None
        );
        let mut open = tested.clone();
        open.peak_tested_ratio_millis = Some(4_000);
        let ratio = current_detector_ratio(&backend, &projected(&open), &sources, now);
        assert_eq!(
            ratio.map(DetectorRatio::label).as_deref(),
            Some("4.00 open")
        );
        let mut untested = tested.clone();
        untested.opening_tests = 0;
        untested.peak_tested_ratio_millis = None;
        assert_eq!(
            current_detector_ratio(&backend, &projected(&untested), &sources, now),
            None
        );
        backend.latest_publication_monotonic = Some(MonotonicTimestamp::from_nanos(2_000_000_019));
        assert_eq!(
            current_detector_ratio(&backend, &below, &sources, now),
            None
        );
    }

    #[test]
    fn delayed_peer_cut_cannot_restore_an_unchanged_stale_station() {
        let first = Instant::now();
        let now = first + Duration::from_secs(6);
        let seconds = |whole: u64| MonotonicTimestamp::from_nanos(whole * 1_000_000_000);
        let mut backend = BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: Connection::Compatible,
            ..Default::default()
        };
        let mut affected = station("XB", "route.a");
        affected.health.channels[0].receipt_monotonic = seconds(1);
        affected.health.observed.monotonic = seconds(1);
        let mut peer = station("XF", "route.b");
        peer.health.channels[0].receipt_monotonic = seconds(1);
        peer.health.observed.monotonic = seconds(1);
        let mut monitor = Monitor {
            schema_version: SCHEMA.to_owned(),
            stations: vec![affected, peer],
            ntp_clock: None,
        };
        let labels = |backend: &BackendView, monitor: &Monitor| {
            let tree = crate::a11y::tree_of(|ui| {
                assert_eq!(show(ui, backend, monitor, &Projected::default(), now), None);
            });
            tree.nodes
                .iter()
                .flat_map(|(_, node)| [node.label(), node.value()])
                .flatten()
                .collect::<Vec<_>>()
                .join(" ")
        };
        monitor.validate().unwrap();
        backend.record_publication(seconds(2), first);
        let state = |backend: &BackendView, station: &Station| {
            let age = backend
                .station_roster_monotonic_at(now)
                .and_then(|monotonic| {
                    receipt_age_at(backend, station, &station.health.channels[0], monotonic)
                });
            let lease = Duration::from_nanos(station.health.receipt_stale_after_nanos);
            (age, input_state(backend, station, true, age, lease))
        };
        for station in &monitor.stations {
            assert_eq!(
                state(&backend, station),
                (Some(Duration::from_secs(7)), "Stale")
            );
        }
        let old = labels(&backend, &monitor);
        assert!(old.contains("Stale") && old.contains("7.0 s"), "{old}");
        assert!(!old.contains("Receiving"), "{old}");

        monitor.stations[1].health.channels[0].receipt_monotonic = seconds(4);
        monitor.stations[1].health.observed.monotonic = seconds(4);
        monitor.validate().unwrap();
        backend.record_publication(seconds(4), now);
        assert_eq!(
            state(&backend, &monitor.stations[0]),
            (Some(Duration::from_secs(7)), "Stale")
        );
        assert_eq!(
            state(&backend, &monitor.stations[1]),
            (Some(Duration::from_secs(4)), "Receiving")
        );
        let current = labels(&backend, &monitor);
        for text in ["Stale", "7.0 s", "Receiving", "4.0 s"] {
            assert!(current.contains(text), "{current}");
        }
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
                ntp_clock: None,
            };
            let tree = crate::a11y::tree_of(|ui| {
                assert_eq!(
                    show(ui, &backend, &monitor, &Projected::default(), now),
                    None
                );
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

    #[test]
    fn vertical_only_lines_name_the_basis_response_and_latest_peaks() {
        use eew_backend::live_station::vertical_motion::{
            COMPONENT_BASIS, Counters, Lane, Peak, Window,
        };
        let peak = |value: Option<f64>, reason: Option<&str>| Peak {
            unit: serde_json::json!("metres_per_second_squared"),
            value,
            unavailable: reason.map(|reason| serde_json::json!(reason)),
            method: "native".to_owned(),
            valid_sample_count: 50,
        };
        let start = eew_domain::UtcTimestamp::from_unix_nanos(0).unwrap();
        let mut lane = Lane {
            canonical_source: "FDSN:CI_PASC_00_H_H_Z".to_owned(),
            component_basis: COMPONENT_BASIS.to_owned(),
            response_profile: serde_json::json!("nyquist_regularized_v6"),
            method: eew_core::VERTICAL_MOTION_IDENTITY.to_owned(),
            counters: Counters {
                windows: 12,
                pga_available: 10,
                pgv_available: 9,
                resets: 1,
                ..Counters::default()
            },
            windows: Vec::new(),
            warning_capability: false,
        };
        assert_eq!(
            super::vertical_motion_lines(&lane),
            [
                "Vertical only · regularized (/6) response",
                "No vertical window yet",
                "12 windows · 10 with PGA · 9 with PGV · 1 resets",
                "Vertical motion understates horizontal shaking; no intensity",
            ]
        );
        lane.windows.push(Window {
            window_index: 11,
            window_start_utc: start,
            window_end_exclusive_utc: eew_domain::UtcTimestamp::from_unix_nanos(1_000_000_000)
                .unwrap(),
            reference_capture_record_id: "record".to_owned(),
            pga: peak(Some(0.0123), None),
            pgv: peak(None, Some("conversion_warmup")),
            reset: false,
        });
        assert_eq!(
            super::vertical_motion_lines(&lane)[1],
            "PGA 1.23e-2 m/s² · PGV unavailable (conversion warmup)"
        );
    }

    #[test]
    fn ntp_clock_summary_renders_synced_and_fallback_states() {
        let now = Instant::now();
        let backend = BackendView {
            connection: Connection::Compatible,
            publication_received_at: now,
            ..Default::default()
        };
        let mut monitor = Monitor {
            schema_version: SCHEMA.to_owned(),
            stations: vec![station("CI", "active")],
            ntp_clock: Some(eew_core::NtpClockSnapshot::from_measurement(
                &eew_core::NtpMeasurement {
                    server: "time.cloudflare.com:123".to_owned(),
                    stratum: 3,
                    offset_nanos: 4_120_000_000,
                    round_trip_nanos: 20_000_000,
                    root_delay_nanos: 2_000_000,
                    root_dispersion_nanos: 5_000_000,
                    uncertainty_nanos: 16_000_000,
                },
            )),
        };
        let (summary, synced) = super::ntp_clock_summary(&monitor).unwrap();
        assert!(synced);
        assert!(summary.contains("+4120 ms"), "{summary}");
        assert!(summary.contains("time.cloudflare.com:123"), "{summary}");

        let tree = crate::a11y::tree_of(|ui| {
            assert_eq!(
                show(ui, &backend, &monitor, &Projected::default(), now),
                None
            );
        });
        let text = tree
            .nodes
            .iter()
            .flat_map(|(_, node)| [node.label(), node.value()])
            .flatten()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("NTP +4120 ms"), "{text}");

        monitor.ntp_clock = Some(eew_core::NtpClockSnapshot::failed("UDP timeout"));
        let (fallback, synced) = super::ntp_clock_summary(&monitor).unwrap();
        assert!(!synced);
        assert!(fallback.contains("host clock fallback"), "{fallback}");
        assert!(fallback.contains("UDP timeout"), "{fallback}");
    }

    #[test]
    fn current_map_ratio_uses_live_display_ratio_while_fresh_and_clears_when_stale() {
        use eew_backend::live_station::display_ratio::{
            DISPLAY_RATIO_THRESHOLD_MILLIS, DisplayRatio,
        };
        use eew_protocol::OpaqueId;

        let now = Instant::now();
        let backend = BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            connection: Connection::Compatible,
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(3_000_000_010)),
            publication_received_at: now,
            ..Default::default()
        };
        let mut s = station("CI", "live");
        s.station = "PASC".to_owned();
        let source = "FDSN:CI_PASC_00_H_N_Z".to_owned();
        s.health.configured_sources = vec![source.clone()];
        s.health.channels[0].canonical_source = source.clone();
        s.health.channels[0].receipt_monotonic = MonotonicTimestamp::from_nanos(2_000_000_010);
        s.health.observed.monotonic = MonotonicTimestamp::from_nanos(2_000_000_012);
        s.display_ratio = Some(DisplayRatio {
            peak_60s_millis: 1_840,
            latest_millis: 1_420,
            threshold_millis: DISPLAY_RATIO_THRESHOLD_MILLIS,
            settling: true,
            updated_monotonic: MonotonicTimestamp::from_nanos(2_000_000_010),
            canonical_source: source.clone(),
        });
        let monitor = Monitor {
            schema_version: SCHEMA.to_owned(),
            stations: vec![s.clone()],
            ntp_clock: None,
        };
        let mut cut = development_station_health_for_tests();
        cut.product_id = OpaqueId::new("product_id", PRODUCT_ID).unwrap();
        cut.payload_schema_version = SCHEMA.to_owned();
        cut.payload = serde_json::to_value(&monitor).unwrap();
        let projected = Projected::from_envelopes(&[cut]);

        let ratio = super::current_map_ratio(
            &backend,
            &projected,
            std::slice::from_ref(&source),
            now,
            None,
        )
        .unwrap();
        assert!(ratio.display_only);
        assert!(ratio.settling);
        assert!(!ratio.open());
        assert_eq!(ratio.label(), "~1.84");
        let line =
            super::display_ratio_line(&backend, &projected, std::slice::from_ref(&source), now)
                .unwrap();
        assert!(line.contains("1.84") && line.contains("settling"), "{line}");

        // Once receipt lease expires, map ratio clears honestly instead of lingering.
        let expired = now + Duration::from_nanos(s.health.receipt_stale_after_nanos);
        assert_eq!(
            super::current_map_ratio(&backend, &projected, &[source], expired, None),
            None
        );
    }
}
