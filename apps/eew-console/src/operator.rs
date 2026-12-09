//! Native watch window, workspace controls and geographic station inspection.
use crate::{
    Console, SideTab, View,
    alerts::Presentation,
    brand,
    client::BackendView,
    field_ui, map_interaction, paint, panels,
    projection::Projected,
    scene,
    setup::{Applied, PersonalWatchReview},
    setup_guide::AlertReadiness,
    station_array::{self, Coverage, Station},
    station_monitor::{DetectorRatio, FeedActivity, feed_activity},
    theme, views, waveform_view,
};
use eew_backend::{
    decision::{DECISION_VIEW_SCHEMA, DecisionViewScope},
    live_station::view::{
        REGIONAL_JOURNAL_BYTE_LIMIT, REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED,
        REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
    },
    site::policy::{
        EVALUATIONS_SCHEMA, PREVIEW_SCHEMA, PreviewRow, PreviewScope,
        current::{self, CurrentSiteDecisionStatus, UnavailableReason},
        site_identity,
    },
};
use eew_protocol::{
    BackendMode, Lifecycle, MonitoredSite, OpaqueId, ProductEnvelope, ProductKind,
    ProtocolTimestamp, SitePersistencePolicy,
};
use eew_viz::{
    camera::{DisplayTransform, GeographicBounds},
    layers::Layer,
    layout::Rect as VizRect,
    raster::Point,
    tokens::neutral,
};
use egui::{Align, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use std::{
    borrow::Cow,
    time::{Duration, Instant},
};

mod map_menu;

const ARCHIVE_PATH_BYTE_LIMIT: usize = 4_096;
/// Where this pass drew the alert band's bottom edge, for the setup panel.
const BAND_BOTTOM: &str = "watch alert band bottom";

/// After "Play the recorded demo" sent a restart: `Some(true)` to play now
/// that it completed, `Some(false)` to keep waiting, `None` to give up when
/// it was refused, failed or superseded (the transport then shows the truth).
fn demo_restart_next(phase: Option<&crate::client::delivery::Phase>) -> Option<bool> {
    use crate::client::delivery::Phase;
    use eew_protocol::CommandStatus;
    match phase? {
        Phase::Acknowledged(CommandStatus::Completed) => Some(true),
        Phase::Queued | Phase::Sent | Phase::Acknowledged(CommandStatus::Accepted) => Some(false),
        _ => None,
    }
}

fn journal_status(projected: &Projected) -> Option<&'static str> {
    projected
        .live_station_healths()
        .find_map(|health| match health.failure_category.as_deref() {
            Some(REGIONAL_JOURNAL_BYTE_LIMIT) => Some("Journal byte limit"),
            Some(REGIONAL_JOURNAL_FREE_SPACE_RESERVE) => Some("Journal free-space reserve"),
            Some(REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED) => {
                Some("Journal finalization unconfirmed")
            }
            _ => None,
        })
}

#[derive(Default)]
pub(super) struct Workspace {
    map_menu: map_menu::Reveal,
    pub details: bool,
    pub watch_stations: bool,
    pub private_sites: bool,
    watch_science: bool,
    pub dark: bool,
    pub opacity: Option<f32>,
    pub intensity: bool,
    /// Station labels add the current peak STA/LTA ratio.
    pub detector_ratio: bool,
    pub station: Option<String>,
    hover: Option<(String, Instant)>,
    scope: (Option<String>, Option<String>, Option<String>),
    pub withdrawal: Option<String>,
    pub(super) card_rect: Option<Rect>,
    pub(super) monitor_test: bool,
    pub linked_dock: bool,
    pub dock_beside: bool,
    pub diagnostics: bool,
    pub open_recording: bool,
    pub current_capture: bool,
    recording_path: String,
    pub focus_trace: bool,
    pub capture_alert_update: bool,
    site_time: crate::client::SitePublicationGuard,
    /// Stations, published layers and trace dock hidden under the first-run
    /// setup overlay, restored if setup closes without applying a layout.
    bare_map: Option<(bool, bool, bool)>,
}

impl Workspace {
    /// On a fresh install the map stays bare under the setup overlay: no
    /// stations, no published layers and no trace dock.
    pub(super) fn map_only(&mut self) {
        self.bare_map
            .get_or_insert((self.watch_stations, self.watch_science, self.linked_dock));
        self.watch_stations = false;
        self.watch_science = false;
        self.linked_dock = false;
    }

    /// Restores the map once the setup overlay is gone, for example after
    /// Escape or an alert that defers setup.
    pub(super) fn end_map_only(&mut self) {
        if let Some((stations, science, dock)) = self.bare_map.take() {
            self.watch_stations = stations;
            self.watch_science = science;
            self.linked_dock = dock;
        }
    }

    pub(super) fn apply_startup_layout(&mut self, layout: crate::setup::StartupLayout) {
        use crate::setup::TraceDock;
        self.bare_map = None;
        self.dismiss();
        self.watch_stations = true;
        self.watch_science = true;
        self.private_sites = false;
        self.linked_dock = layout.home == View::Map && layout.dock != TraceDock::Closed;
        self.dock_beside = layout.dock == TraceDock::Beside;
    }
    pub(super) fn dismiss(&mut self) {
        self.monitor_test = false;
        self.details = false;
        self.station = None;
        self.hover = None;
    }
}
pub(super) fn home_bounds() -> Result<GeographicBounds, eew_viz::camera::CameraError> {
    GeographicBounds::new(33.62, 34.13, -118.73, -118.03)
}
pub(super) fn mode(mode: Option<BackendMode>) -> &'static str {
    match mode {
        Some(BackendMode::ArchiveReplay) => "Historical replay",
        Some(BackendMode::OfflineDemo) => "Authored demo",
        Some(BackendMode::LiveShadow) => "Live monitoring · UTC unverified",
        None => "Service offline",
    }
}
pub(super) fn symbol(
    p: &egui::Painter,
    at: Pos2,
    coverage: Coverage,
    selected: bool,
    stale: bool,
    dark: bool,
) {
    let ink = if dark {
        Color32::from_rgb(162, 221, 199)
    } else {
        Color32::from_rgb(26, 83, 76)
    };
    let halo = if dark {
        Color32::from_rgb(26, 43, 43)
    } else {
        Color32::from_rgb(247, 247, 231)
    };
    let tri = [
        at + vec2(0., -5.6),
        at + vec2(5.4, 4.3),
        at + vec2(-5.4, 4.3),
    ];
    p.add(egui::Shape::convex_polygon(
        tri.to_vec(),
        halo,
        Stroke::new(4_f32, halo),
    ));
    let fill = if coverage == Coverage::Available {
        ink
    } else {
        halo
    };
    p.add(egui::Shape::convex_polygon(
        tri.to_vec(),
        fill,
        Stroke::new(1.45_f32, ink),
    ));
    if coverage == Coverage::Partial {
        p.add(egui::Shape::convex_polygon(
            vec![tri[0], at + vec2(0., 4.3), tri[2]],
            ink,
            Stroke::NONE,
        ));
    }
    if coverage == Coverage::Gap {
        p.line_segment(
            [at + vec2(-2.4, 1.7), at + vec2(2.4, 1.7)],
            Stroke::new(1.5_f32, ink),
        );
    }
    if stale {
        let c = at + vec2(6., -5.5);
        p.circle(c, 3.5, halo, Stroke::new(1_f32, ink));
        p.add(egui::Shape::line(
            vec![c - vec2(0., 2.), c, c + vec2(1.7, 0.7)],
            Stroke::new(1_f32, ink),
        ));
    }
    if selected {
        let r = if stale { 11.8 } else { 9.7 };
        for x in [-1., 1.] {
            for y in [-1., 1.] {
                let corner = at + vec2(x * r, y * r);
                let path = vec![corner - vec2(x * 3., 0.), corner, corner - vec2(0., y * 3.)];
                p.add(egui::Shape::line(path.clone(), Stroke::new(3.1_f32, halo)));
                p.add(egui::Shape::line(path, Stroke::new(1.6_f32, ink)));
            }
        }
    }
}
/// The saved location in Map + alert: a pin, a label and, when it is larger
/// than the pin, the declared uncertainty radius. Callers omit it from
/// shareable captures. Returns the area labels should avoid.
fn paint_my_location(
    p: &egui::Painter,
    tx: DisplayTransform,
    site: &MonitoredSite,
    frame: Rect,
) -> Option<Rect> {
    let point = tx.project(site.latitude_degrees, site.longitude_degrees);
    let at = pos2(point.x, point.y);
    if !frame.contains(at) {
        return None;
    }
    let accent = theme::paint(neutral::ACCENT);
    let north = tx.project(
        site.latitude_degrees + site.horizontal_uncertainty_metres / 111_320.0,
        site.longitude_degrees,
    );
    let radius = (at.y - north.y).abs();
    if radius > 10.0 && radius < frame.width() {
        p.circle(
            at,
            radius,
            accent.gamma_multiply(0.08),
            Stroke::new(1.0_f32, accent.gamma_multiply(0.6)),
        );
    }
    Some(paint_location_badge(p, at, frame, accent))
}

fn paint_location_badge(p: &egui::Painter, at: Pos2, frame: Rect, accent: Color32) -> Rect {
    const CASING_RADIUS: f32 = 10.0;
    const LABEL_GAP: f32 = 8.0;

    let surface = theme::paint(neutral::CANVAS);
    let ink = theme::paint(neutral::TEXT_PRIMARY);
    p.circle_filled(at, CASING_RADIUS, surface);
    p.circle_stroke(at, 8.0, Stroke::new(2.0_f32, accent));
    p.circle_filled(at, 3.5, accent);
    let marker = Rect::from_center_size(at, vec2(2.0 * CASING_RADIUS, 2.0 * CASING_RADIUS));
    let galley = p.layout_no_wrap("Your location".to_owned(), FontId::proportional(12.0), ink);
    let padding = vec2(5.0, 3.0);
    let size = galley.size() + 2.0 * padding;
    if size.y > frame.height() {
        return marker;
    }

    let right = marker.right() + LABEL_GAP;
    let left = marker.left() - LABEL_GAP - size.x;
    let x = if right + size.x <= frame.right() {
        right
    } else if left >= frame.left() {
        left
    } else {
        return marker;
    };
    let y = (at.y - size.y / 2.0).clamp(frame.top(), frame.bottom() - size.y);
    let label = Rect::from_min_size(pos2(x, y), size);
    p.rect(
        label,
        3,
        surface,
        Stroke::new(1.0_f32, theme::paint(neutral::BORDER_STRONG)),
        egui::StrokeKind::Inside,
    );
    p.galley(label.min + padding, galley, ink);
    label.union(marker)
}

fn screen(tx: DisplayTransform, location: &eew_products::geometry::GeoPoint) -> Pos2 {
    let p = tx.project_point(location);
    pos2(p.x, p.y)
}
fn detail_field(ui: &mut Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.add_sized(
            [158., ui.spacing().interact_size.y],
            egui::Label::new(RichText::new(label).small()).truncate(),
        );
        ui.add(egui::Label::new(value).truncate())
            .on_hover_text(value);
    });
}

struct Summary {
    title: Cow<'static, str>,
    detail: Cow<'static, str>,
    level: Option<crate::alerts::Level>,
    repaint_after: Option<Duration>,
    show_site_evidence: bool,
    readiness: AlertReadiness,
}

const NO_SHAKING_ALERT: &str = "No shaking alert";

impl Summary {
    fn inactive(title: &'static str, detail: impl Into<Cow<'static, str>>) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
            level: None,
            repaint_after: None,
            show_site_evidence: false,
            readiness: AlertReadiness::Unavailable,
        }
    }

    fn unavailable(reason: &'static str) -> Self {
        Self::inactive("Alert status unavailable", reason)
    }

    fn is_active_site_alert(&self) -> bool {
        self.show_site_evidence && self.level.is_some()
    }
}

#[derive(Clone, Copy)]
struct WatchTime {
    now: Instant,
    site: Option<crate::client::SitePublicationTime>,
}

fn summary(
    backend: &BackendView,
    projected: &Projected,
    presentations: &[Presentation],
    selected_site: Option<&OpaqueId>,
    shareable_capture: bool,
    fallback_detail: Option<&str>,
    time: WatchTime,
) -> Summary {
    let now = time.now;
    if shareable_capture {
        return Summary::unavailable("Decision data omitted from shareable capture");
    }
    if !backend.connection.is_current() {
        use crate::client::Connection;
        return Summary::unavailable(match &backend.connection {
            Connection::Incompatible { .. } => {
                "The service is incompatible with this version of ShakeMon."
            }
            Connection::BackendFailed { .. } => "ShakeMon could not reach the alert service.",
            Connection::CatchingUp | Connection::Resnapshotting => {
                "Refreshing alert status from the ShakeMon service."
            }
            _ => "Waiting to connect to the ShakeMon service.",
        });
    }
    if backend.replay_clock_stale_at(now) {
        return Summary::unavailable("Playback timing is out of date.");
    }
    if backend.mode == Some(BackendMode::LiveShadow)
        && let Some(current) = current_site_summary(backend, projected, selected_site, time)
    {
        return current;
    }
    match projected.decision_views() {
        [owner] => {
            let view = &owner.view;
            if view.scope != DecisionViewScope::Admitted
                || view.storage_faulted
                || view.lease_clock_faulted
            {
                return Summary::unavailable("See Details for the last recorded alert.");
            }
            // Within one admitted owner, show its newest recorded active identity.
            // If none are active, the latest terminal record names its own state.
            if let Some(record) = owner.records.iter().max_by_key(|record| {
                (
                    !record.state.is_terminal(),
                    record.identity.decision_id.sequence,
                    record.identity.revision,
                )
            }) {
                return Summary {
                    title: format!("Recorded alert · {:?}", record.state).into(),
                    detail: format!(
                        "Revision {} · Current alert status is unknown.",
                        record.identity.revision,
                    )
                    .into(),
                    // A recorded checkpoint does not establish a current site lease.
                    level: None,
                    repaint_after: None,
                    show_site_evidence: false,
                    readiness: AlertReadiness::Unavailable,
                };
            }
        }
        [] => {
            if backend
                .products
                .iter()
                .any(|product| product.payload_schema_version == DECISION_VIEW_SCHEMA)
            {
                return Summary::unavailable("See Details for the last recorded alert.");
            }
        }
        _ => {
            return Summary::unavailable(
                "ShakeMon received conflicting alert records. See Details.",
            );
        }
    }
    if let Some(presentation) = presentations
        .iter()
        .max_by(|a, b| a.level.cmp(&b.level).then_with(|| a.id.cmp(&b.id)))
    {
        let expiry = backend
            .products
            .iter()
            .find(|p| p.product_id == presentation.id && p.revision == presentation.revision)
            .and_then(|p| p.expiry_utc);
        return Summary {
            title: "Local alert preview".into(),
            detail: match expiry {
                Some(time) => format!(
                    "Revision {} · {} · expiry {time}",
                    presentation.revision, presentation.producer.component
                ),
                None => format!(
                    "Revision {} · {} · {}",
                    presentation.revision,
                    presentation.producer.component,
                    presentation.level.label()
                ),
            }
            .into(),
            level: Some(presentation.level),
            repaint_after: None,
            show_site_evidence: false,
            readiness: AlertReadiness::Unavailable,
        };
    }
    if let Some(terminal) = legacy_terminal(backend) {
        return Summary {
            title: format!("{:?} decision preview", terminal.lifecycle).into(),
            detail: format!(
                "Revision {} · {}",
                terminal.revision, terminal.producer.component
            )
            .into(),
            level: None,
            repaint_after: None,
            show_site_evidence: false,
            readiness: AlertReadiness::Unavailable,
        };
    }
    if backend.products.iter().any(|p| {
        p.product_kind == ProductKind::ExperimentalDecision
            && !matches!(
                p.payload_schema_version.as_str(),
                PREVIEW_SCHEMA | EVALUATIONS_SCHEMA
            )
    }) {
        return Summary::unavailable("The alert preview could not be loaded.");
    }
    if let Some(detail) = fallback_detail {
        return Summary::inactive("Shaking alerts unavailable", detail.to_owned());
    }
    match backend.mode {
        Some(BackendMode::ArchiveReplay) => {
            recorded_site_summary(backend, projected, selected_site)
        }
        Some(BackendMode::LiveShadow) => live_feed_summary(feed_activity(backend, projected, now)),
        Some(BackendMode::OfflineDemo) => {
            Summary::inactive("No live alerts", "Showing demonstration data")
        }
        None => Summary::inactive(
            "Shaking alerts unavailable",
            "There is no current alert status for your location.",
        ),
    }
}

fn current_site_summary(
    backend: &BackendView,
    projected: &Projected,
    selected_site: Option<&OpaqueId>,
    time: WatchTime,
) -> Option<Summary> {
    let Some(view) = projected.current_site_decision() else {
        return backend
            .products
            .iter()
            .any(|product| product.payload_schema_version == current::SCHEMA)
            .then(|| Summary::unavailable("ShakeMon could not verify the latest alert data."));
    };
    if backend.site_registry_recovery_required() {
        return Some(Summary::unavailable(
            "ShakeMon could not verify the saved monitoring location.",
        ));
    }
    if !matches!(&view.status, CurrentSiteDecisionStatus::Unavailable { .. })
        && selected_site != Some(&view.site_id)
    {
        return Some(Summary::unavailable(
            "Select the location this alert service is monitoring.",
        ));
    }
    Some(match &view.status {
        CurrentSiteDecisionStatus::Active {
            record,
            valid_until_monotonic,
            valid_until_utc_nanos,
            ..
        } => {
            let remaining = match site_decision_remaining(
                backend,
                time,
                record.generated_at_monotonic,
                *valid_until_monotonic,
                *valid_until_utc_nanos,
            ) {
                Ok(remaining) => remaining,
                Err(reason) => return Some(Summary::unavailable(reason)),
            };
            Summary {
                title: "Shaking alert active".into(),
                detail: format!("Revision {} · observed motion", record.identity.revision).into(),
                level: Some(crate::alerts::Level::Watch),
                repaint_after: Some(remaining),
                show_site_evidence: true,
                readiness: AlertReadiness::Active,
            }
        }
        CurrentSiteDecisionStatus::EvaluatedBelowThreshold {
            evaluated_at,
            valid_until_monotonic,
            valid_until_utc_nanos,
            ..
        } => {
            let remaining = match site_decision_remaining(
                backend,
                time,
                evaluated_at.monotonic,
                *valid_until_monotonic,
                *valid_until_utc_nanos,
            ) {
                Ok(remaining) => remaining,
                Err(reason) => return Some(Summary::unavailable(reason)),
            };
            let activity = feed_activity(backend, projected, time.now);
            let mut summary = if activity.refresh_after().is_some() {
                let mut quiet = Summary::inactive(
                    NO_SHAKING_ALERT,
                    "Recent measurements near you are below the alert level.",
                );
                quiet.readiness = AlertReadiness::Monitoring;
                quiet
            } else {
                live_feed_summary(activity)
            };
            // The original decision lease still bounds inspection. The feed can
            // age out earlier and remove the quiet headline from the map.
            summary.repaint_after =
                Some(remaining.min(activity.refresh_after().unwrap_or(remaining)));
            summary.show_site_evidence = true;
            summary
        }
        CurrentSiteDecisionStatus::Terminal { record, .. } => Summary {
            title: format!("Last shaking alert · {:?}", record.state).into(),
            detail: format!(
                "Revision {} · based on measured shaking",
                record.identity.revision
            )
            .into(),
            level: None,
            repaint_after: None,
            show_site_evidence: true,
            readiness: AlertReadiness::PreviousAlert,
        },
        CurrentSiteDecisionStatus::Unavailable { reason } => Summary::unavailable(match reason {
            UnavailableReason::AwaitingDecision | UnavailableReason::ParentUnavailable => {
                return Some(waiting_for_site_alert(
                    feed_activity(backend, projected, time.now),
                    selected_site == Some(&view.site_id),
                    time.site,
                    *reason,
                ));
            }
            UnavailableReason::RegistryMismatch => {
                "The alert service has not picked up your saved location or alert settings yet."
            }
            UnavailableReason::LeaseElapsed => "The last shaking assessment has expired.",
            UnavailableReason::WorkerUnavailable => {
                "The alert service is unable to check for shaking."
            }
            UnavailableReason::ClockUnavailable => "ShakeMon could not verify the alert timing.",
        }),
    })
}

/// Haversine distance on a 6,371 km sphere, adequate for a display scale.
fn great_circle_metres(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (p1, p2) = (lat1.to_radians(), lat2.to_radians());
    let dp = p2 - p1;
    let dl = (lon2 - lon1).to_radians();
    let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    2.0 * 6_371_000.0 * a.sqrt().asin()
}

fn site_decision_remaining(
    backend: &BackendView,
    time: WatchTime,
    began: eew_domain::MonotonicTimestamp,
    deadline: eew_domain::MonotonicTimestamp,
    utc_deadline: i64,
) -> Result<Duration, &'static str> {
    use crate::client::SitePublicationError;
    backend
        .site_publication_remaining(time.site, began, deadline, utc_deadline)
        .map_err(|error| match error {
            SitePublicationError::ClockUnavailable => "ShakeMon could not verify the alert timing.",
            SitePublicationError::Elapsed => "The last shaking assessment has expired.",
            SitePublicationError::WriterSilent => {
                "Waiting for a current update from the alert service."
            }
        })
}

fn live_feed_summary(activity: FeedActivity) -> Summary {
    let (title, detail) = activity.readout();
    let detail = match activity {
        FeedActivity::Receiving {
            stations,
            configured,
            ..
        } => format!(
            "{stations}/{configured} stations · Alert setup is unconfirmed for this location."
        )
        .into(),
        _ => detail,
    };
    let mut summary = Summary::inactive(title, detail);
    summary.repaint_after = activity.refresh_after();
    summary
}

fn waiting_for_site_alert(
    activity: FeedActivity,
    matches_site: bool,
    publication: Option<crate::client::SitePublicationTime>,
    reason: UnavailableReason,
) -> Summary {
    let Some(receipt_remaining) = activity.refresh_after() else {
        return live_feed_summary(activity);
    };
    if !matches_site {
        return Summary::unavailable("Review which location ShakeMon monitors for alerts.");
    }
    let Some(writer_remaining) = publication.and_then(|clock| {
        current::PUBLICATION_TIMEOUT
            .checked_sub(clock.writer_age)
            .filter(|delay| !delay.is_zero())
    }) else {
        let detail = if reason == UnavailableReason::ParentUnavailable {
            "The last assessment lacked usable shaking measurements near your location. Waiting for a current update from the alert service."
        } else {
            "Waiting for a current update from the alert service."
        };
        let mut unavailable = Summary::unavailable(detail);
        unavailable.repaint_after = Some(receipt_remaining);
        return unavailable;
    };
    let mut summary = if reason == UnavailableReason::ParentUnavailable {
        let mut waiting = Summary::inactive(
            "Waiting for usable shaking data",
            "Stations are sending data. ShakeMon needs usable measurements near you to check for shaking.",
        );
        waiting.readiness = AlertReadiness::WaitingForMeasurements;
        waiting
    } else {
        let mut monitoring = Summary::inactive(
            NO_SHAKING_ALERT,
            "Monitoring for shaking near you. Alerts appear in this window.",
        );
        monitoring.readiness = AlertReadiness::Monitoring;
        monitoring
    };
    summary.repaint_after = Some(receipt_remaining.min(writer_remaining));
    summary
}

fn personal_watch_review<'a>(
    state: &crate::site_ui::State,
    backend: &BackendView,
    projected: &'a Projected,
    time: WatchTime,
    wall: Option<ProtocolTimestamp>,
) -> PersonalWatchReview<'a> {
    let mut review = PersonalWatchReview {
        feed: "Regional live feed unavailable",
        clock: "No current timing from the alert service",
        policy: "Alerts are unavailable for this location".to_owned(),
        site: None,
        ready: false,
        repaint_after: None,
        preference_error: None,
    };
    if !backend.connection.is_current() {
        review.feed = "Connecting to the ShakeMon service";
        return review;
    }
    if backend.mode != Some(BackendMode::LiveShadow) {
        review.feed = "Connect to live station data to check alerts";
        return review;
    }
    if projected.regional_station_monitor().is_none() {
        return review;
    }
    let activity = feed_activity(backend, projected, time.now);
    let receipt_remaining = activity.refresh_after();
    review.feed = match activity {
        FeedActivity::Unavailable(reason) => journal_status(projected).unwrap_or(reason),
        _ => activity.readout().0,
    };
    let publication = backend.site_publication_time_at(time.now, wall);
    let writer_remaining = publication.and_then(|clock| {
        current::PUBLICATION_TIMEOUT
            .checked_sub(clock.writer_age)
            .filter(|delay| !delay.is_zero())
    });
    review.clock = match (publication, writer_remaining) {
        (None, _) => "Alert timing is unavailable",
        (_, None) => "Waiting for an update from the alert service",
        _ => "Local timing available · system UTC unverified",
    };
    review.repaint_after = [receipt_remaining, writer_remaining]
        .into_iter()
        .flatten()
        .min();
    if backend.site_registry_recovery_required() {
        review.policy = "ShakeMon could not verify the saved monitoring location.".to_owned();
        return review;
    }
    let site = match state.configured_watch_site(projected, backend) {
        Ok(site) => site,
        Err(reason) => {
            review.policy = reason.to_owned();
            return review;
        }
    };
    review.site = Some(site);
    let status = projected.current_site_decision().map(|view| &view.status);
    let awaiting = matches!(
        status,
        Some(CurrentSiteDecisionStatus::Unavailable {
            reason: UnavailableReason::AwaitingDecision,
        })
    );
    let summary = current_site_summary(backend, projected, Some(&site.site_id), time);
    let policy_usable = awaiting
        || summary
            .as_ref()
            .is_some_and(|summary| summary.show_site_evidence);
    review.policy = match status {
        _ if awaiting => "Alert settings are in place for this location".to_owned(),
        Some(CurrentSiteDecisionStatus::Terminal { record, .. }) if policy_usable => {
            format!("Observed motion · recorded {:?} decision", record.state)
        }
        _ if policy_usable => "Current shaking assessment from station measurements".to_owned(),
        _ => summary
            .as_ref()
            .map_or(
                "ShakeMon could not confirm alert readiness for this location.",
                |summary| summary.detail.as_ref(),
            )
            .to_owned(),
    };
    review.repaint_after = [
        review.repaint_after,
        summary.and_then(|summary| summary.repaint_after),
    ]
    .into_iter()
    .flatten()
    .min();
    review.preference_error = state.watch_preference_error().or_else(|| {
        (!state.can_remember_watch_site()).then_some("Private settings are unavailable.")
    });
    review.ready = receipt_remaining.is_some()
        && writer_remaining.is_some()
        && policy_usable
        && state.can_remember_watch_site();
    review
}

fn recorded_site_summary(
    backend: &BackendView,
    projected: &Projected,
    selected_site: Option<&OpaqueId>,
) -> Summary {
    let unavailable = |reason| Summary::inactive("Shaking alerts unavailable", reason);
    let preview = match projected.site_policy_previews() {
        [] => return unavailable("This recording has no site alert assessment."),
        [preview] => preview,
        _ => return unavailable("This recording has conflicting alert assessments."),
    };
    let policy = &preview.product.payload;
    if preview.product.lifecycle != Lifecycle::Active || policy.scope != PreviewScope::Evaluated {
        return unavailable("Shaking could not be assessed at this point in the recording.");
    }
    let Some(site) = selected_site
        .and_then(|id| projected.site(id))
        .map(|site| &site.payload)
        .filter(|site| site.active)
    else {
        return unavailable("Select a location to see its recorded shaking assessment.");
    };
    let Some(profile) = site.local_decision_profile_id.as_ref().and_then(|id| {
        policy
            .config
            .profiles
            .iter()
            .find(|profile| profile.policy_id == id.as_str())
    }) else {
        return unavailable("The recording has no alert settings for the selected location.");
    };
    if !backend.clock.is_some_and(|clock| {
        clock.replay_position_ns == Some(policy.evaluated_replay_nanos)
            && clock
                .data_time_utc
                .is_some_and(|time| time.unix_nanos() == policy.evaluated_unix_nanos)
    }) {
        return unavailable("The alert assessment is from a different point in the recording.");
    }
    let mut rows = policy.rows.iter().enumerate().filter(|(_, row)| {
        let evaluation = &row.evaluation;
        evaluation.site_id == site.site_id.as_str()
            && evaluation.site_revision == site.revision.get()
            && evaluation.policy_id == profile.policy_id
    });
    let Some(first) = rows.next() else {
        return unavailable(
            "There is no below-alert-level assessment for this location in the recording.",
        );
    };
    let Ok(target) = site_identity(site.site_id.as_str()) else {
        return unavailable("Selected site identity unavailable");
    };
    let selected_policy = first.1.evaluation.policy_sha256;
    // The target identity remains stable across site revisions. The preview
    // validates each evaluation's profile digest against its configuration.
    if preview.records.iter().any(|record| {
        !record.state.is_terminal()
            && record
                .basis
                .targets
                .iter()
                .any(|reference| reference.identity_sha256 == target)
            && (record.basis.policy_sha256 == selected_policy
                || !policy.rows.iter().any(|row| {
                    row.evaluation.policy_id != profile.policy_id
                        && row.evaluation.policy_sha256 == record.basis.policy_sha256
                }))
    }) {
        return unavailable("An alert was active for this location in the recording.");
    }
    let evaluated_below_threshold = |(index, row): (usize, &PreviewRow)| {
        preview.bound_rows.get(index) == Some(&true)
            && row.desired_level.is_none()
            && row.evaluation.score.unavailable.is_none()
            && row.evaluation.score.value.is_some_and(|score| {
                profile
                    .levels
                    .first()
                    .is_some_and(|level| score < level.issue_score)
            })
    };
    if evaluated_below_threshold(first) && rows.all(evaluated_below_threshold) {
        Summary::inactive(
            "Shaking below alert level in replay",
            "The recorded assessment for this location is below the alert level.",
        )
    } else {
        unavailable("There is no below-alert-level assessment for this location in the recording.")
    }
}

fn legacy_terminal(backend: &BackendView) -> Option<&ProductEnvelope> {
    backend
        .products
        .iter()
        .filter(|p| {
            p.product_kind == ProductKind::ExperimentalDecision
                && matches!(p.lifecycle, Lifecycle::Cancelled | Lifecycle::Expired)
        })
        .max_by(|a, b| {
            a.effective_utc
                .cmp(&b.effective_utc)
                .then_with(|| a.product_id.cmp(&b.product_id))
        })
}

pub(super) fn alert_face(
    ui: &mut Ui,
    width: f32,
    scope: &str,
    headline: &str,
    detail: &str,
    level: Option<crate::alerts::Level>,
    action: Option<&str>,
) -> bool {
    alert_card(
        ui,
        width,
        scope,
        headline,
        detail,
        &crate::alert_card::Facts::default(),
        level,
        action,
    )
}

/// The card with its optional tiers: timing range, shaking, the conditional
/// action note, source and revision, then data age and the official pointer.
#[allow(
    clippy::too_many_arguments,
    reason = "one call per card state keeps the face and its tiers together"
)]
pub(super) fn alert_card(
    ui: &mut Ui,
    width: f32,
    scope: &str,
    headline: &str,
    detail: &str,
    facts: &crate::alert_card::Facts,
    level: Option<crate::alerts::Level>,
    action: Option<&str>,
) -> bool {
    let background = theme::paint(neutral::CANVAS);
    let ink = theme::paint(neutral::TEXT_PRIMARY);
    let soft = theme::paint(neutral::TEXT_SECONDARY);
    let accent = match level {
        Some(crate::alerts::Level::Warning) => theme::paint(eew_viz::tokens::status::FAIL),
        Some(_) => theme::paint(eew_viz::tokens::status::WARN),
        None => theme::paint(neutral::ACCENT),
    };
    let mut clicked = false;
    egui::Frame::window(ui.style())
        .fill(background)
        .inner_margin(10)
        .show(ui, |ui| {
            ui.set_width((width - 22.).max(135.));
            ui.spacing_mut().item_spacing.y = 3.;
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(17., 17.), Sense::hover());
                brand::paint(ui.painter(), r, accent);
                ui.label(RichText::new(scope).size(11.).color(soft));
            });
            ui.horizontal(|ui| {
                let reserve = if action.is_some() { 60. } else { 0. };
                let width = (ui.available_width() - reserve).max(60.);
                ui.allocate_ui_with_layout(
                    vec2(width, 22.),
                    egui::Layout::top_down(Align::LEFT),
                    |ui| {
                        ui.set_width(width);
                        ui.add(
                            egui::Label::new(RichText::new(headline).size(19.).color(ink)).wrap(),
                        );
                    },
                );
                if let Some(action) = action {
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        clicked = ui.button(action).clicked()
                    });
                }
            });
            ui.label(RichText::new(detail).size(11.5).color(soft));
            card_tiers(ui, facts);
        });
    clicked
}

fn card_tiers(ui: &mut Ui, facts: &crate::alert_card::Facts) {
    use crate::alert_card::{ACTION_NOTE, Timing};
    if facts.is_empty() {
        return;
    }
    let soft = theme::paint(neutral::TEXT_SECONDARY);
    ui.add_space(4.);
    if let Some(timing) = facts.timing {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(timing.headline())
                    .size(14.)
                    .strong()
                    .color(theme::paint(neutral::TEXT_PRIMARY)),
            );
            if let Some(horizon) = timing.horizon() {
                ui.label(RichText::new(horizon).size(11.).italics().color(soft));
            }
        });
        if let Timing::Ahead {
            earliest_s,
            latest_s,
        } = timing
        {
            // A 0-60 s track with the expected window shaded; no needle.
            let (track, _) =
                ui.allocate_exact_size(vec2(ui.available_width().min(260.), 8.), Sense::hover());
            let p = ui.painter();
            p.rect_filled(track, 3, theme::paint(neutral::SURFACE_2));
            #[allow(
                clippy::cast_possible_truncation,
                reason = "a 0-60 s fraction maps to screen points"
            )]
            let x = |s: f64| track.left() + track.width() * (s.clamp(0.0, 60.0) / 60.0) as f32;
            let window = Rect::from_min_max(
                pos2(x(earliest_s), track.top()),
                pos2(x(latest_s).max(x(earliest_s) + 3.), track.bottom()),
            );
            p.rect_filled(window, 3, theme::paint(eew_viz::tokens::status::WARN));
        }
        if let Some(basis) = &facts.timing_basis {
            ui.label(RichText::new(basis).size(10.5).color(soft));
        }
    }
    if let Some(shaking) = &facts.shaking {
        ui.label(
            RichText::new(shaking)
                .size(12.)
                .color(theme::paint(neutral::TEXT_PRIMARY)),
        );
    }
    if facts.action {
        ui.label(
            RichText::new(ACTION_NOTE)
                .size(12.)
                .strong()
                .color(theme::paint(neutral::TEXT_PRIMARY)),
        );
    }
    if let Some(source) = &facts.source {
        ui.label(RichText::new(source).size(11.).color(soft));
    }
    if let Some(footer) = &facts.footer {
        ui.label(RichText::new(footer).size(10.5).color(soft));
    }
}
pub(super) fn alerts_workspace(c: &mut Console, ui: &mut Ui, now: Instant) {
    if std::mem::take(&mut c.operator.capture_alert_update) {
        let pages = ui.make_persistent_id("alert pages");
        let state = ui.make_persistent_id("alert example");
        ui.data_mut(|d| {
            d.insert_temp(pages, 2usize);
            d.insert_temp(state, 2usize);
        });
    }
    match theme::tabs(
        ui,
        "alert pages",
        &["Current", "History", "Display preview"],
    ) {
        0 => {
            let alert = c.alert_state(ui.ctx(), now, crate::client::now_timestamp().ok());
            if alert_face(
                ui,
                ui.available_width().min(350.),
                &format!("Experimental · {}", mode(c.backend.mode)),
                &alert.title,
                &alert.detail,
                alert.level,
                Some("Map"),
            ) {
                c.operator.dismiss();
                c.view = View::Watch;
            }
            ui.add_space(8.);
            if let Some(id) = panels::alerts(ui, &c.alerts, &c.presentations) {
                c.alerts.acknowledge(&id);
            }
        }
        1 => views::decision_details(ui, &c.projected, None),
        _ => {
            let states = ["Quiet", "Issue", "Update", "Cancel", "Expiry", "Offline"];
            let choice = theme::tabs(ui, "alert example", &states);
            let (head, body, level) = match choice {
                1 => (
                    "Test alert issued",
                    "Revision 1 · expires 17:31:15 UTC",
                    Some(crate::alerts::Level::Watch),
                ),
                2 => (
                    "Test alert updated",
                    "Revision 2 · expires 17:31:25 UTC",
                    Some(crate::alerts::Level::Warning),
                ),
                3 => (
                    "Test alert cancelled",
                    "Revision 3 · cancelled 17:31:02 UTC",
                    None,
                ),
                4 => (
                    "Test alert expired",
                    "Revision 2 · expired 17:31:25 UTC",
                    None,
                ),
                5 => ("Alert status unavailable", "Service disconnected", None),
                _ => ("No active alert", "Example recording", None),
            };
            if alert_face(
                ui,
                ui.available_width().min(330.),
                "Local display preview · no delivery",
                head,
                body,
                level,
                Some("Reset"),
            ) {
                let key = ui.make_persistent_id("alert example");
                ui.data_mut(|d| d.remove::<usize>(key));
            }
        }
    }
}
/// Station label text for a count-detector tested ratio.
#[cfg_attr(not(test), allow(dead_code))]
fn station_label_text(name: &str, ratio: Option<Option<DetectorRatio>>) -> String {
    match ratio {
        None => name.to_owned(),
        Some(Some(ratio)) => format!("{name} {}", ratio.label()),
        Some(None) => format!("{name} –"),
    }
}

/// Map station label text using either a count-detector ratio or the live
/// 2–5 Hz 60 s sliding peak display ratio.
fn station_map_label_text(
    name: &str,
    ratio: Option<Option<crate::station_monitor::MapRatio>>,
) -> String {
    match ratio {
        None => name.to_owned(),
        Some(Some(ratio)) => format!("{name} {}", ratio.label()),
        Some(None) => format!("{name} –"),
    }
}

fn station_label(
    p: &egui::Painter,
    at: Pos2,
    text: String,
    occupied: &mut Vec<Rect>,
    selected: bool,
    elevated: bool,
    dark: bool,
) {
    let ink = if elevated {
        theme::paint(eew_viz::tokens::status::WARN)
    } else if dark {
        Color32::from_rgb(210, 231, 215)
    } else {
        Color32::from_rgb(28, 68, 60)
    };
    let text = p.layout_no_wrap(text, FontId::monospace(11.), ink);
    for delta in [
        vec2(12., -text.size().y / 2.),
        vec2(-14. - text.size().x, -text.size().y / 2.),
        vec2(-text.size().x / 2., 11.),
        vec2(-text.size().x / 2., -11. - text.size().y),
    ] {
        let r = Rect::from_min_size(at + delta, text.size()).expand2(vec2(3., 1.));
        if !p.clip_rect().contains_rect(r) || occupied.iter().any(|prev| prev.intersects(r)) {
            continue;
        }
        p.rect_filled(
            r,
            2.,
            if dark {
                Color32::from_rgb(33, 52, 51)
            } else {
                Color32::from_rgb(237, 240, 222)
            },
        );
        if selected || elevated {
            p.rect_stroke(r, 2., Stroke::new(1_f32, ink), egui::StrokeKind::Inside);
        }
        p.galley(at + delta, text, ink);
        occupied.push(r.expand(2.));
        return;
    }
}

impl Console {
    pub(super) fn map_shows_private_sites(&self) -> bool {
        self.view == View::Map
            && !self.capture_omits_private_sites()
            && (self.operator.private_sites
                || (self.inspector_visible && self.tab == SideTab::Sites))
    }
    pub(super) fn map_intensity(
        &self,
    ) -> Option<&eew_products::source_intensity::SourceIntensityField> {
        if !self.layers.is_on(Layer::Field) {
            return None;
        }
        let parent = self.projected.map_prediction(self.measure)?;
        self.projected
            .source_intensities()
            .iter()
            .map(|p| &p.payload)
            .find(|f| {
                f.input_prediction.product_id == parent.product_id
                    && f.input_prediction.revision == parent.revision
                    && field_ui::prediction_current(
                        &f.input_prediction,
                        self.backend.position_s(),
                        self.projected.is_live_shadow(),
                    )
            })
    }
    pub(super) fn map_blend(&self) -> (Color32, f32) {
        (
            if self.operator.dark {
                Color32::from_rgb(51, 68, 69)
            } else {
                Color32::from_rgb(235, 234, 222)
            },
            self.operator.opacity.unwrap_or(0.48),
        )
    }
    pub(super) fn reconcile_workspace(&mut self) {
        if !self.backend.connection.is_current() {
            return;
        }
        let scope = (
            self.backend.service_instance_id.clone(),
            self.backend.stream_epoch.clone(),
            self.projected
                .session()
                .and_then(|s| s["session_id"].as_str())
                .map(str::to_owned),
        );
        if self.operator.scope != scope {
            self.operator.scope = scope;
            self.operator.station = None;
            self.operator.hover = None;
            self.operator.withdrawal = None;
            self.array.reset_session();
            self.pinned = None;
            self.field_pinned = None;
            self.selected_field = None;
            self.selected_motion = None;
            self.selected_station_observation = None;
            self.selected_jma_station.clear();
            self.selected_channel = None;
            self.operator.focus_trace = false;
            self.reveal_waveform_channel = false;
            self.map_camera = None;
            self.map_camera_error = None;
            self.map_interactions = Default::default();
            self.live_waveform = Default::default();
        }
    }
    fn program_tools(&mut self, ui: &mut Ui) -> egui::Response {
        let mut open_regions = false;
        let tools = ui.menu_button("Tools", |ui| {
            ui.menu_button("Map sources", crate::atlas::credits);
            if ui.button("Setup and status…").clicked() {
                self.guide.open_status();
                ui.close();
            }
            if ui.button("Station coverage…").clicked() {
                open_regions = true;
                ui.close();
            }
            if !self.capture_omits_private_sites() && ui.button("Review alert setup…").clicked() {
                self.setup.open_personal_review();
                ui.close();
            }
            if ui.button("Alert display and sound…").clicked() {
                self.guide.open_alerts();
                ui.close();
            }
            if ui.button("Startup layout…").clicked() {
                self.setup.open();
                ui.close();
            }
            if ui.button("Connection and alerts").clicked() {
                self.system_visible = true;
                ui.close();
            }
            if ui
                .add_enabled(
                    self.backend.can_open_replay()
                        && !self.requests.opening_session()
                        && !self.requests.withholding_region_watch(),
                    egui::Button::new("Open recording…"),
                )
                .clicked()
            {
                self.operator.open_recording = true;
                ui.close();
            }
            if ui.button(crate::glyphs::KEYS).clicked() {
                self.shortcuts_visible = true;
                ui.close();
            }
            ui.checkbox(&mut self.operator.dark, "Night palette");
        });
        if open_regions {
            self.regions.open(&self.backend, Some(&tools.response));
        }
        tools.response
    }
    pub(super) fn command_strip(&mut self, ctx: &egui::Context, stale: bool) {
        egui::TopBottomPanel::top("workspace commands")
            .exact_height(36.)
            .frame(
                egui::Frame::new()
                    .fill(theme::paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::symmetric(9, 1)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(25., 25.), Sense::hover());
                    brand::paint(ui.painter(), r, theme::paint(neutral::ACCENT));
                    ui.strong(crate::APP_NAME);
                    ui.separator();
                    ui.menu_button(self.view.label(), |ui| {
                        ui.set_min_width(145.);
                        views::destinations(ui, &mut self.view);
                    });
                    if ui.button("Map + alert").clicked() {
                        self.operator.dismiss();
                        self.view = View::Watch;
                    }
                    if matches!(self.view, View::Map | View::Stations)
                        && panels::side_column_toggle(ui, self.inspector_visible)
                    {
                        self.inspector_visible = !self.inspector_visible;
                    }
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        self.program_tools(ui);
                        let mut text = self.watch_source();
                        if stale || !self.backend.connection.is_current() {
                            text.push_str(" · ");
                            text.push_str(&self.link_summary().0);
                        }
                        ui.label(RichText::new(format!("Experimental · {text}")).size(11.5))
                            .on_hover_text(
                                "Experimental local console. Protective action disabled.",
                            );
                        if let Some(reason) = journal_status(&self.projected) {
                            theme::chip(ui, reason, theme::Tone::Warn);
                        }
                    });
                });
            });
    }
    pub(super) fn show_startup_setup(
        &mut self,
        ctx: &egui::Context,
        now: Instant,
        wall: Option<ProtocolTimestamp>,
    ) {
        if !self.guide.is_open() {
            self.setup.resume_layout();
        }
        if !self.setup.is_open() {
            return;
        }
        let card = (self.view == View::Watch)
            .then_some(self.operator.card_rect)
            .flatten();
        let active_site_alert = self.alert_state(ctx, now, wall).is_active_site_alert();
        if active_site_alert {
            self.operator.monitor_test = false;
        }
        let site = self.watch_publication_time(now, wall);
        let personal = (!self.capture_omits_private_sites()).then(|| {
            personal_watch_review(
                &self.site_ui,
                &self.backend,
                &self.projected,
                WatchTime { now, site },
                wall,
            )
        });
        if let Some(delay) = personal.as_ref().and_then(|review| review.repaint_after) {
            ctx.request_repaint_after(delay);
        }
        let applied = self.setup.show(
            ctx,
            card,
            mode(self.backend.mode),
            self.backend.connection.description(),
            personal.as_ref(),
            (!active_site_alert).then_some(&mut self.operator.monitor_test),
        );
        let layout = match applied {
            Some(Applied::Layout(layout)) => Some(layout),
            Some(Applied::OpenWatch) => {
                ctx.request_repaint();
                if !self
                    .site_ui
                    .remember_configured_watch(&self.projected, &self.backend)
                {
                    return;
                }
                self.setup.open_watch_for_session()
            }
            Some(Applied::Monitoring) => {
                self.guide.open_first_run();
                ctx.request_repaint();
                None
            }
            None => None,
        };
        if let Some(layout) = layout {
            self.view = layout.home;
            self.operator.apply_startup_layout(layout);
            self.inspector_visible = false;
            self.system_visible = false;
            self.shortcuts_visible = false;
            ctx.request_repaint();
        }
    }

    fn watch_publication_time(
        &mut self,
        now: Instant,
        wall: Option<ProtocolTimestamp>,
    ) -> Option<crate::client::SitePublicationTime> {
        let cut = self
            .projected
            .current_site_decision()
            .and_then(|view| match &view.status {
                CurrentSiteDecisionStatus::Active { cut_sha256, .. }
                | CurrentSiteDecisionStatus::EvaluatedBelowThreshold { cut_sha256, .. } => {
                    Some(*cut_sha256)
                }
                _ => None,
            });
        let scope = self
            .backend
            .service_instance_id
            .as_deref()
            .zip(cut)
            .filter(|_| self.backend.connection.is_current());
        self.operator.site_time.preserve(
            scope,
            wall,
            self.backend.site_publication_time_at(now, wall),
        )
    }

    pub(super) fn refresh_watch_field(
        &mut self,
        ctx: &egui::Context,
        now: Instant,
        wall: Option<ProtocolTimestamp>,
    ) {
        let Some(field) = self.selected_field.as_ref() else {
            return;
        };
        if !field.needs_watch_refresh() {
            return;
        }
        let bound = field.has_current_watch_binding(&self.projected);
        let remaining = if bound
            && self.backend.connection.is_current()
            && self.backend.mode == Some(BackendMode::LiveShadow)
            && !self.requests.withholding_region_watch()
            && !self.capture_omits_private_sites()
        {
            let site = self.watch_publication_time(now, wall);
            current_site_summary(
                &self.backend,
                &self.projected,
                self.watch_target(),
                WatchTime { now, site },
            )
            .and_then(|summary| summary.repaint_after)
        } else {
            None
        };
        if let Some(delay) = remaining {
            ctx.request_repaint_after(delay);
        } else if let Some(field) = self.selected_field.as_mut() {
            field.withhold_watch();
            self.field_pinned = None;
        }
    }

    fn alert_state(
        &mut self,
        ctx: &egui::Context,
        now: Instant,
        wall: Option<ProtocolTimestamp>,
    ) -> Summary {
        let startup = self.setup.feed_startup();
        let verifying_recording = self.requests.withholding_region_watch();
        if self.backend.mode != Some(BackendMode::LiveShadow)
            && (startup.is_preparing()
                || (self.backend.connection.is_current() && !verifying_recording))
            && let Some((title, reason)) = startup.status()
        {
            return Summary::inactive(title, reason);
        }
        if verifying_recording {
            return Summary::unavailable(if self.requests.region_open_taking_longer() {
                "Still verifying the recording"
            } else {
                "Checking the local replay session"
            });
        }
        let shareable = self.capture_omits_private_sites();
        let site = self.watch_publication_time(now, wall);
        let summary = summary(
            &self.backend,
            &self.projected,
            &self.presentations,
            self.watch_target(),
            shareable,
            self.requests
                .session_failure()
                .or(self.requests.opening_session().then_some("Opening replay"))
                .or(journal_status(&self.projected))
                .or(self.operator.withdrawal.as_deref()),
            WatchTime { now, site },
        );
        if let Some(delay) = summary.repaint_after {
            ctx.request_repaint_after(delay);
        }
        summary
    }
    pub(super) fn update_alert_sound(&mut self, ctx: &egui::Context, now: Instant) {
        let decision = if self.sound.cue == crate::alert_sound::Cue::Off {
            None
        } else {
            self.live_sound_decision(ctx, now, crate::client::now_timestamp().ok())
        };
        self.sound.observe(decision, ctx);
    }

    fn live_sound_decision(
        &mut self,
        ctx: &egui::Context,
        now: Instant,
        wall: Option<ProtocolTimestamp>,
    ) -> Option<(eew_core::LifecycleDecisionId, Instant)> {
        if self.backend.mode != Some(BackendMode::LiveShadow) {
            return None;
        }
        let alert = self.alert_state(ctx, now, wall);
        if !alert.is_active_site_alert() {
            return None;
        }
        let CurrentSiteDecisionStatus::Active { record, .. } =
            &self.projected.current_site_decision()?.status
        else {
            return None;
        };
        Some((
            record.identity.decision_id,
            now.checked_add(alert.repaint_after?)?,
        ))
    }

    fn watch_source(&self) -> String {
        if !self.backend.connection.is_current() {
            return if self
                .setup
                .feed_startup()
                .awaiting_live_snapshot(self.backend.mode)
            {
                "Local map".to_owned()
            } else {
                "Service offline".to_owned()
            };
        }
        self.regions.current_label(&self.backend).map_or_else(
            || mode(self.backend.mode).to_owned(),
            |region| format!("Offline replay · {region}"),
        )
    }

    /// A restored location may drive Watch only when the admitted policy binds
    /// the same durable site. A differing remembered policy must be reviewed.
    fn watch_target(&self) -> Option<&OpaqueId> {
        if let Some(selected) = self.site_ui.watch_site_id(&self.projected, &self.backend) {
            return Some(selected);
        }
        let target = self
            .site_ui
            .configured_watch_site(&self.projected, &self.backend)
            .ok()?;
        let shown = self.my_location()?;
        (shown.persistence == SitePersistencePolicy::LocalFile
            && self.site_ui.watch_preference_error().is_none()
            && shown.site_id == target.site_id)
            .then_some(&target.site_id)
    }

    /// The saved location the Watch card follows, if any.
    /// Falls back to the most recently updated active saved site, because a
    /// presentation selection does not survive a restart but the saved
    /// location does.
    fn my_location(&self) -> Option<&MonitoredSite> {
        if let Some(site) = self
            .site_ui
            .watch_site_id(&self.projected, &self.backend)
            .and_then(|id| self.projected.site(id))
        {
            return Some(&site.payload);
        }
        self.projected
            .sites()
            .iter()
            .map(|site| &site.payload)
            .filter(|site| site.active && site.persistence == SitePersistencePolicy::LocalFile)
            .max_by_key(|site| site.updated_utc.unix_nanos())
    }

    /// One armed map click becomes the location candidate. Its declared
    /// uncertainty follows the current map scale.
    fn pick_location_at(&mut self, at: Point) {
        let Some(projection) =
            crate::scene::map_projection(&self.projected, self.map_camera.as_ref())
        else {
            return;
        };
        let (latitude, longitude) = projection.unproject(at);
        let (east_latitude, east_longitude) = projection.unproject(Point {
            x: at.x + 1.0,
            y: at.y,
        });
        let metres_per_point =
            great_circle_metres(latitude, longitude, east_latitude, east_longitude);
        self.location
            .accept_map_pick(latitude, longitude, metres_per_point);
    }

    /// Card tiers for the saved location: an active decision adds the
    /// conditional action note; any current site-arrival reference adds the
    /// strong-shaking range on its own clock. Nothing is invented when a
    /// product is absent.
    fn card_facts(
        &self,
        alert: &Summary,
        wall: Option<ProtocolTimestamp>,
    ) -> crate::alert_card::Facts {
        use crate::alert_card::{Facts, MODEL_SPREAD, OFFICIAL_FIRST, timing_from_reference};
        let mut facts = Facts::default();
        if !alert.show_site_evidence {
            return facts;
        }
        let Some(site) = self.my_location() else {
            return facts;
        };
        if alert.level.is_some() {
            if let Some(CurrentSiteDecisionStatus::Active { record, .. }) = self
                .projected
                .current_site_decision()
                .map(|decision| &decision.status)
            {
                facts.revision = Some(record.identity.revision);
            }
            facts.action = true;
            facts.shaking = Some(
                "Shaking measured near your location passed the experimental threshold".to_owned(),
            );
            facts.shaking_short = Some("Measured near you".to_owned());
        }
        let replay = self
            .backend
            .clock
            .and_then(|clock| clock.replay_position_ns);
        let reference = self
            .projected
            .site_arrivals_for(&site.site_id, site.revision, &self.backend)
            .into_iter()
            .flat_map(|product| {
                product.payload.sources.iter().filter_map(move |source| {
                    Some((&product.payload.clock, source.values.as_ref()?))
                })
            })
            .find_map(|(clock, values)| {
                let live = matches!(
                    clock,
                    eew_products::site_arrival::SiteReferenceClock::Live { .. }
                );
                let now = match wall {
                    Some(wall) => wall.unix_nanos(),
                    None if live => return None,
                    None => 0,
                };
                timing_from_reference(clock, values, now, replay)
                    .map(|(timing, basis)| (timing, basis, values.slant_distance_km))
            });
        if let Some((timing, basis, distance_km)) = reference {
            facts.timing = Some(timing);
            facts.timing_basis = Some(format!("{MODEL_SPREAD} · {basis}"));
            facts.source = Some(format!(
                "About {distance_km:.0} km from the estimated source · preliminary"
            ));
        }
        facts.footer = Some(OFFICIAL_FIRST.to_owned());
        facts
    }

    /// Read the same selected site, lease and station receipts as the Watch map.
    fn setup_inputs(
        &mut self,
        ctx: &egui::Context,
        now: Instant,
        wall: Option<ProtocolTimestamp>,
    ) -> crate::setup_guide::Inputs {
        let connected = self.backend.connection.is_current();
        let live = connected && self.backend.mode == Some(BackendMode::LiveShadow);
        let feed_activity = if live {
            feed_activity(&self.backend, &self.projected, now)
        } else {
            FeedActivity::default()
        };
        if let Some(delay) = feed_activity.refresh_after() {
            ctx.request_repaint_after(delay);
        }
        let private = !self.capture_omits_private_sites();
        let alert = self.alert_state(ctx, now, wall);
        let region = self.regions.chosen_region(&self.backend);
        let location = private.then(|| self.my_location()).flatten().map(|site| {
            let inside = self.regions.current_extent(&self.backend).map(|bounds| {
                eew_core::station_coverage::extent_contains(
                    bounds,
                    site.longitude_degrees,
                    site.latitude_degrees,
                )
            });
            (site.label.clone(), inside)
        });
        crate::setup_guide::Inputs {
            connected,
            mode: self.backend.mode,
            region: self
                .regions
                .coverage_label()
                .map(str::to_owned)
                .or_else(|| region.map(|(label, _)| label.to_owned())),
            location,
            coverage_summary: self.regions.coverage_summary(),
            alert_readiness: alert.readiness,
            alert_detail: alert.detail,
            feed_activity,
            on_top: false,
            cue: self.sound.cue,
            sound_problem: self.sound.problem(),
            feed: self
                .regions
                .coverage_feed()
                .unwrap_or_else(|| self.regions.chosen_id(&self.backend))
                .and_then(crate::feeds::for_region),
            live_wanted: false,
            feed_startup: self.setup.feed_startup(),
            ntp_status: self
                .projected
                .regional_station_monitor()
                .and_then(crate::station_monitor::ntp_clock_summary),
            demo_available: connected
                && self.regions.replay_matches_choice(&self.backend)
                && self.backend.position_s().is_some()
                && crate::published_replay_duration(&self.backend, self.projected.session())
                    .is_some(),
        }
    }

    /// The guided setup panel; it steps aside while a chooser or sheet is open.
    pub(super) fn show_setup_guide(&mut self, ctx: &egui::Context) {
        use crate::setup_guide::Action;
        let hidden = self.regions.is_open() || self.location.is_open() || self.setup.is_open();
        // A demo restart plays once the backend has completed it.
        if let Some(id) = self.demo_restart.clone() {
            match demo_restart_next(self.backend.delivery(&id)) {
                Some(true) => {
                    self.demo_restart = None;
                    self.client
                        .request_from(&self.backend, crate::client::Request::Play);
                }
                Some(false) => ctx.request_repaint(),
                None => self.demo_restart = None,
            }
        }
        // The panel sits below an alert band drawn in this pass, never over it.
        let top = ctx
            .data(|data| data.get_temp::<(u64, f32)>(egui::Id::new(BAND_BOTTOM)))
            .filter(|(pass, _)| *pass == ctx.cumulative_pass_nr())
            .map_or(ctx.content_rect().top(), |(_, bottom)| bottom);
        if hidden || !self.guide.is_open() {
            return;
        }
        let inputs = self.setup_inputs(ctx, Instant::now(), crate::client::now_timestamp().ok());
        let card = (self.view == View::Watch)
            .then_some(self.operator.card_rect)
            .flatten();
        let Some(action) = self.guide.show(
            ctx,
            &inputs,
            crate::setup::sheet_bounds(ctx.content_rect(), card),
            top,
        ) else {
            return;
        };
        match action {
            Action::ChangeRegion => {
                self.regions.open(&self.backend, None);
            }
            Action::SetLocation => self.location.open(),
            Action::PreviewAlert => {
                self.view = View::Watch;
                self.operator.monitor_test = true;
            }
            Action::SetSound(cue) => self.sound.select(cue),
            Action::TestSound => self.sound.preview(ctx),
            Action::KeepOnTop(on) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(if on {
                    egui::WindowLevel::AlwaysOnTop
                } else {
                    egui::WindowLevel::Normal
                }))
            }
            Action::Finish => {
                if let Some(layout) = self.setup.finish_guided() {
                    self.view = layout.home;
                    self.operator.apply_startup_layout(layout);
                }
            }
            Action::DefaultView => self.setup.open(),
            Action::DeveloperReview => self.setup.open_personal_review(),
            Action::LiveData(connect) => {
                let saved = self.setup.live_data_path().is_some_and(|path| {
                    crate::setup::save_preference(&path, &crate::feeds::Choice::new(connect))
                        .is_ok()
                });
                self.guide.set_preference_saved(saved);
            }
            // The guide opens its own Live data step.
            Action::OpenLive => {}
            Action::PlayDemo => {
                if let Some(layout) = self.setup.finish_guided() {
                    self.operator.apply_startup_layout(layout);
                }
                self.view = View::Watch;
                self.operator.monitor_test = false;
                self.demo_restart = self
                    .client
                    .request_from(&self.backend, crate::client::Request::Reset);
            }
        }
        ctx.request_repaint();
    }

    /// "Your location" beside the map. Not modal, so "Choose on map" works.
    pub(super) fn show_location_sheet(&mut self, ctx: &egui::Context) {
        if !self.location.is_open() {
            return;
        }
        // A local-file save refused for want of a registry falls back once to
        // this session, and says so.
        if let Some(candidate) = self.location_retry.take() {
            match self.site_ui.latest_notice() {
                Some((text, true)) if text.contains("no registry path is configured") => {
                    if let Ok(at) = crate::client::now_timestamp() {
                        let draft = candidate.draft(at, SitePersistencePolicy::SessionOnly);
                        self.site_ui.create_site(draft, &self.client);
                        self.location_session_only = true;
                    }
                }
                _ if self.site_ui.command_pending() => self.location_retry = Some(candidate),
                _ => {}
            }
        }
        if self.gazetteer.is_none() {
            self.gazetteer = Some(crate::location::Gazetteer::bundled());
        }
        let extent = self.regions.current_extent(&self.backend);
        let current = self.my_location().cloned();
        let busy = self.site_ui.command_pending() || !self.backend.connection.is_current();
        let session_note = self
            .location_session_only
            .then_some("Saved for this session only: the local service keeps no site file.");
        // Plain outcomes for this sheet; errors keep the service's wording.
        let status = session_note.map(|text| (text, false)).or_else(|| {
            self.site_ui.latest_notice().map(|(text, error)| {
                if error {
                    (text, true)
                } else if text.starts_with("Site deleted") {
                    ("Removed from this computer.", false)
                } else {
                    ("Saved on this computer.", false)
                }
            })
        });
        let gazetteer = self.gazetteer.as_ref().map_or(Err("not loaded"), |result| {
            result.as_ref().map_err(String::as_str)
        });
        let card = (self.view == View::Watch)
            .then_some(self.operator.card_rect)
            .flatten();
        let bounds = crate::setup::sheet_bounds(ctx.content_rect(), card);
        let mut action = None;
        egui::Area::new("your location sheet".into())
            .order(egui::Order::Foreground)
            .movable(false)
            .fixed_pos(bounds.min)
            .show(ctx, |ui| {
                egui::Frame::window(ui.style())
                    .fill(theme::paint(neutral::CANVAS))
                    .inner_margin(12)
                    .show(ui, |ui| {
                        ui.set_width((bounds.width() - 26.).max(130.));
                        ui.set_max_height((bounds.height() - 26.).max(50.));
                        action = self.location.show(
                            ui,
                            gazetteer,
                            extent,
                            current.as_ref(),
                            status,
                            busy,
                        );
                    });
            });
        let Some(action) = action else {
            return;
        };
        match action {
            crate::location::Action::Save(candidate) => {
                let Ok(at) = crate::client::now_timestamp() else {
                    return;
                };
                self.location_session_only = false;
                let draft = candidate.draft(at, SitePersistencePolicy::LocalFile);
                // The protocol refuses an inadmissible draft before sending;
                // say why here rather than leave a command that never answers.
                if let Err(error) = draft.validate_current_command() {
                    self.location
                        .refuse(format!("This location cannot be saved: {error}"));
                    return;
                }
                match &current {
                    Some(site) => self.site_ui.replace_site(site, draft, &self.client),
                    None => {
                        self.site_ui.create_site(draft, &self.client);
                        self.location_retry = Some(candidate);
                    }
                }
            }
            crate::location::Action::Remove => {
                if let Some(site) = &current {
                    self.site_ui.delete_site(site, &self.client);
                }
            }
            crate::location::Action::Close => {}
        }
    }

    pub(super) fn watch_card(&mut self, ctx: &egui::Context, now: Instant) {
        self.watch_card_at(ctx, now, crate::client::now_timestamp().ok());
    }

    fn watch_card_at(
        &mut self,
        ctx: &egui::Context,
        now: Instant,
        wall: Option<ProtocolTimestamp>,
    ) {
        let alert = self.alert_state(ctx, now, wall);
        if alert.level.is_some() {
            self.setup.defer_for_active_alert();
        }
        if alert.is_active_site_alert() {
            self.operator.monitor_test = false;
        }
        let shareable = self
            .screenshot
            .as_ref()
            .is_some_and(crate::screenshot::Capture::omits_private_sites);
        let facts = if shareable {
            crate::alert_card::Facts::default()
        } else {
            self.card_facts(&alert, wall)
        };
        let viewport = ctx.content_rect();
        let maxw = (viewport.width() - 28.).clamp(190., 330.);
        // An active alert, or the sample, takes the full-width band at the top.
        let sample = self.operator.monitor_test && !alert.is_active_site_alert();
        let band = if sample {
            crate::alert_band::band(&crate::alert_card::Facts::sample(), true)
        } else if shareable {
            None
        } else {
            crate::alert_band::band(&facts, false)
        };
        let mut band_rect = None;
        if let Some(band) = &band {
            let label = if sample {
                "End test"
            } else if self.operator.details {
                "Close"
            } else {
                "Details"
            };
            let shown = egui::Area::new("watch alert band".into())
                .order(egui::Order::Foreground)
                .movable(false)
                .fixed_pos(viewport.left_top())
                .show(ctx, |ui| {
                    crate::alert_band::paint(ui, band, viewport.width(), Some(label))
                });
            if shown.inner {
                if sample {
                    self.operator.monitor_test = false;
                } else {
                    self.setup.close();
                    self.operator.details = !self.operator.details;
                }
            }
            // Read the pass number first: the context is locked inside data_mut.
            let pass = ctx.cumulative_pass_nr();
            let bottom = shown.response.rect.bottom();
            ctx.data_mut(|data| data.insert_temp(egui::Id::new(BAND_BOTTOM), (pass, bottom)));
            band_rect = Some(shown.response.rect);
        }
        let card = band_rect.is_none().then(|| {
            egui::Area::new("watch status card".into())
                .order(egui::Order::Foreground)
                .movable(false)
                .anchor(Align2::LEFT_BOTTOM, vec2(14., -14.))
                .show(ctx, |ui| {
                    let action = if self.operator.details {
                        "Close"
                    } else {
                        "Details"
                    };
                    if alert_card(
                        ui,
                        maxw,
                        &format!("Experimental · {}", self.watch_source()),
                        &alert.title,
                        &alert.detail,
                        &facts,
                        alert.level,
                        (!shareable).then_some(action),
                    ) {
                        self.setup.close();
                        self.operator.details = !self.operator.details;
                        self.operator.monitor_test = false;
                    }
                })
                .response
                .rect
        });
        let anchor = band_rect.or(card).unwrap_or(viewport);
        self.operator.card_rect = Some(anchor);
        if self.operator.watch_science
            && !self.operator.details
            && self.has_scalar_data()
            && (self.operator.intensity || self.projected.map_field_info(self.measure).is_some())
            && (!self.projected.map_prefers_direct()
                || self.projected.direct_field_perceptible(self.measure))
        {
            let (corner, offset) = if viewport.width() > 850. {
                (Align2::RIGHT_BOTTOM, vec2(-12., -12.))
            } else {
                (
                    Align2::RIGHT_TOP,
                    vec2(
                        -8.,
                        band_rect.map_or(8., |r| r.bottom() - viewport.top() + 8.),
                    ),
                )
            };
            egui::Area::new("watch field scale".into())
                .movable(false)
                .anchor(corner, offset)
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_max_width(365.);
                        self.field_key(ui);
                    });
                });
        }
        if self.operator.details && !shareable && !sample {
            // Under the band during an alert, otherwise above the card.
            let (pos, pivot, room) = if band_rect.is_some() {
                let pos = anchor.left_bottom() + vec2(14., 8.);
                (pos, Align2::LEFT_TOP, viewport.bottom() - pos.y - 14.)
            } else {
                let pos = anchor.left_top() - vec2(0., 6.);
                (pos, Align2::LEFT_BOTTOM, pos.y - viewport.top() - 14.)
            };
            let chooser = egui::Area::new("watch details".into())
                .order(egui::Order::Foreground)
                .movable(false)
                .pivot(pivot)
                .fixed_pos(pos)
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_width((viewport.width() - 55.).clamp(225., 610.));
                        ui.set_max_height(room.max(60.));
                        let has_evidence = alert.show_site_evidence;
                        let tabs = if has_evidence {
                            ["Evidence", "Monitor", "Map", "Workspaces"]
                        } else {
                            ["Monitor", "Evidence", "Map", "Workspaces"]
                        };
                        let selected = theme::tabs(
                            ui,
                            if has_evidence {
                                "watch evidence tabs"
                            } else {
                                "watch monitor tabs"
                            },
                            &tabs,
                        );
                        match tabs[selected] {
                            "Monitor" => {
                                self.personal_monitor_details(ui, &alert);
                                if let Some(message) = self.setup.notice() {
                                    ui.small(message);
                                }
                                ui.horizontal_wrapped(|ui| {
                                    if ui.button("Setup and status…").clicked() {
                                        self.operator.details = false;
                                        self.guide.open_status();
                                    }
                                    if ui.button("Startup layout…").clicked() {
                                        self.operator.dismiss();
                                        self.setup.open();
                                    }
                                });
                            }
                            "Evidence" => {
                                if alert.show_site_evidence {
                                    self.site_decision_details(ui);
                                } else {
                                    ui.label(alert.detail.as_ref());
                                }
                                if ui.button("Alerts workspace").clicked() {
                                    self.view = View::Alerts;
                                    self.operator.dismiss();
                                }
                            }
                            "Map" => {
                                self.watch_layers(ui);
                                ui.checkbox(&mut self.operator.dark, "Night palette");
                                let button = ui.button("Station coverage…");
                                if button.clicked() {
                                    self.operator.details = false;
                                    self.regions.open(&self.backend, Some(&button));
                                }
                                ui.menu_button("Map sources", crate::atlas::credits);
                            }
                            _ => {
                                let before = self.view;
                                views::destinations(ui, &mut self.view);
                                if self.view != before {
                                    self.operator.dismiss();
                                }
                            }
                        }
                    });
                });
            if !self.regions.is_open()
                && ctx.input(|i| {
                    i.pointer.primary_clicked()
                        && i.pointer.interact_pos().is_some_and(|p| {
                            !anchor.contains(p) && !chooser.response.rect.contains(p)
                        })
                })
            {
                self.operator.details = false;
            }
        }
    }

    fn personal_monitor_details(&mut self, ui: &mut Ui, alert: &Summary) {
        let saved = self.my_location().map(|site| {
            format!(
                "{} · {}",
                site.label,
                crate::location::format_position(site.latitude_degrees, site.longitude_degrees)
            )
        });
        ui.strong("Your location");
        ui.horizontal_wrapped(|ui| {
            ui.label(saved.as_deref().unwrap_or("Not set"));
            let caption = if saved.is_some() {
                "Change…"
            } else {
                "Set your location…"
            };
            if ui.button(caption).clicked() {
                self.operator.details = false;
                self.setup.close();
                self.location.open();
            }
        });
        ui.separator();
        ui.strong("Monitoring details");
        crate::setup::service_facts(
            ui,
            mode(self.backend.mode),
            self.backend.connection.description(),
        );
        if ui.button("Review alert setup…").clicked() {
            self.operator.dismiss();
            self.setup.open_personal_review();
        }
        if !alert.is_active_site_alert() {
            crate::setup::display_test(ui, &mut self.operator.monitor_test);
        }
    }

    fn site_decision_details(&mut self, ui: &mut Ui) {
        let Some(view) = self.projected.current_site_decision() else {
            return;
        };
        let Some(site) = self.projected.site(&view.site_id) else {
            return;
        };
        let (cut, record, motion) = match &view.status {
            CurrentSiteDecisionStatus::Active {
                record,
                parent,
                cut_sha256,
                valid_until_utc_nanos,
                ..
            } => (
                cut_sha256,
                Some(record),
                Some((parent, valid_until_utc_nanos)),
            ),
            CurrentSiteDecisionStatus::EvaluatedBelowThreshold {
                parent,
                cut_sha256,
                valid_until_utc_nanos,
                ..
            } => (cut_sha256, None, Some((parent, valid_until_utc_nanos))),
            CurrentSiteDecisionStatus::Terminal { record, cut_sha256 } => {
                (cut_sha256, Some(record), None)
            }
            CurrentSiteDecisionStatus::Unavailable { .. } => return,
        };
        ui.separator();
        ui.strong("Selected site evidence");
        detail_field(
            ui,
            "Monitored site",
            &format!("{} · revision {}", site.payload.label, view.site_revision),
        );
        detail_field(ui, "Observed-motion policy", &view.profile_id);
        if let Some(record) = record {
            detail_field(
                ui,
                "Decision sequence and revision",
                &format!(
                    "{} · revision {}",
                    record.identity.decision_id.sequence, record.identity.revision
                ),
            );
        }
        detail_field(ui, "Committed cut SHA-256", &cut.to_hex());
        if let Some((parent, expiry)) = motion {
            detail_field(
                ui,
                "Original motion field",
                &format!("{} · revision {}", parent.product_id, parent.revision),
            );
            detail_field(ui, "Recorded validity limit UTC (ns)", &expiry.to_string());
            if let Some((field, measure)) = field_ui::Selection::from_watch(&self.projected, parent)
            {
                if let CurrentSiteDecisionStatus::EvaluatedBelowThreshold {
                    score,
                    issue_score,
                    ..
                } = &view.status
                {
                    detail_field(
                        ui,
                        &format!("Evaluated site {}", measure.label()),
                        &format!("{score:.6e} {}", measure.units()),
                    );
                    detail_field(
                        ui,
                        &format!("{} issue threshold", measure.label()),
                        &format!("{issue_score:.6e} {}", measure.units()),
                    );
                }
                if ui.button("Inspect original motion field").clicked() {
                    self.open_field_inspector(field);
                    self.operator.details = false;
                }
            }
        }
    }

    fn watch_layers(&mut self, ui: &mut Ui) {
        ui.checkbox(&mut self.operator.watch_stations, "Stations and traces");
        ui.add_enabled(
            self.operator.watch_stations,
            egui::Checkbox::new(&mut self.operator.detector_ratio, "Peak STA/LTA on labels"),
        );
        ui.checkbox(
            &mut self.operator.watch_science,
            "Published event and shaking layers",
        );
        if self.operator.watch_science && self.has_scalar_data() {
            self.choose_measure(ui);
            self.field_key(ui);
        }
    }

    pub(super) fn has_scalar_data(&self) -> bool {
        self.projected
            .map_field_info(eew_viz::ramp::Measure::Pga)
            .is_some()
            || self
                .projected
                .map_field_info(eew_viz::ramp::Measure::Pgv)
                .is_some()
            || !self.projected.source_intensities().is_empty()
    }
    pub(super) fn choose_measure(&mut self, ui: &mut Ui) {
        use eew_viz::ramp::Measure::{Pga, Pgv};
        let label = match (self.operator.intensity, self.measure) {
            (false, Pga) => "PGA",
            (false, Pgv) => "PGV",
            (true, Pga) => "MMI · PGA",
            (true, Pgv) => "MMI · PGV",
        };
        let selector = egui::ComboBox::from_id_salt("map display measure")
            .selected_text(label)
            .width(96.)
            .show_ui(ui, |ui| {
                for (q, i, text) in [
                    (Pga, false, "PGA"),
                    (Pgv, false, "PGV"),
                    (Pga, true, "MMI from PGA"),
                    (Pgv, true, "MMI from PGV"),
                ] {
                    if ui
                        .selectable_label(self.measure == q && self.operator.intensity == i, text)
                        .clicked()
                        && (self.measure, self.operator.intensity) != (q, i)
                    {
                        self.measure = q;
                        self.operator.intensity = i;
                        self.pinned = None;
                    }
                }
            });
        ui.ctx()
            .accesskit_node_builder(selector.response.id, |node| {
                node.set_label("Displayed shaking measure")
            });
    }
    pub(super) fn field_key(&self, ui: &mut Ui) {
        if self.operator.intensity {
            if self.map_intensity().is_some() {
                let basis = match self.measure {
                    eew_viz::ramp::Measure::Pga => "Source MMI from PGA at cell centres",
                    eew_viz::ramp::Measure::Pgv => "Source MMI from PGV at cell centres",
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(basis).size(11.5).strong());
                    let (blend, alpha) = self.map_blend();
                    for (label, colour) in eew_viz::ramp::mmi_legend() {
                        let (r, resp) = ui.allocate_exact_size(vec2(23., 19.), Sense::hover());
                        let p = ui.painter_at(r);
                        p.rect_filled(r, 0., blend);
                        p.rect_filled(r, 0., theme::translucent(colour, alpha));
                        p.text(
                            r.center(),
                            Align2::CENTER_CENTER,
                            label,
                            FontId::monospace(9.5),
                            theme::composited_ink(blend, colour, alpha),
                        );
                        resp.on_hover_text(format!("Modified Mercalli class {label}"));
                    }
                });
            } else {
                ui.label("No current source MMI field for this basis.");
            }
        } else if let Some((kind, _, _, qualification)) =
            self.projected.map_field_info(self.measure)
        {
            let key = eew_viz::legend::legend(self.surface(), kind, &self.layers);
            let label = if kind == eew_products::ground_motion::ProductKind::SourcePrediction {
                "Source prediction at native cell centres"
            } else {
                kind.label()
            };
            panels::map_field_key(ui, label, qualification, &key, self.map_blend());
        }
    }
    pub(super) fn open_recording_window(&mut self, ctx: &egui::Context) {
        if self.backend.can_open_replay()
            && let Some(path) =
                ctx.input(|i| i.raw.dropped_files.first().and_then(|f| f.path.clone()))
        {
            self.operator.recording_path = path.display().to_string();
            self.operator.open_recording = true;
        }
        if !self.operator.open_recording {
            return;
        }
        let mut open = true;
        let mut submitted = false;
        egui::Window::new("Open historical recording")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(395.)
            .show(ctx, |ui| {
                let path_label = ui.label("Session descriptor");
                let input = ui
                    .add(
                        egui::TextEdit::singleline(&mut self.operator.recording_path)
                            .id_salt("recording descriptor")
                            .hint_text("Paste or drop a session JSON file")
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(path_label.id);
                let supported = self.backend.can_open_replay();
                if !supported {
                    ui.label("Archive opening is unavailable for this connection.");
                }
                if !self.backend.connection.is_current() {
                    ui.weak("Connect to the service to open a recording.");
                }
                let valid = supported
                    && self.backend.connection.is_current()
                    && !self.operator.recording_path.trim().is_empty()
                    && self.operator.recording_path.len() <= ARCHIVE_PATH_BYTE_LIMIT
                    && !self.requests.opening_session();
                submitted = ui
                    .add_enabled(valid, egui::Button::new("Open recording"))
                    .clicked()
                    || (valid
                        && input.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            });
        if submitted
            && self
                .requests
                .begin_archive_open(&self.backend, self.operator.recording_path.clone())
        {
            self.operator.details = false;
            self.view = View::Map;
            ctx.request_repaint();
            open = false;
        }
        self.operator.open_recording = open;
    }

    pub(super) fn map(&mut self, ui: &mut Ui) {
        let frame = ui.available_rect_before_wrap();
        if frame.width() < 2. || frame.height() < 2. {
            return;
        }
        let watch = self.view == View::Watch;
        let dark = self.operator.dark;
        self.map_viewport = VizRect::new(frame.left(), frame.top(), frame.width(), frame.height());
        self.ensure_map_camera(self.map_viewport, ui.ctx().pixels_per_point());
        let response = ui
            .allocate_rect(frame, Sense::click_and_drag())
            .on_hover_cursor(
                if self.site_ui.map_pick_armed() || self.location.map_armed() {
                    egui::CursorIcon::Crosshair
                } else {
                    egui::CursorIcon::Grab
                },
            );
        self.map_keyboard_focus = Some(response.id);
        let p = ui.painter_at(frame);
        let Some(tx) = scene::geographic_projection(&self.projected, self.map_camera.as_ref())
        else {
            p.text(
                frame.center(),
                Align2::CENTER_CENTER,
                self.map_camera_error
                    .map_or_else(|| "Geography unavailable".into(), |e| e.to_string()),
                FontId::proportional(14.),
                theme::paint(neutral::TEXT_PRIMARY),
            );
            return;
        };
        let show_context = watch || self.layers.is_on(Layer::Context);
        let mut reserved = Vec::new();
        if watch && let Some(r) = self.operator.card_rect {
            reserved.push(r);
        }
        if show_context {
            if self.atlas.ready() {
                self.atlas.base(&p, tx, dark);
            } else if let Some(context) = self.rendered_context(
                scene::pixels(frame.right().ceil()),
                scene::pixels(frame.bottom().ceil()),
            ) {
                paint::paint_context_base(&p, context.scene());
                paint::paint_context_detail(&p, context.scene());
                paint::paint_context_labels(&p, context.labels());
            }
        }
        // The launcher keeps the offline service alive during preparation. Its
        // authored stations and fields do not belong on a map labelled Local map.
        let source_visible = !self
            .setup
            .feed_startup()
            .awaiting_live_snapshot(self.backend.mode);
        let show_science = source_visible && (!watch || self.operator.watch_science);
        let show_stations = source_visible
            && if watch {
                self.operator.watch_stations
            } else {
                self.layers.is_on(Layer::Stations)
            };
        let mut layers = self.layers;
        layers.set(Layer::Stations, false);
        layers.set(Layer::Source, false);
        // Map + alert shows a direct-motion field only once it reaches
        // shaking a person could feel; quiet-time station noise stays off it.
        if self.operator.intensity
            || (watch
                && self.projected.map_prefers_direct()
                && !self.projected.direct_field_perceptible(self.measure))
        {
            layers.set(Layer::Field, false);
        }
        // Map + alert always marks a saved location, even with the optional
        // science layers off; then nothing else is drawn from the scene.
        let marks_location =
            watch && !self.capture_omits_private_sites() && self.my_location().is_some();
        if !show_science {
            layers = eew_viz::layers::LayerSet::none();
        }
        let scientific = (show_science || marks_location).then(|| {
            scene::build_layers(
                &self.projected,
                self.map_camera.as_ref(),
                self.map_viewport,
                self.backend.position_s(),
                scene::SceneOptions {
                    cell_edges: self.cell_edges,
                    measure: self.measure,
                    layers: &layers,
                    pinned: self.pinned.as_ref().map(|c| (&c.grid, c.row, c.column)),
                    show_sites: self.map_shows_private_sites() || marks_location,
                    selected_site_id: self
                        .site_ui
                        .selected_site_id()
                        .or_else(|| {
                            (self.view == View::Watch)
                                .then(|| self.my_location().map(|site| &site.site_id))
                                .flatten()
                        })
                        .map(eew_protocol::OpaqueId::as_str),
                    selected_motion_id: self
                        .selected_motion
                        .as_ref()
                        .map(eew_protocol::OpaqueId::as_str),
                },
            )
        });
        if let Some(sc) = &scientific {
            paint::paint_surface_map(&p, sc.surface(), self.operator.opacity.unwrap_or(0.48));
        }
        if show_science
            && self.operator.intensity
            && let Some(f) = self.map_intensity()
        {
            paint::intensity(&p, tx, f, self.map_blend().1, self.cell_edges);
        }
        if show_context {
            self.atlas.roads(&p, tx, dark);
        }
        if let Some(sc) = &scientific {
            paint::paint_scene(&p, sc.marks());
            if show_science && self.layers.is_on(Layer::Source) {
                let sources = self
                    .projected
                    .source_revisions()
                    .iter()
                    .map(|s| &s.geometry)
                    .chain(
                        self.projected
                            .source_estimates()
                            .iter()
                            .map(|s| &s.geometry),
                    );
                for geometry in sources {
                    match geometry {
                        eew_products::source::SourceGeometry::ExternalReviewedSource {
                            hypocenter,
                            provider,
                        } => {
                            let duplicate = self.projected.catalogue_map_origin().is_some_and(
                                |(authority, point)| authority == provider && point == hypocenter,
                            );
                            if !duplicate {
                                reserved.extend(paint::catalogue_origin(
                                    &p,
                                    tx.project_point(hypocenter),
                                    provider,
                                ));
                            }
                        }
                        other => {
                            if let Some(loc) = other.hypocenter() {
                                paint::source_target(&p, screen(tx, loc));
                            }
                        }
                    }
                }
            }
            if show_stations {
                let observed = self.projected.stations().iter().map(|s| {
                    (
                        s.location,
                        true,
                        s.clipped,
                        self.selected_station_observation.as_deref()
                            == Some(s.observation_id.as_str()),
                    )
                });
                let measured = self.projected.station_motion().iter().filter_map(|s| {
                    let reading = match self.measure {
                        eew_viz::ramp::Measure::Pga => &s.payload.pga,
                        eew_viz::ramp::Measure::Pgv => &s.payload.pgv,
                    };
                    Some((
                        s.payload.location?,
                        reading.peaks.is_some(),
                        s.payload.clipped == Some(true),
                        self.selected_motion.as_ref() == Some(&s.product_id),
                    ))
                });
                for (loc, available, clipped, selected) in observed.chain(measured) {
                    let at = screen(tx, &loc) + vec2(-9., 6.);
                    if frame.contains(at) {
                        paint::station_motion_mark(&p, at, available, clipped, selected);
                    }
                }
            }
            if show_science
                && self.layers.is_on(Layer::Source)
                && let Some((authority, point)) = self.projected.catalogue_map_origin()
            {
                reserved.extend(paint::catalogue_origin(
                    &p,
                    tx.project_point(point),
                    authority,
                ));
            }
            if show_stations && let Some(review) = self.projected.jma_bulletin() {
                review.paint(&p, tx, Some(&self.selected_jma_station));
            }
            if show_science
                && let (Some(id), Some(point)) = (&self.selected_field, &self.field_pinned)
            {
                let mut held = eew_viz::raster::Scene::new(
                    sc.marks().width(),
                    sc.marks().height(),
                    neutral::CANVAS,
                );
                field_ui::push_held_cell(
                    &mut held,
                    &self.projected,
                    id,
                    point,
                    self.map_camera.as_ref(),
                );
                paint::paint_scene(&p, &held);
            }
        }
        let now = Instant::now();
        let cursor =
            waveform_view::replay_cursor(&self.backend, self.backend.replay_clock_stale_at(now));
        let stations = if show_stations {
            station_array::stations(&self.projected, cursor)
        } else {
            Vec::new()
        };
        let points: Vec<_> = stations
            .iter()
            .filter_map(|s| Some((s, screen(tx, &s.location?))))
            .filter(|(_, pt)| frame.contains(*pt))
            .collect();
        let hit = response.hover_pos().and_then(|at| {
            points
                .iter()
                .map(|(s, pt)| (*s, pt.distance(at)))
                .filter(|(_, d)| {
                    *d <= if ui.ctx().input(|i| i.any_touches()) {
                        22.
                    } else {
                        13.
                    }
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|x| x.0)
        });
        for (s, at) in &points {
            let chosen = self.operator.station.as_ref() == Some(&s.key);
            let sample_time = station_array::station_sample_time(s, &self.projected, cursor);
            let stale = station_array::stale_receipt(self, s, now, ui.ctx());
            symbol(
                &p,
                *at,
                station_array::coverage(s, &self.projected, sample_time),
                chosen,
                stale,
                dark,
            );
            reserved.push(Rect::from_center_size(*at, vec2(15., 15.)));
        }
        if marks_location && let Some(site) = self.my_location() {
            reserved.extend(paint_my_location(&p, tx, site, frame));
        }
        let mut label_items: Vec<_> = points
            .iter()
            .map(|(s, at)| {
                let live_ratio = crate::station_monitor::current_map_ratio(
                    &self.backend,
                    &self.projected,
                    &s.channels,
                    now,
                    Some(ui.ctx()),
                );
                let selected = self.operator.station.as_ref() == Some(&s.key);
                let hovered_now = hit.is_some_and(|h| h.key == s.key);
                (*s, *at, selected, hovered_now, live_ratio)
            })
            .collect();
        // Prioritize selected, hovered, and highest-activity stations so active
        // labels always win collision placement on dense networks.
        label_items.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.3.cmp(&a.3))
                .then_with(|| {
                    b.4.is_some_and(crate::station_monitor::MapRatio::open)
                        .cmp(&a.4.is_some_and(crate::station_monitor::MapRatio::open))
                })
                .then_with(|| {
                    b.4.map_or(0, |r| r.peak_millis)
                        .cmp(&a.4.map_or(0, |r| r.peak_millis))
                })
                .then_with(|| a.0.name.cmp(&b.0.name))
        });
        for (s, at, selected, _, live_ratio) in label_items {
            let shown_ratio = self.operator.detector_ratio.then_some(live_ratio);
            let elevated = live_ratio.is_some_and(crate::station_monitor::MapRatio::open);
            station_label(
                &p,
                at,
                station_map_label_text(&s.name, shown_ratio),
                &mut reserved,
                selected,
                elevated,
                dark,
            );
        }
        if !watch && let Some(bar) = scene::scale_bar(&self.projected, self.map_camera.as_ref()) {
            reserved.push(panels::scale_label(&p, &bar));
        }
        if show_context {
            self.atlas.labels(&p, tx, dark, &mut reserved);
        }
        if !watch && self.layers.is_on(Layer::Graticule) {
            panels::graticule_labels(&p, &tx, frame, &reserved);
        }
        let over_controls = false;
        self.hovered = response
            .hover_pos()
            .filter(|_| !over_controls)
            .map(|pt| Point::new(pt.x, pt.y));
        if !over_controls {
            if response.dragged_by(egui::PointerButton::Primary) {
                let d = response.drag_delta();
                self.apply_map_command(map_interaction::MapCommand::Pan {
                    delta_x: d.x,
                    delta_y: d.y,
                });
            }
            if let Some(at) = self.hovered {
                let wheel = ui.ctx().input(|i| i.smooth_scroll_delta.y);
                if let Some(cmd) = map_interaction::command_for_wheel(wheel, at) {
                    self.apply_map_command(cmd);
                    ui.ctx().input_mut(|i| i.smooth_scroll_delta.y = 0.);
                }
            }
            if response.double_clicked() {
                response.request_focus();
                self.apply_map_command(map_interaction::MapCommand::FitAll);
            } else if response.clicked()
                && let Some(at) = self.hovered
            {
                response.request_focus();
                if self.location.map_armed() {
                    self.pick_location_at(at);
                } else if let Some(s) = hit.filter(|_| !self.site_ui.map_pick_armed()) {
                    self.operator.station = Some(s.key.clone());
                    self.array.station = Some(s.key.clone());
                } else {
                    self.operator.station = None;
                    if !watch {
                        self.choose_map_point(at);
                    }
                }
            }
        }
        let id = hit.map(|s| s.key.as_str());
        if self.operator.hover.as_ref().map(|h| h.0.as_str()) != id {
            self.operator.hover = id.map(|s| (s.to_owned(), now));
        }
        let hovered = self.operator.hover.as_ref().and_then(|(s, start)| {
            let dwell = Duration::from_millis(170);
            let elapsed = now.saturating_duration_since(*start);
            if elapsed >= dwell {
                Some(s.clone())
            } else {
                ui.ctx().request_repaint_after(dwell - elapsed);
                None
            }
        });
        let chosen = self.operator.station.as_ref().or(hovered.as_ref());
        if !self.operator.details
            && let Some((s, at)) = points.iter().find(|(s, _)| Some(&s.key) == chosen)
        {
            self.station_popup(ui, frame, s, *at, self.operator.station.is_some(), now);
        }
        response.widget_info(|| {
            let description = if show_science {
                format!(
                    "{} {} {} {}",
                    scene::camera_status_text_with_context(
                        &self.projected,
                        self.map_camera.as_ref(),
                        self.map_camera_error,
                        show_context && self.atlas.ready()
                    ),
                    if self.map_shows_private_sites() {
                        crate::site_ui::map_accessibility_text(
                            &self.projected,
                            self.site_ui.selected_site_id(),
                        )
                    } else {
                        String::new()
                    },
                    crate::motion_ui::accessibility_text(
                        &self.projected,
                        self.selected_motion.as_ref()
                    ),
                    field_ui::accessibility_text(
                        &self.projected,
                        self.selected_field.as_ref(),
                        self.field_pinned.as_ref()
                    )
                )
            } else {
                "Geography only".to_owned()
            };
            egui::WidgetInfo::labeled(
                egui::WidgetType::Label,
                true,
                format!(
                    "Geographic map. {} visible station groups. {description}",
                    points.len()
                ),
            )
        });
    }

    fn station_popup(
        &mut self,
        ui: &Ui,
        bounds: Rect,
        s: &Station,
        at: Pos2,
        pinned: bool,
        now: Instant,
    ) {
        let cursor =
            waveform_view::replay_cursor(&self.backend, self.backend.replay_clock_stale_at(now));
        let motion = if pinned && self.view == View::Map {
            cursor
                .and_then(|time| station_array::current_archive_motion(&self.projected, s, time))
                .cloned()
        } else {
            None
        };
        let live_ratio_line = self
            .projected
            .is_live_shadow()
            .then(|| {
                crate::station_monitor::display_ratio_line(
                    &self.backend,
                    &self.projected,
                    &s.channels,
                    now,
                )
            })
            .flatten();
        let w = 245_f32.min(bounds.width() - 12.);
        let h = if pinned { 178. } else { 143. }
            + if motion.is_some() { 24. } else { 0. }
            + if live_ratio_line.is_some() { 18. } else { 0. };
        let x = if at.x + w + 16. < bounds.right() {
            at.x + 14.
        } else {
            at.x - w - 14.
        };
        let pos = pos2(
            x.clamp(
                bounds.left() + 3.,
                (bounds.right() - w - 3.).max(bounds.left() + 3.),
            ),
            (at.y - h / 2.).clamp(
                bounds.top() + 3.,
                (bounds.bottom() - h - 4.).max(bounds.top() + 3.),
            ),
        );
        let win = station_array::window(self, now);
        let channels: Vec<_> = s.channels.iter().take(3).cloned().collect();
        if let Some(window) = win {
            station_array::admit_traces(self, &channels, w, window, ui.ctx());
        }
        let popup = egui::Area::new("station trace inspector".into())
            .order(egui::Order::Foreground)
            .movable(false)
            .interactable(pinned)
            .fixed_pos(pos)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style())
                    .inner_margin(8)
                    .show(ui, |ui| {
                        ui.set_width(w - 16.);
                        ui.horizontal(|ui| {
                            ui.strong(&s.key);
                            if pinned {
                                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("Close").clicked() {
                                        self.operator.station = None;
                                        self.operator.hover = None;
                                    }
                                });
                            }
                        });
                        if channels.is_empty() {
                            if let Some(obs) = self
                                .projected
                                .stations()
                                .iter()
                                .find(|o| o.station_id == s.name)
                            {
                                ui.label(format!(
                                    "{}  {:.3} {} · {}",
                                    obs.measure, obs.value, obs.units, obs.quality
                                ));
                            }
                            ui.weak("No waveform channels published");
                        } else {
                            for source in &channels {
                                ui.horizontal(|ui| {
                                    ui.add_sized(
                                        [34., 23.],
                                        egui::Label::new(
                                            RichText::new(station_array::short_channel(source))
                                                .monospace(),
                                        ),
                                    );
                                    station_array::trace(
                                        ui,
                                        source,
                                        station_array::raw_view(&self.projected, source),
                                        win,
                                        cursor,
                                        23.,
                                        None,
                                    );
                                });
                            }
                            if let Some((a, b)) = win {
                                ui.weak(format!(
                                    "{}–{} UTC · {}",
                                    station_array::time_label(a),
                                    station_array::time_label(b),
                                    waveform_view::drawn_counts(self.requests.display_filter)
                                ));
                            }
                            if self.projected.is_live_shadow() {
                                ui.weak(station_array::live_label(
                                    self,
                                    &channels[0],
                                    now,
                                    ui.ctx(),
                                ));
                                if let Some(ratio_text) = &live_ratio_line {
                                    ui.weak(ratio_text);
                                }
                            }
                        }
                        if pinned {
                            ui.horizontal(|ui| {
                                if ui.small_button("Station array").clicked() {
                                    self.array.station = Some(s.key.clone());
                                    self.view = View::Array;
                                }
                                if let Some(source) = channels.first()
                                    && ui.small_button("Waveforms").clicked()
                                {
                                    self.open_waveform_channel(source.clone());
                                }
                                if ui.small_button("Inspect").clicked() {
                                    station_array::inspect_instrument(self, s);
                                }
                            });
                            if let Some(motion) = motion
                                && ui.small_button("Inspect original motion").clicked()
                            {
                                self.open_motion_inspector(motion);
                                self.operator.station = None;
                                self.operator.hover = None;
                            }
                        }
                    });
            });
        let edge = popup.response.rect.clamp(at);
        let direction = edge - at;
        if direction.length() > 7. {
            ui.painter_at(bounds).line_segment(
                [at + direction.normalized() * 6., edge],
                Stroke::new(1_f32, theme::paint(neutral::TEXT_SECONDARY)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{client::Connection, projection};
    use eew_backend::LinkState;
    use eew_protocol::{ClockRunState, ClockState, ProtocolTimestamp, Rate, Revision};

    #[test]
    fn watch_map_starts_with_stations_and_published_science_visible() {
        let mut workspace = Workspace::default();
        workspace.apply_startup_layout(crate::setup::StartupLayout::default());
        assert!(workspace.watch_stations && workspace.watch_science);
        assert!(!workspace.detector_ratio);
    }

    #[test]
    fn station_labels_add_the_peak_ratio_only_when_asked() {
        let ratio = DetectorRatio {
            peak_millis: 1_850,
            threshold_millis: 4_000,
        };
        assert_eq!(station_label_text("PASC", None), "PASC");
        assert_eq!(station_label_text("PASC", Some(Some(ratio))), "PASC 1.85");
        assert_eq!(station_label_text("PASC", Some(None)), "PASC –");
        let open = DetectorRatio {
            peak_millis: 6_120,
            ..ratio
        };
        assert_eq!(
            station_label_text("PASC", Some(Some(open))),
            "PASC 6.12 open"
        );
    }

    #[test]
    fn waiting_for_the_first_result_is_monitoring_only_with_fresh_bound_inputs() {
        let receipt = Duration::from_secs(2);
        let activity = FeedActivity::Receiving {
            stations: 3,
            configured: 4,
            refresh_after: receipt,
        };
        let publication = crate::client::SitePublicationTime {
            monotonic_nanos: 100,
            utc_nanos: 100,
            writer_age: Duration::from_millis(100),
        };
        let first = waiting_for_site_alert(
            activity,
            true,
            Some(publication),
            UnavailableReason::AwaitingDecision,
        );
        assert_eq!(first.title, "No shaking alert");
        assert!(first.detail.starts_with("Monitoring for shaking"));
        assert_eq!(first.readiness, AlertReadiness::Monitoring);
        assert_eq!(
            first.repaint_after,
            Some(current::PUBLICATION_TIMEOUT - publication.writer_age)
        );
        assert!(!first.show_site_evidence && first.level.is_none());

        let limited = waiting_for_site_alert(
            activity,
            true,
            Some(publication),
            UnavailableReason::ParentUnavailable,
        );
        assert_eq!(limited.title, "Waiting for usable shaking data");
        assert_eq!(limited.readiness, AlertReadiness::WaitingForMeasurements);
        assert!(!limited.show_site_evidence && limited.level.is_none());

        let stale =
            waiting_for_site_alert(activity, true, None, UnavailableReason::ParentUnavailable);
        assert!(
            stale
                .detail
                .contains("last assessment lacked usable shaking")
        );
        assert_eq!(stale.readiness, AlertReadiness::Unavailable);
        assert_eq!(stale.repaint_after, Some(receipt));

        for (activity, selected, publication) in [
            (FeedActivity::Delayed, true, Some(publication)),
            (activity, false, Some(publication)),
            (activity, true, None),
            (
                activity,
                true,
                Some(crate::client::SitePublicationTime {
                    writer_age: current::PUBLICATION_TIMEOUT,
                    ..publication
                }),
            ),
        ] {
            let unknown = waiting_for_site_alert(
                activity,
                selected,
                publication,
                UnavailableReason::AwaitingDecision,
            );
            assert_eq!(unknown.readiness, AlertReadiness::Unavailable);
            assert_ne!(unknown.title, "No shaking alert");
        }
    }

    #[test]
    fn saved_location_badge_has_contrast_and_clear_space_in_both_palettes()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_viz::color::{Rgb, contrast_ratio};
        use egui::epaint::Shape;

        let rgb = |color: Color32| Rgb::new(color.r(), color.g(), color.b());
        let frame = Rect::from_min_size(Pos2::ZERO, vec2(320.0, 180.0));
        let ctx = egui::Context::default();
        for night in [false, true] {
            for (at, right) in [(pos2(160.0, 90.0), true), (pos2(305.0, 6.0), false)] {
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(frame),
                        ..Default::default()
                    },
                    |ctx| {
                        theme::select_palette(night);
                        let painter = ctx.layer_painter(egui::LayerId::background());
                        paint_location_badge(&painter, at, frame, theme::paint(neutral::ACCENT));
                        theme::select_palette(false);
                    },
                );
                let mut shapes = output.shapes.iter().map(|clipped| &clipped.shape);
                let Some(Shape::Circle(casing)) =
                    shapes.find(|shape| matches!(shape, Shape::Circle(_)))
                else {
                    return Err("location marker casing is missing".into());
                };
                let Some(Shape::Circle(ring)) = shapes.next() else {
                    return Err("location marker ring is missing".into());
                };
                let Some(Shape::Rect(label)) = shapes.find(|shape| matches!(shape, Shape::Rect(_)))
                else {
                    return Err("location label surface is missing".into());
                };
                let Some(Shape::Text(text)) = shapes.next() else {
                    return Err("location label text is missing".into());
                };
                assert_eq!(text.galley.job.text, "Your location");
                assert_eq!(label.fill.a(), 255);
                assert!(contrast_ratio(rgb(text.fallback_color), rgb(label.fill)) >= 4.5);
                assert!(contrast_ratio(rgb(ring.stroke.color), rgb(casing.fill)) >= 3.0);
                let gap = if right {
                    label.rect.left() - (at.x + casing.radius)
                } else {
                    at.x - casing.radius - label.rect.right()
                };
                assert!(gap >= 8.0);
                assert!(frame.contains_rect(label.rect));
            }
        }
        Ok(())
    }

    #[test]
    fn watch_status_preserves_the_admitted_decision_and_withholds_an_incoherent_cut() {
        let mut backend = BackendView {
            connection: Connection::Compatible,
            mode: Some(BackendMode::OfflineDemo),
            products: projection::decision_envelopes_for_tests(None).into(),
            ..Default::default()
        };
        let projected = Projected::from_envelopes(&backend.products);
        let record = &projected.decision_views()[0].records[0];
        let now = backend.publication_received_at;
        let time = WatchTime { now, site: None };
        let card = summary(&backend, &projected, &[], None, false, None, time);
        assert_eq!(card.title, "Recorded alert · Active");
        assert_eq!(
            card.detail,
            format!(
                "Revision {} · Current alert status is unknown.",
                record.identity.revision
            )
        );
        assert!(card.level.is_none());
        assert_eq!(
            summary(&backend, &projected, &[], None, true, None, time).detail,
            "Decision data omitted from shareable capture"
        );
        let at = ProtocolTimestamp::from_utc(record.generated_at_utc.utc());
        backend.clock = Some(ClockState {
            state: ClockRunState::Stalled,
            observed_at_utc: at,
            data_time_utc: Some(at),
            replay_position_ns: Some(0),
            clock_uncertainty_ns: 0,
            rate: Rate::ORIGINAL,
        });
        assert_eq!(
            summary(&backend, &projected, &[], None, false, None, time).title,
            "Alert status unavailable"
        );
        backend.clock = None;
        backend.connection = Connection::Resnapshotting;
        assert_eq!(
            summary(&backend, &projected, &[], None, false, None, time).title,
            "Alert status unavailable"
        );
    }

    #[test]
    fn recorded_regional_updates_and_terminal_states_never_request_alert_attention()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_core::DecisionAction;
        use eew_domain::MonotonicTimestamp;

        let root = tempfile::tempdir()?;
        let updated = projection::amended_regional_envelopes_for_tests(DecisionAction::Update);
        let cancelled = projection::amended_regional_envelopes_for_tests(DecisionAction::Cancel);
        let expired = projection::expired_decision_envelopes_for_tests(Some("upstream_closed"));
        let observed_at = updated[0].effective_utc;
        let mut backend = BackendView {
            connection: Connection::Compatible,
            mode: Some(BackendMode::LiveShadow),
            clock: Some(ClockState {
                state: ClockRunState::Paused,
                observed_at_utc: observed_at,
                data_time_utc: None,
                replay_position_ns: None,
                clock_uncertainty_ns: 0,
                rate: Rate::ORIGINAL,
            }),
            // A fresh IPC heartbeat comes from the relay's own clock.
            latest_publication_monotonic: Some(MonotonicTimestamp::from_nanos(9_000_000_000)),
            products: updated.into(),
            ..Default::default()
        };
        let check_recorded = |backend: &BackendView, state: &str, action: DecisionAction| {
            let projected = Projected::from_envelopes(&backend.products);
            let record = &projected.decision_views()[0].records[0];
            assert_eq!(record.action, action);
            assert_eq!(record.identity.revision, 2);
            let now = backend.publication_received_at;
            let card = summary(
                backend,
                &projected,
                &[],
                None,
                false,
                None,
                WatchTime { now, site: None },
            );
            assert_eq!(card.title, format!("Recorded alert · {state}"));
            assert!(card.level.is_none());
            let text = watch_card_text(root.path(), backend.clone(), None, Duration::ZERO);
            assert!(text.contains(&*card.title), "{text}");
            assert!(
                text.contains("Revision 2 · Current alert status is unknown"),
                "{text}"
            );
            assert!(text.contains("Details"), "{text}");
        };
        check_recorded(&backend, "Active", DecisionAction::Update);

        backend.connection = Connection::Disconnected {
            since: backend.publication_received_at,
        };
        let disconnected = watch_card_text(root.path(), backend.clone(), None, Duration::ZERO);
        assert!(
            disconnected.contains("Alert status unavailable"),
            "{disconnected}"
        );
        assert!(
            !disconnected.contains("Recorded decision"),
            "{disconnected}"
        );

        backend.connection = Connection::Compatible;
        backend.publication_received_at += Duration::from_secs(10);
        check_recorded(&backend, "Active", DecisionAction::Update);
        backend.products = cancelled.into();
        check_recorded(&backend, "Cancelled", DecisionAction::Cancel);
        backend.products = expired.into();
        check_recorded(&backend, "Expired", DecisionAction::Expire);
        Ok(())
    }

    #[test]
    fn watch_status_names_the_journal_bound_and_clears_on_replacement() {
        let fixture = projection::development_station_health_for_tests();
        for (category, text) in [
            (REGIONAL_JOURNAL_BYTE_LIMIT, "Journal byte limit"),
            (
                REGIONAL_JOURNAL_FREE_SPACE_RESERVE,
                "Journal free-space reserve",
            ),
            (
                REGIONAL_JOURNAL_FINALIZATION_UNCONFIRMED,
                "Journal finalization unconfirmed",
            ),
        ] {
            let mut failed = fixture.clone();
            failed.payload["failure_category"] = serde_json::json!(category);
            assert_eq!(
                journal_status(&Projected::from_envelopes(&[failed])),
                Some(text)
            );
        }
        assert_eq!(journal_status(&Projected::from_envelopes(&[fixture])), None);
    }

    fn watch_card_text(
        root: &std::path::Path,
        backend: BackendView,
        selected_site: Option<&OpaqueId>,
        elapsed_since_cut: Duration,
    ) -> String {
        watch_card_readback(root, backend, selected_site, elapsed_since_cut, false)
    }

    fn watch_card_readback(
        root: &std::path::Path,
        backend: BackendView,
        selected_site: Option<&OpaqueId>,
        elapsed_since_cut: Duration,
        details_open: bool,
    ) -> String {
        let (ctx, mut console, now, wall) = watch_card_fixture(
            root,
            backend,
            selected_site,
            elapsed_since_cut,
            details_open,
        );
        let mut text = String::new();
        for _ in 0..2 {
            let frame = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 560.))),
                    ..Default::default()
                },
                |ctx| console.watch_card_at(ctx, now, wall),
            );
            if let Some(tree) = frame.platform_output.accesskit_update {
                for text_value in tree
                    .nodes
                    .iter()
                    .flat_map(|(_, node)| node.label().into_iter().chain(node.value()))
                {
                    text.push_str(text_value);
                    text.push('\n');
                }
            }
        }
        text
    }

    #[test]
    fn a_demo_restart_plays_only_after_it_completed() {
        use crate::client::delivery::Phase;
        use eew_protocol::CommandStatus;
        assert_eq!(super::demo_restart_next(None), None);
        for waiting in [
            Phase::Queued,
            Phase::Sent,
            Phase::Acknowledged(CommandStatus::Accepted),
        ] {
            assert_eq!(super::demo_restart_next(Some(&waiting)), Some(false));
        }
        assert_eq!(
            super::demo_restart_next(Some(&Phase::Acknowledged(CommandStatus::Completed))),
            Some(true)
        );
        for ended in [
            Phase::Failed,
            Phase::Superseded,
            Phase::Acknowledged(CommandStatus::Rejected),
            Phase::Acknowledged(CommandStatus::Failed),
            Phase::Acknowledged(CommandStatus::Superseded),
        ] {
            assert_eq!(super::demo_restart_next(Some(&ended)), None);
        }
    }

    #[test]
    fn the_setup_panel_sits_below_a_sample_alert_band_in_the_same_frame()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let (ctx, mut console, now, wall) = watch_card_fixture(
            root.path(),
            BackendView::default(),
            None,
            Duration::ZERO,
            false,
        );
        console.view = View::Watch;
        console.operator.monitor_test = true;
        console.guide.open_status();
        // Two passes: areas know their size from the first.
        for _ in 0..2 {
            let _frame = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
                    ..Default::default()
                },
                |ctx| {
                    console.watch_card_at(ctx, now, wall);
                    console.show_setup_guide(ctx);
                },
            );
        }
        let band = ctx
            .memory(|memory| memory.area_rect(egui::Id::new("watch alert band")))
            .ok_or("sample band drawn")?;
        let panel = ctx
            .memory(|memory| memory.area_rect(egui::Id::new("set up shakemon")))
            .ok_or("setup panel drawn")?;
        assert_eq!(console.operator.card_rect, Some(band));
        assert!(panel.top() >= band.bottom(), "{panel:?} overlaps {band:?}");
        Ok(())
    }

    fn watch_card_fixture(
        root: &std::path::Path,
        backend: BackendView,
        selected_site: Option<&OpaqueId>,
        elapsed_since_cut: Duration,
        details_open: bool,
    ) -> (egui::Context, Console, Instant, Option<ProtocolTimestamp>) {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let endpoint = root
            .join("watch-fallback.sock")
            .to_string_lossy()
            .into_owned();
        let mut console = Console::new(&ctx, endpoint, false);
        console.operator.details = details_open;
        let now = backend.publication_received_at + elapsed_since_cut;
        let wall = backend.latest_message_transit.as_ref().and_then(|timing| {
            let eew_protocol::UtcBoundaryEvidence::Observed { at_utc, .. } =
                timing.client_validated_utc
            else {
                return None;
            };
            let elapsed = i64::try_from(elapsed_since_cut.as_nanos()).ok()?;
            let nanos = at_utc.unix_nanos().checked_add(elapsed)?;
            eew_domain::UtcTimestamp::from_unix_nanos(nanos)
                .ok()
                .map(ProtocolTimestamp::from_utc)
        });
        console.projected = Projected::from_envelopes(&backend.products);
        console.backend = std::sync::Arc::new(backend);
        if let Some(site) = selected_site {
            console
                .site_ui
                .select_for_capture(&console.projected, site.as_str(), "", false);
        }
        (ctx, console, now, wall)
    }

    #[test]
    fn map_program_menu_reveals_at_the_top_center_and_reaches_the_full_tools_menu()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let (ctx, mut console, start, _) = watch_card_fixture(
            root.path(),
            BackendView::default(),
            None,
            Duration::ZERO,
            false,
        );
        console.setup.close();
        console.guide.close();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800., 560.));
        for view in [View::Watch, View::Map] {
            console.view = view;
            let mut time = if view == View::Watch { 0_u32 } else { 100_u32 };
            let mut draw = |console: &mut Console, events: Vec<egui::Event>| {
                time += 1;
                let elapsed = Duration::from_millis(u64::from(time) * 25);
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        time: Some(elapsed.as_secs_f64()),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        console.map_program_menu(ctx, start + elapsed);
                    },
                )
            };
            let _frame = draw(&mut console, vec![egui::Event::PointerMoved(pos2(10., 4.))]);
            let _frame = draw(
                &mut console,
                vec![egui::Event::PointerMoved(pos2(400., 4.))],
            );
            let mut frames = Vec::new();
            for _ in 0..10 {
                frames.push(draw(&mut console, Vec::new()));
            }
            let bar = console
                .operator
                .map_menu
                .bar
                .ok_or("missing top-center menu")?;
            assert!(
                (bar.center().x - screen.center().x).abs() <= 2.
                    && bar.top() < 10.
                    && bar.width() < 320.
                    && bar.height() < 46.,
                "{bar:?}"
            );
            let button = frames
                .into_iter()
                .filter_map(|frame| frame.platform_output.accesskit_update)
                .flat_map(|tree| tree.nodes)
                .find(|(_, node)| node.label() == Some("Tools"))
                .map(|(id, _)| id)
                .ok_or("Tools accessibility button")?;
            let event = egui::Event::AccessKitActionRequest(accesskit::ActionRequest {
                action: accesskit::Action::Click,
                target: button,
                data: None,
            });
            let mut result = vec![draw(&mut console, vec![event])];
            result.push(draw(&mut console, vec![]));
            let labels: Vec<_> = result
                .into_iter()
                .filter_map(|frame| frame.platform_output.accesskit_update)
                .flat_map(|tree| tree.nodes)
                .filter_map(|(_, node)| node.label().map(str::to_owned))
                .collect();
            assert!(
                labels
                    .iter()
                    .any(|label| label == "Alert display and sound…"),
                "{labels:?}"
            );
            egui::Popup::close_all(&ctx);
            let _frame = draw(
                &mut console,
                vec![egui::Event::PointerMoved(pos2(15., 400.))],
            );
            for _ in 0..21 {
                let _frame = draw(&mut console, vec![]);
            }
            assert!(console.operator.map_menu.bar.is_none());
        }
        Ok(())
    }

    #[test]
    fn pinned_raw_map_popup_opens_only_exact_archive_motion()
    -> Result<(), Box<dyn std::error::Error>> {
        const ACTION: &str = "Inspect original motion";
        let root = tempfile::tempdir()?;
        let mut motion = projection::authored_motion_fixture();
        let expected_id = OpaqueId::new("fixture", "authored.motion.current")?;
        motion.product_id = expected_id.clone();
        motion.payload["observation_id"] = expected_id.as_str().into();
        let start = motion.created_utc.unix_nanos();
        let mut geography = Vec::new();
        let mut channels = Vec::new();
        for (input, axis) in motion.payload["inputs"]
            .as_array_mut()
            .ok_or("authored original motion inputs")?
            .iter_mut()
            .zip(["Z", "N", "E"])
        {
            let source = format!("FDSN:XF_TEST_00_H_H_{axis}");
            input["canonical_source"] = source.clone().into();
            geography.push(serde_json::json!({
                "source": source,
                "latitude": 34.0,
                "longitude": -118.0,
                "start_unix_nanos": start - 20_000_000,
                "end_exclusive_unix_nanos": start + 1_000_000_000,
                "snapshot_sha256": input["metadata_snapshot_sha256"],
                "epoch_sha256": input["metadata_epoch_sha256"]
            }));
            channels.push(source);
        }
        let mut previous = motion.clone();
        previous.product_id = OpaqueId::new("fixture", "authored.motion.other")?;
        previous.payload["observation_id"] = previous.product_id.as_str().into();
        // Same station, location, and channels with one different original snapshot.
        previous.payload["inputs"][0]["metadata_snapshot_sha256"] = "f".repeat(64).into();
        let mut session = motion.clone();
        session.product_id = OpaqueId::new("fixture", "authored.session")?;
        session.product_kind = ProductKind::HistoricalSession;
        session.payload_schema_version = eew_backend::historical::HISTORICAL_SESSION_SCHEMA.into();
        session.payload = serde_json::json!({
            "schema_version": session.payload_schema_version,
            "channels": channels,
            "channel_geography": geography,
        });
        let backend = BackendView {
            connection: Connection::Compatible,
            mode: Some(BackendMode::ArchiveReplay),
            clock: Some(ClockState {
                state: ClockRunState::Paused,
                observed_at_utc: motion.created_utc,
                data_time_utc: Some(motion.created_utc),
                replay_position_ns: Some(0),
                clock_uncertainty_ns: 0,
                rate: Rate::ORIGINAL,
            }),
            products: vec![session.clone(), previous.clone(), motion.clone()].into(),
            ..Default::default()
        };
        let (ctx, mut console, now, _) =
            watch_card_fixture(root.path(), backend, None, Duration::ZERO, false);
        console.view = View::Map;
        console.selected_motion = Some(previous.product_id.clone());
        let station = station_array::stations(&console.projected, Some(start))
            .into_iter()
            .find(|station| station.key == "XF.TEST.00.HH")
            .ok_or("admitted raw archive station")?;
        let render = |console: &mut Console, pinned, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640., 420.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        console.station_popup(
                            ui,
                            ui.max_rect(),
                            &station,
                            pos2(200., 140.),
                            pinned,
                            now,
                        );
                    });
                },
            )
            .platform_output
            .accesskit_update
            .map_or_else(Vec::new, |update| update.nodes)
        };
        // The Area can require a sizing pass before its controls appear in accessibility.
        let controls = |console: &mut Console, pinned| {
            let mut nodes = render(console, pinned, Vec::new());
            nodes.extend(render(console, pinned, Vec::new()));
            nodes
        };
        let hover = controls(&mut console, false);
        assert!(
            hover
                .iter()
                .any(|(_, node)| node.value() == Some(station.key.as_str()))
        );
        assert!(!hover.iter().any(|(_, node)| node.label() == Some(ACTION)));
        console.operator.station = Some(station.key.clone());

        let mut missing = session.clone();
        assert!(
            missing.payload["channel_geography"][0]
                .as_object_mut()
                .ok_or("authored channel geography")?
                .remove("epoch_sha256")
                .is_some()
        );
        console.projected = Projected::from_envelopes(&[missing, motion.clone()]);
        let missing = controls(&mut console, true);
        for label in ["Station array", "Waveforms", "Inspect"] {
            assert!(missing.iter().any(|(_, node)| node.label() == Some(label)));
        }
        assert!(!missing.iter().any(|(_, node)| node.label() == Some(ACTION)));
        let mut competing = previous.clone();
        competing.payload["inputs"] = motion.payload["inputs"].clone();
        console.projected =
            Projected::from_envelopes(&[session.clone(), competing, motion.clone()]);
        assert_eq!(console.projected.station_motion().len(), 2);
        let ambiguous = controls(&mut console, true);
        assert!(
            !ambiguous
                .iter()
                .any(|(_, node)| node.label() == Some(ACTION))
        );

        console.projected = Projected::from_envelopes(&[session, previous, motion]);
        assert_eq!(console.projected.station_motion().len(), 2);
        let pinned = controls(&mut console, true);
        let (target, button) = pinned
            .iter()
            .find(|(_, node)| node.label() == Some(ACTION))
            .ok_or("original motion button is available to accessibility")?;
        assert!(button.supports_action(accesskit::Action::Focus));
        drop(render(
            &mut console,
            true,
            vec![egui::Event::AccessKitActionRequest(
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target: *target,
                    data: None,
                },
            )],
        ));
        assert_eq!(console.selected_motion, Some(expected_id));
        assert_eq!(console.view, View::Map);
        assert_eq!(console.tab, SideTab::Inspect);
        assert!(console.inspector_visible);
        assert!(console.operator.station.is_none());
        Ok(())
    }

    #[test]
    fn watch_card_distinguishes_waiting_from_unverified_receipts()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let fixture = projection::development_station_health_for_tests();
        let mut input = eew_backend::FeedHealth {
            feed_id: "development.station".to_owned(),
            link_state: LinkState::Connected,
            source_kind: eew_backend::SourceKind::LiveStream,
            clock_quality: eew_backend::ClockQuality::HostUnqualified,
            stations: eew_backend::StationCensus {
                named: 2,
                delivering: 0,
                degraded: 0,
                silent: 2,
            },
            ..eew_backend::FeedHealth::bundled()
        };
        let live =
            |input: &eew_backend::FeedHealth| -> Result<BackendView, eew_backend::BackendError> {
                Ok(BackendView {
                    connection: Connection::Compatible,
                    mode: Some(BackendMode::LiveShadow),
                    products: vec![eew_backend::scenario::feed_envelope(
                        &fixture.producer,
                        fixture.created_utc,
                        Revision::FIRST,
                        input,
                    )?]
                    .into(),
                    ..Default::default()
                })
            };
        let awaiting = watch_card_text(root.path(), live(&input)?, None, Duration::ZERO);
        assert!(awaiting.contains("Waiting for station data"), "{awaiting}");
        assert!(
            awaiting.contains("waiting for fresh readings"),
            "{awaiting}"
        );
        input.stations.delivering = 1;
        input.stations.silent = 1;
        let unverified = watch_card_text(root.path(), live(&input)?, None, Duration::ZERO);
        assert!(
            unverified.contains("Station status unavailable"),
            "{unverified}"
        );
        assert!(
            !unverified.contains("Receiving station data"),
            "{unverified}"
        );
        let archived = watch_card_text(
            root.path(),
            BackendView {
                connection: Connection::Compatible,
                mode: Some(BackendMode::ArchiveReplay),
                products: projection::bundled_envelopes_for_tests(0).into(),
                ..Default::default()
            },
            None,
            Duration::ZERO,
        );
        assert!(
            archived.contains("Shaking alerts unavailable"),
            "{archived}"
        );
        assert!(
            archived.contains("This recording has no site alert assessment."),
            "{archived}"
        );
        for text in [&awaiting, &unverified, &archived] {
            assert!(!text.contains("No active alert"), "{text}");
            assert!(
                !text.contains("Shaking below alert level in replay"),
                "{text}"
            );
        }
        Ok(())
    }

    #[test]
    fn watch_card_expires_regional_receipts_on_the_roster_lease_and_recovers()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_backend::live_station::{
            monitor::{Monitor, PRODUCT_ID, SCHEMA, Station},
            view::{Channel, Health},
        };
        use eew_domain::{EvidenceClass, MonotonicTimestamp, UtcTimestamp};

        let root = tempfile::tempdir()?;
        let mut roster = projection::development_station_health_for_tests();
        let mut primary: Health = serde_json::from_value(roster.payload.clone())?;
        primary.transport_link = LinkState::Connected;
        primary.finished = false;
        primary.failure_category = None;
        let mut secondary = primary.clone();
        let channel = "FDSN:XF_DIF02_00_H_H_Z".to_owned();
        secondary.configured_sources = vec![channel.clone()];
        secondary.channels = vec![Channel {
            canonical_source: channel,
            provider: "authored".to_owned(),
            endpoint: "localhost".to_owned(),
            transport_session: "secondary".to_owned(),
            capture_record_id: "authored.record.1".to_owned(),
            payload_sha256: "a".repeat(64),
            snapshot_sha256: "b".repeat(64),
            epoch_sha256: "c".repeat(64),
            latitude_degrees: 0.,
            longitude_degrees: 0.,
            elevation_meters: 0.,
            sample_start_utc: UtcTimestamp::from_unix_nanos(1)?,
            sample_end_utc: UtcTimestamp::from_unix_nanos(2)?,
            receipt_utc: secondary.observed.utc,
            receipt_monotonic: secondary.observed.monotonic,
            evidence_class: EvidenceClass::SyntheticFaultInjection,
        }];
        let mut monitor = Monitor {
            schema_version: SCHEMA.to_owned(),
            stations: vec![
                Station {
                    network: "XF".to_owned(),
                    station: "DIF01".to_owned(),
                    active_transport_session: Some("primary".to_owned()),
                    health: primary,
                    display_ratio: None,
                },
                Station {
                    network: "XF".to_owned(),
                    station: "DIF02".to_owned(),
                    active_transport_session: Some("secondary".to_owned()),
                    health: secondary,
                    display_ratio: None,
                },
            ],
            ntp_clock: None,
        };
        let input = eew_backend::FeedHealth {
            feed_id: "development.station".to_owned(),
            stations: eew_backend::StationCensus {
                named: 1,
                silent: 1,
                ..Default::default()
            },
            ..eew_backend::FeedHealth::bundled()
        };
        let feed = eew_backend::scenario::feed_envelope(
            &roster.producer,
            roster.created_utc,
            Revision::FIRST,
            &input,
        )?;
        roster.product_id = OpaqueId::new("monitor", PRODUCT_ID)?;
        roster.payload_schema_version = SCHEMA.to_owned();
        let mut backend = BackendView {
            connection: Connection::Compatible,
            mode: Some(BackendMode::LiveShadow),
            latest_publication_monotonic: Some(monitor.stations[1].health.observed.monotonic),
            ..Default::default()
        };
        roster.payload = serde_json::to_value(&monitor)?;
        backend.products = vec![feed.clone(), roster.clone()].into();
        let lease = Duration::from_nanos(monitor.stations[1].health.receipt_stale_after_nanos);
        let one_nano = Duration::from_nanos(1);
        let projection = Projected::from_envelopes(&backend.products);
        let before = backend.publication_received_at + (lease - one_nano);
        let deadline = backend.publication_received_at + lease;
        assert_eq!(
            feed_activity(&backend, &projection, before).refresh_after(),
            Some(one_nano)
        );
        assert_eq!(
            feed_activity(&backend, &projection, deadline),
            FeedActivity::Delayed
        );
        let receiving = watch_card_text(root.path(), backend.clone(), None, lease - one_nano);
        assert!(
            receiving.contains("Receiving station data") && receiving.contains("1/2 stations"),
            "{receiving}"
        );
        let stale = watch_card_text(root.path(), backend.clone(), None, lease);
        assert!(stale.contains("Station data delayed"), "{stale}");
        assert!(!stale.contains("Receiving station data"), "{stale}");
        let mut clock_unavailable = backend.clone();
        clock_unavailable.latest_publication_monotonic = None;
        let unavailable = watch_card_text(root.path(), clock_unavailable, None, lease);
        assert!(
            unavailable.contains("Station status unavailable"),
            "{unavailable}"
        );
        assert!(
            !unavailable.contains("Receiving station data"),
            "{unavailable}"
        );

        let health = &mut monitor.stations[1].health;
        let receipt = MonotonicTimestamp::from_nanos(
            health.observed.monotonic.nanos() + health.receipt_stale_after_nanos,
        );
        health.observed.monotonic = receipt;
        health.channels[0].receipt_monotonic = receipt;
        health.channels[0].capture_record_id = "authored.record.2".to_owned();
        backend.latest_publication_monotonic = Some(receipt);
        backend.publication_received_at = deadline;
        roster.payload = serde_json::to_value(&monitor)?;
        backend.products = vec![feed.clone(), roster.clone()].into();
        let renewed = watch_card_text(root.path(), backend.clone(), None, Duration::ZERO);
        assert!(renewed.contains("Receiving station data"), "{renewed}");

        for (category, processing_failure, detail) in [
            (
                None,
                Some("authored processing failure"),
                "A monitored input reported a processing fault",
            ),
            (
                Some(REGIONAL_JOURNAL_BYTE_LIMIT),
                None,
                "Journal byte limit",
            ),
        ] {
            monitor.stations[1].health.failure_category = category.map(str::to_owned);
            monitor.stations[1].health.processing.failure = processing_failure.map(str::to_owned);
            roster.payload = serde_json::to_value(&monitor)?;
            backend.products = vec![feed.clone(), roster.clone()].into();
            let faulted = watch_card_text(root.path(), backend.clone(), None, Duration::ZERO);
            assert!(!faulted.contains("Receiving station data"), "{faulted}");
            assert!(faulted.contains(detail), "{faulted}");
        }
        monitor.stations[1].health.failure_category = None;
        monitor.stations[1].health.processing.failure = None;
        monitor.stations[1].active_transport_session = Some("replacement".to_owned());
        roster.payload = serde_json::to_value(&monitor)?;
        backend.products = vec![feed, roster].into();
        let awaiting = watch_card_text(root.path(), backend, None, Duration::ZERO);
        assert!(awaiting.contains("Waiting for station data"), "{awaiting}");
        Ok(())
    }

    fn retained_watch_policy_cut(
        input_env: &str,
    ) -> Result<(BackendView, Projected, OpaqueId), Box<dyn std::error::Error>> {
        let products: Vec<ProductEnvelope> =
            serde_json::from_slice(&std::fs::read(std::env::var(input_env)?)?)?;
        let projected = Projected::from_envelopes(&products);
        let [preview] = projected.site_policy_previews() else {
            return Err("expected one recorded policy preview".into());
        };
        let selected = OpaqueId::new("site_id", std::env::var("EEW_WATCH_QUIET_SITE_ID")?)?;
        let policy = &preview.product.payload;
        let at = ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
            policy.evaluated_unix_nanos,
        )?);
        let backend = BackendView {
            connection: Connection::Compatible,
            mode: Some(BackendMode::ArchiveReplay),
            clock: Some(ClockState {
                state: ClockRunState::Paused,
                observed_at_utc: at,
                data_time_utc: Some(at),
                replay_position_ns: Some(policy.evaluated_replay_nanos),
                clock_uncertainty_ns: 0,
                rate: Rate::ORIGINAL,
            }),
            products: products.into(),
            ..Default::default()
        };
        Ok((backend, projected, selected))
    }

    #[test]
    #[ignore = "requires an exact retained archive cut with a bound numeric no-action policy row"]
    fn watch_card_reports_only_the_selected_site_below_threshold_at_the_recorded_cut()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let (mut backend, projected, selected) =
            retained_watch_policy_cut("EEW_WATCH_QUIET_SITE_INPUT")?;
        let preview = &projected.site_policy_previews()[0];
        let policy = &preview.product.payload;
        let profile = projected
            .site(&selected)
            .and_then(|site| site.payload.local_decision_profile_id.as_ref())
            .ok_or("selected site profile")?;
        let parent = policy
            .rows
            .iter()
            .find(|row| {
                row.evaluation.site_id == selected.as_str()
                    && row.evaluation.policy_id == profile.as_str()
            })
            .ok_or("selected policy row")?
            .evaluation
            .parent_product_id
            .as_str();
        let at = backend
            .clock
            .and_then(|clock| clock.data_time_utc)
            .ok_or("replay time")?;
        let current = watch_card_text(
            root.path(),
            backend.clone(),
            Some(&selected),
            Duration::ZERO,
        );
        assert!(
            current.contains("Shaking below alert level in replay"),
            "{current}"
        );
        assert!(
            current.contains("The recorded assessment for this location is below the alert level."),
            "{current}"
        );
        let mut expired = backend.clone();
        let mut expired_products = expired.products.to_vec();
        expired_products
            .iter_mut()
            .find(|p| p.product_id.as_str() == parent)
            .ok_or("original policy parent")?
            .expiry_utc = Some(at);
        expired.products = expired_products.into();
        let expired = watch_card_text(root.path(), expired, Some(&selected), Duration::ZERO);
        assert!(
            expired.contains(
                "There is no below-alert-level assessment for this location in the recording."
            ),
            "{expired}"
        );
        let unselected = watch_card_text(root.path(), backend.clone(), None, Duration::ZERO);
        assert!(
            unselected.contains("Select a location to see its recorded shaking assessment."),
            "{unselected}"
        );
        let mut stalled = backend.clone();
        stalled.clock = backend.clock.map(|clock| ClockState {
            state: ClockRunState::Stalled,
            ..clock
        });
        let stalled = watch_card_text(root.path(), stalled, Some(&selected), Duration::ZERO);
        assert!(stalled.contains("Alert status unavailable"), "{stalled}");
        backend.clock = None;
        let incoherent = watch_card_text(root.path(), backend, Some(&selected), Duration::ZERO);
        assert!(
            incoherent.contains("The alert assessment is from a different point in the recording."),
            "{incoherent}"
        );
        for text in [&expired, &unselected, &stalled, &incoherent] {
            assert!(
                !text.contains("Shaking below alert level in replay"),
                "{text}"
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires an exact retained archive cut selecting the site profile with an active record"]
    fn watch_card_withholds_quiet_for_the_selected_active_profile()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let (backend, _, selected) = retained_watch_policy_cut("EEW_WATCH_ACTIVE_SITE_INPUT")?;
        let current = watch_card_text(root.path(), backend, Some(&selected), Duration::ZERO);
        assert!(current.contains("Shaking alerts unavailable"), "{current}");
        assert!(
            current.contains("An alert was active for this location in the recording."),
            "{current}"
        );
        assert!(
            !current.contains("Shaking below alert level in replay"),
            "{current}"
        );
        Ok(())
    }

    fn retained_live_site_cut(
        path: &std::path::Path,
    ) -> Result<BackendView, Box<dyn std::error::Error>> {
        #[derive(serde::Deserialize)]
        struct Cut {
            products: Vec<ProductEnvelope>,
            mode: BackendMode,
            service_instance_id: OpaqueId,
            #[serde(default)]
            stream_epoch: Option<OpaqueId>,
            backend_publication: eew_protocol::BackendPublication,
        }
        let cut: Cut = serde_json::from_slice(&std::fs::read(path)?)?;
        assert_eq!(cut.mode, BackendMode::LiveShadow);
        let received_at = Instant::now();
        let publication = cut.backend_publication;
        let transit = eew_protocol::MessageTransitTiming::current_with_publication(
            OpaqueId::new("retained frame", "fixture.publication")?,
            publication.at_utc,
            &publication,
            publication.at_utc,
        )?;
        Ok(BackendView {
            connection: Connection::Compatible,
            mode: Some(cut.mode),
            service_instance_id: Some(cut.service_instance_id.to_string()),
            stream_epoch: cut.stream_epoch.map(|epoch| epoch.to_string()),
            products: cut.products.into(),
            latest_publication_monotonic: Some(publication.at_monotonic),
            latest_message_transit: Some(transit),
            publication_received_at: received_at,
            // This retained-product check supplies a deterministic zero-delay clock.
            site_publication_clock: Some(crate::client::SitePublicationClock {
                hello_started_at: received_at,
                first_writer_nanos: publication.at_monotonic.nanos(),
            }),
            ..Default::default()
        })
    }

    #[test]
    fn current_site_lease_spends_ipc_transit_and_checks_the_original_wall_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_domain::{MonotonicTimestamp, UtcTimestamp};
        let stamp = MonotonicTimestamp::from_nanos;
        let reference = ProtocolTimestamp::parse("2026-08-24T12:00:00Z")?;
        let utc = |offset: i64| {
            UtcTimestamp::from_unix_nanos(reference.unix_nanos() + offset)
                .map(ProtocolTimestamp::from_utc)
        };
        let start = Instant::now();
        let writer =
            eew_protocol::BackendPublication::host_unqualified(reference, stamp(1_100_000_000));
        let transit = eew_protocol::MessageTransitTiming::current_with_publication(
            OpaqueId::new("fixture", "site.publication")?,
            reference,
            &writer,
            utc(100_000_000)?,
        )?;
        let mut backend = BackendView {
            latest_message_transit: Some(transit),
            latest_publication_monotonic: Some(writer.at_monotonic),
            site_publication_clock: Some(crate::client::SitePublicationClock {
                hello_started_at: start,
                first_writer_nanos: 1_000_000_000,
            }),
            publication_received_at: start + Duration::from_millis(150),
            ..Default::default()
        };
        let at = |backend: &BackendView, wall_utc, deadline, utc_limit| {
            site_decision_remaining(
                backend,
                WatchTime {
                    now: backend.publication_received_at,
                    site: backend
                        .site_publication_time_at(backend.publication_received_at, wall_utc),
                },
                stamp(1_050_000_000),
                stamp(deadline),
                reference.unix_nanos() + utc_limit,
            )
        };
        let fresh_wall = Some(utc(100_000_000)?);
        assert_eq!(
            at(&backend, fresh_wall, 1_500_000_000, 600_000_000),
            Ok(Duration::from_millis(350))
        );
        assert_eq!(
            at(
                &backend,
                Some(utc(600_000_000)?),
                1_500_000_000,
                600_000_000
            ),
            Err("The last shaking assessment has expired.")
        );
        assert_eq!(
            at(&backend, Some(reference), 1_500_000_000, 600_000_000),
            Err("ShakeMon could not verify the alert timing.")
        );
        assert_eq!(
            at(&backend, None, 1_500_000_000, 600_000_000),
            Err("ShakeMon could not verify the alert timing.")
        );

        // UTC still looks fresh after a backwards wall step inside transit.
        // The causal monotonic bound spends the original deadline anyway.
        backend.publication_received_at = start + Duration::from_millis(500);
        assert_eq!(
            backend.publication_monotonic_at(backend.publication_received_at),
            Some(1_100_000_000)
        );
        assert_eq!(
            at(&backend, fresh_wall, 1_400_000_000, 600_000_000),
            Err("The last shaking assessment has expired.")
        );
        backend.publication_received_at = start + Duration::from_millis(1_200);
        assert_eq!(
            at(&backend, fresh_wall, 3_500_000_000, 4_000_000_000),
            Err("Waiting for a current update from the alert service.")
        );
        Ok(())
    }

    #[test]
    fn current_site_cut_keeps_observed_expiry_when_wall_corrects_and_ipc_reconnects()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut watch = Workspace::default();
        let original_cut = Some((
            "policy.service.1",
            eew_domain::ContentHash::from_bytes([1; 32]),
        ));
        let next_cut = Some((
            "policy.service.1",
            eew_domain::ContentHash::from_bytes([2; 32]),
        ));
        let wall = ProtocolTimestamp::parse("2026-08-24T12:00:01Z")?;
        let stepped = ProtocolTimestamp::parse("2026-08-24T12:00:05Z")?;
        let expiry = ProtocolTimestamp::parse("2026-08-24T12:00:03Z")?.unix_nanos();
        let time = |mono, utc: ProtocolTimestamp| crate::client::SitePublicationTime {
            monotonic_nanos: mono,
            utc_nanos: utc.unix_nanos(),
            writer_age: Duration::ZERO,
        };
        let expired = watch
            .site_time
            .preserve(original_cut, Some(stepped), Some(time(20, stepped)))
            .ok_or("forward step")?;
        assert!(expired.utc_nanos >= expiry);
        assert!(watch.site_time.preserve(None, None, None).is_none());
        assert!(
            watch
                .site_time
                .preserve(original_cut, Some(wall), Some(time(10, wall)),)
                .is_none()
        );
        let after_reconnect = watch
            .site_time
            .preserve(original_cut, Some(stepped), Some(time(10, stepped)))
            .ok_or("same cut at corrected high water")?;
        assert!(after_reconnect.utc_nanos >= expiry);
        assert_eq!(after_reconnect.monotonic_nanos, 20);
        let next = watch
            .site_time
            .preserve(next_cut, Some(wall), Some(time(30, wall)))
            .ok_or("a genuinely new cut")?;
        assert!(next.utc_nanos < expiry);
        Ok(())
    }

    #[test]
    #[ignore = "requires retained current and terminal local site decisions"]
    fn sound_follows_the_same_selected_site_and_original_lease_in_every_workspace()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let fixture = std::path::PathBuf::from(std::env::var("EEW_WATCH_LIVE_SITE_INPUT")?);
        let live = retained_live_site_cut(&fixture.join("monitor-issue.json"))?;
        let projected = Projected::from_envelopes(&live.products);
        let issue = projected.current_site_decision().ok_or("admitted issue")?;
        let CurrentSiteDecisionStatus::Active { record, .. } = &issue.status else {
            return Err("active issue required".into());
        };
        let (ctx, mut console, now, wall) = watch_card_fixture(
            root.path(),
            live.clone(),
            Some(&issue.site_id),
            Duration::ZERO,
            false,
        );
        for view in View::all() {
            console.view = view;
            assert_eq!(
                console.live_sound_decision(&ctx, now, wall).map(|v| v.0),
                Some(record.identity.decision_id)
            );
        }
        assert!(
            console
                .live_sound_decision(&ctx, now + Duration::from_secs(20), wall)
                .is_none()
        );
        for mode in [BackendMode::ArchiveReplay, BackendMode::OfflineDemo] {
            let (ctx, mut console, now, wall) = watch_card_fixture(
                root.path(),
                BackendView {
                    mode: Some(mode),
                    ..live.clone()
                },
                Some(&issue.site_id),
                Duration::ZERO,
                false,
            );
            console.operator.monitor_test = true;
            assert!(console.live_sound_decision(&ctx, now, wall).is_none());
        }
        let disconnected = BackendView {
            connection: Connection::CatchingUp,
            ..live
        };
        let (ctx, mut console, now, wall) = watch_card_fixture(
            root.path(),
            disconnected,
            Some(&issue.site_id),
            Duration::ZERO,
            false,
        );
        assert!(console.live_sound_decision(&ctx, now, wall).is_none());
        Ok(())
    }

    #[test]
    #[ignore = "requires original authored regional monitor products and writer clocks"]
    fn admitted_watch_alert_ends_both_manual_display_tests()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let fixture = std::path::PathBuf::from(std::env::var("EEW_WATCH_LIVE_SITE_INPUT")?);
        let live = retained_live_site_cut(&fixture.join("monitor-issue.json"))?;
        let projected = Projected::from_envelopes(&live.products);
        let issue = projected.current_site_decision().ok_or("admitted policy")?;
        assert!(matches!(
            &issue.status,
            CurrentSiteDecisionStatus::Active { .. }
        ));
        let (ctx, mut console, now, wall) = watch_card_fixture(
            root.path(),
            live.clone(),
            Some(&issue.site_id),
            Duration::ZERO,
            true,
        );
        let offline = std::sync::Arc::new(BackendView {
            connection: crate::client::Connection::Connecting,
            ..live.clone()
        });
        console.backend = offline.clone();
        console.setup.open_personal_review();
        console.operator.monitor_test = true;
        let frame = |console: &mut Console, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100., 800.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    console.watch_card_at(ctx, now, wall);
                    console.show_startup_setup(ctx, now, wall);
                },
            )
            .platform_output
            .accesskit_update
            .expect("native watch and setup tree")
        };
        let has_text = |tree: &accesskit::TreeUpdate, text| {
            tree.nodes
                .iter()
                .any(|(_, node)| node.label() == Some(text) || node.value() == Some(text))
        };
        frame(&mut console, Vec::new());
        let before = frame(&mut console, Vec::new());
        let setup_preview = before
            .nodes
            .iter()
            .find_map(|(id, node)| (node.label() == Some("Preview an alert")).then_some(*id))
            .ok_or("manual setup preview button")?;
        frame(
            &mut console,
            vec![egui::Event::AccessKitActionRequest(
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target: setup_preview,
                    data: None,
                },
            )],
        );
        let both = frame(&mut console, Vec::new());
        assert_eq!(
            both.nodes
                .iter()
                .filter(|(_, node)| node.label() == Some("End test"))
                .count(),
            2
        );

        console.backend = std::sync::Arc::new(live);
        let active = frame(&mut console, Vec::new());
        assert!(console.setup.is_open() && console.operator.details);
        assert!(!console.operator.monitor_test);
        let readback = active
            .nodes
            .iter()
            .flat_map(|(_, node)| node.label().into_iter().chain(node.value()))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            readback.contains("Shaking alert.") && readback.contains("Rev "),
            "{readback}"
        );
        assert!(has_text(&active, "Personal test alerts"));
        for sample in ["Sample alert", "End test", "Preview an alert"] {
            assert!(
                !has_text(&active, sample),
                "sample control remained active: {sample}"
            );
        }

        console.backend = offline;
        let available_again = frame(&mut console, Vec::new());
        assert!(console.setup.is_open());
        assert!(has_text(&available_again, "Preview an alert"));
        assert!(!has_text(&available_again, "End test"));
        Ok(())
    }

    #[test]
    #[ignore = "requires original authored regional monitor products and writer clocks"]
    fn watch_card_follows_the_admitted_site_decision_and_its_original_lease()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let fixture = std::path::PathBuf::from(std::env::var("EEW_WATCH_LIVE_SITE_INPUT")?);
        let load =
            |name: &str| retained_live_site_cut(&fixture.join(format!("monitor-{name}.json")));

        let initial_view = watch_card_text(root.path(), load("initial")?, None, Duration::ZERO);
        assert!(
            initial_view.contains("Connecting to station feed"),
            "{initial_view}"
        );

        let issue = load("issue")?;
        let issue_projection = Projected::from_envelopes(&issue.products);
        let issued = issue_projection
            .current_site_decision()
            .ok_or("bound issue")?;
        let site = issued.site_id.clone();
        let CurrentSiteDecisionStatus::Active {
            record: initial, ..
        } = &issued.status
        else {
            return Err("expected an admitted issue".into());
        };

        let update = load("update")?;
        let update_projection = Projected::from_envelopes(&update.products);
        let revised_view = update_projection
            .current_site_decision()
            .ok_or("bound update")?;
        let CurrentSiteDecisionStatus::Active {
            record: revised,
            parent,
            cut_sha256,
            valid_until_monotonic,
            ..
        } = &revised_view.status
        else {
            return Err("expected an admitted update".into());
        };
        assert_eq!(initial.identity.decision_id, revised.identity.decision_id);
        assert!(revised.identity.revision > initial.identity.revision);
        let details = watch_card_readback(
            root.path(),
            update.clone(),
            Some(&site),
            Duration::ZERO,
            true,
        );
        let stored_site = update_projection
            .site(&site)
            .ok_or("selected site record")?;
        for evidence in [
            "Selected site evidence".to_owned(),
            stored_site.payload.label.clone(),
            revised_view.profile_id.clone(),
            format!("{} · revision {}", parent.product_id, parent.revision),
            cut_sha256.to_hex(),
            "Inspect original motion field".to_owned(),
        ] {
            assert!(details.contains(&evidence), "{evidence}: {details}");
        }
        let registry_identity = |name| {
            let path = root.path().join(name);
            let mut registry = eew_backend::site::SiteRegistry::load_local_file(&path, 2)?;
            let exact_site = &stored_site.payload;
            let saved = registry.create(exact_site.as_draft(), exact_site.created_utc)?;
            assert_eq!(
                &saved, exact_site,
                "the authored store must match the original r1 site"
            );
            let state: serde_json::Value = serde_json::from_slice(&std::fs::read(path)?)?;
            Ok::<eew_protocol::Sha256Hex, Box<dyn std::error::Error>>(serde_json::from_value(
                state["registry_identity"].clone(),
            )?)
        };
        let registry_a = registry_identity("registry-a.json")?;
        let registry_b = registry_identity("registry-b.json")?;
        assert_ne!(registry_a, registry_b);
        // The retained publication predates registry markers. The in-memory
        // controls add only the newly persisted marker to the original cut.
        let with_registry = |registry| {
            let mut backend = update.clone();
            let mut products = backend.products.to_vec();
            let policy = products
                .iter_mut()
                .find(|product| product.product_id.as_str() == current::PRODUCT_ID)
                .ok_or("retained current site policy")?;
            policy
                .lineage
                .retain(|reference| reference.id.as_str() != current::WATCH_REGISTRY_LINEAGE);
            policy.lineage.push(eew_protocol::LineageReference {
                kind: eew_protocol::LineageKind::Configuration,
                id: OpaqueId::new("registry marker", current::WATCH_REGISTRY_LINEAGE)?,
                sha256: Some(registry),
            });
            policy.validate()?;
            backend.products = products.into();
            Ok::<_, Box<dyn std::error::Error>>(backend)
        };
        let preference = root.path().join("watch-site.json");
        crate::setup::save_preference(
            &preference,
            &serde_json::json!({
                "registry": registry_a,
                "site": &site,
                "revision": revised_view.site_revision,
                "snapshot": eew_protocol::Sha256Hex::from_content_hash(revised_view.site_snapshot_sha256),
                "profile": &revised_view.profile_id,
                "policy": eew_protocol::Sha256Hex::from_content_hash(revised_view.policy_sha256),
            }),
        )?;
        let (ctx, mut console, now, wall) = watch_card_fixture(
            root.path(),
            with_registry(registry_a)?,
            None,
            Duration::ZERO,
            true,
        );
        console.site_ui = crate::site_ui::State::with_watch_preference(Some(preference));
        console.reconcile_workspace();
        console
            .site_ui
            .reconcile(&console.projected, &console.backend);
        assert!(console.site_ui.selected_site_id().is_none());
        assert_eq!(
            console
                .site_ui
                .watch_site_id(&console.projected, &console.backend),
            Some(&site)
        );
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800., 560.))),
            ..Default::default()
        };
        let mut button = None;
        for _ in 0..2 {
            let output = ctx.run(input.clone(), |ctx| console.watch_card_at(ctx, now, wall));
            if let Some(tree) = output.platform_output.accesskit_update {
                button = tree
                    .nodes
                    .iter()
                    .find_map(|(id, node)| {
                        (node.label() == Some("Inspect original motion field")).then_some(*id)
                    })
                    .or(button);
            }
        }
        input.events.push(egui::Event::AccessKitActionRequest(
            accesskit::ActionRequest {
                action: accesskit::Action::Click,
                target: button.ok_or("Watch motion inspection button")?,
                data: None,
            },
        ));
        let _frame = ctx.run(input, |ctx| console.watch_card_at(ctx, now, wall));
        assert!(console.view == View::Map && console.inspector_visible);
        assert!(!console.operator.details && console.field_pinned.is_none());
        let selection = console
            .selected_field
            .clone()
            .ok_or("Watch map inspection")?;
        let Some(field_ui::NativeField::Direct(grid)) = selection.resolve(&console.projected)
        else {
            return Err("expected the admitted original motion field".into());
        };
        assert_eq!(grid.revision, parent.revision.get());
        let manual_field = field_ui::Selection::product(grid.product_id.clone());
        let cell = grid.config.grid.cell_center(0, 0)?;
        console.field_pinned = Some(cell);
        let _frame = ctx.run(egui::RawInput::default(), |ctx| {
            console.refresh_watch_field(ctx, now, wall);
        });
        assert_eq!(console.selected_field.as_ref(), Some(&selection));
        assert_eq!(console.field_pinned, Some(cell));

        // Keep the other bindings fixed so the different registry alone can
        // withhold an already opened Watch field.
        let replacement = with_registry(registry_b)?;
        let projection_b = Projected::from_envelopes(&replacement.products);
        assert!(selection.has_current_watch_binding(&projection_b));
        let original_backend =
            std::mem::replace(&mut console.backend, std::sync::Arc::new(replacement));
        let original_projection = std::mem::replace(&mut console.projected, projection_b);
        assert!(
            console
                .site_ui
                .watch_site_id(&console.projected, &console.backend)
                .is_none()
        );
        let _frame = ctx.run(egui::RawInput::default(), |ctx| {
            let alert = console.alert_state(ctx, now, wall);
            assert_eq!(alert.title, "Alert status unavailable");
            assert_eq!(
                alert.detail,
                "Select the location this alert service is monitoring."
            );
            console.refresh_watch_field(ctx, now, wall);
        });
        assert!(console.field_pinned.is_none());
        assert!(
            console
                .selected_field
                .as_ref()
                .is_some_and(|field| field.resolve(&console.projected).is_none())
        );
        assert!(manual_field.resolve(&console.projected).is_some());
        console.backend = original_backend;
        console.projected = original_projection;
        console.selected_field = Some(selection.clone());

        let only_science = update
            .products
            .iter()
            .filter(|e| e.product_id.as_str() != current::PRODUCT_ID)
            .cloned()
            .collect::<Vec<_>>();
        assert!(
            selection
                .resolve(&Projected::from_envelopes(&only_science))
                .is_none()
        );
        let mut next_cut = update.products.to_vec();
        let decision = next_cut
            .iter_mut()
            .find(|e| e.product_id.as_str() == current::PRODUCT_ID)
            .ok_or("watch decision product")?;
        decision.payload["status"]["cut_sha256"] =
            serde_json::to_value(eew_domain::ContentHash::from_bytes([0xa5; 32]))?;
        let next_cut = Projected::from_envelopes(&next_cut);
        assert!(next_cut.current_site_decision().is_some());
        assert!(selection.resolve(&next_cut).is_none());
        let wall = wall.ok_or("observed test wall clock")?;
        let silent_ns = i64::try_from(current::PUBLICATION_TIMEOUT.as_nanos())?;
        let silent_wall = ProtocolTimestamp::from_utc(eew_domain::UtcTimestamp::from_unix_nanos(
            wall.unix_nanos()
                .checked_add(silent_ns)
                .ok_or("wall clock overflow")?,
        )?);
        console.view = View::Watch;
        console.operator.watch_science = true;
        console.field_pinned = Some(cell);
        let _frame = ctx.run(egui::RawInput::default(), |ctx| {
            console.refresh_watch_field(ctx, now + current::PUBLICATION_TIMEOUT, Some(silent_wall));
        });
        assert!(console.field_pinned.is_none());
        assert!(
            console
                .selected_field
                .as_ref()
                .is_some_and(|field| field.resolve(&console.projected).is_none())
        );
        console.view = View::Map;
        let after_silence = crate::a11y::tree_of(|ui| console.inspector_panel(ui))
            .nodes
            .into_iter()
            .flat_map(|(_, node)| {
                [
                    node.label().map(str::to_owned),
                    node.value().map(str::to_owned),
                ]
            })
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            after_silence.contains("assessment is out of date"),
            "{after_silence}"
        );
        assert!(manual_field.resolve(&console.projected).is_some());
        for (backend, revision) in [
            (issue, initial.identity.revision),
            (update.clone(), revised.identity.revision),
        ] {
            let text = watch_card_text(root.path(), backend, Some(&site), Duration::ZERO);
            assert!(text.contains("Shaking alert."), "{text}");
            assert!(text.contains(&format!("Rev {revision}")), "{text}");
        }

        let (ctx, mut console, now, wall) = watch_card_fixture(
            root.path(),
            update.clone(),
            Some(&site),
            Duration::ZERO,
            false,
        );
        assert_eq!(
            console.setup_inputs(&ctx, now, wall).alert_readiness,
            AlertReadiness::Active
        );
        let wrong = OpaqueId::new("other site", "site.other")?;
        console
            .site_ui
            .select_for_capture(&console.projected, wrong.as_str(), "", false);
        // Clearing the selection on this original (unmarked) cut cannot bind the saved place.
        assert_eq!(
            console.setup_inputs(&ctx, now, wall).alert_readiness,
            AlertReadiness::Unavailable
        );
        console
            .site_ui
            .select_for_capture(&console.projected, site.as_str(), "", false);
        assert_eq!(
            console
                .setup_inputs(&ctx, now + current::PUBLICATION_TIMEOUT, wall)
                .alert_readiness,
            AlertReadiness::Unavailable
        );

        let current = update
            .latest_publication_monotonic
            .ok_or("published clock")?
            .nanos();
        let expiry = Duration::from_nanos(
            valid_until_monotonic
                .nanos()
                .checked_sub(current)
                .ok_or("update had already expired")?,
        );
        let elapsed = watch_card_text(root.path(), update.clone(), Some(&site), expiry);
        assert!(
            elapsed.contains("The last shaking assessment has expired."),
            "{elapsed}"
        );
        assert!(expiry > current::PUBLICATION_TIMEOUT);
        let stalled = watch_card_text(
            root.path(),
            update.clone(),
            Some(&site),
            current::PUBLICATION_TIMEOUT,
        );
        assert!(
            stalled.contains("Waiting for a current update from the alert service."),
            "{stalled}"
        );
        assert!(!stalled.contains("Shaking alert."), "{stalled}");
        let stalled_details = watch_card_readback(
            root.path(),
            update.clone(),
            Some(&site),
            current::PUBLICATION_TIMEOUT,
            true,
        );
        assert!(
            !stalled_details.contains("Selected site evidence"),
            "{stalled_details}"
        );
        let unselected = watch_card_text(root.path(), update.clone(), None, Duration::ZERO);
        assert!(
            unselected.contains("Select the location this alert service is monitoring"),
            "{unselected}"
        );
        let unselected_details =
            watch_card_readback(root.path(), update.clone(), None, Duration::ZERO, true);
        assert!(
            !unselected_details.contains("Selected site evidence"),
            "{unselected_details}"
        );
        let mut missing_parent = update.clone();
        missing_parent.products = update
            .products
            .iter()
            .filter(|product| product.product_id != parent.product_id)
            .cloned()
            .collect::<Vec<_>>()
            .into();
        let unbound = watch_card_text(root.path(), missing_parent, Some(&site), Duration::ZERO);
        assert!(
            unbound.contains("ShakeMon could not verify the latest alert data."),
            "{unbound}"
        );
        let mut changed_parent = update.clone();
        let mut products = update.products.to_vec();
        let wrong_grid = products
            .iter_mut()
            .find(|product| product.product_id == parent.product_id)
            .ok_or("direct motion product")?;
        let first_value = wrong_grid.payload["cells"]
            .as_array_mut()
            .and_then(|cells| {
                cells.iter_mut().find_map(|cell| {
                    cell["value_si"]
                        .as_f64()
                        .map(|value| (&mut cell["value_si"], value))
                })
            })
            .ok_or("published direct motion cell")?;
        *first_value.0 = serde_json::json!(first_value.1 * 1.01);
        changed_parent.products = products.into();
        let altered = watch_card_text(root.path(), changed_parent, Some(&site), Duration::ZERO);
        assert!(
            altered.contains("ShakeMon could not verify the latest alert data."),
            "{altered}"
        );

        let mut changed_site = update.clone();
        let mut products = update.products.to_vec();
        let target = products
            .iter_mut()
            .find(|product| {
                product.payload_schema_version == eew_protocol::MONITORED_SITE_STATE_SCHEMA
            })
            .ok_or("site snapshot product")?;
        target.revision = target.revision.next().ok_or("site revision")?;
        target.payload["revision"] = serde_json::json!(target.revision);
        changed_site.products = products.into();
        let rerouted = watch_card_text(root.path(), changed_site, Some(&site), Duration::ZERO);
        assert!(
            rerouted.contains("ShakeMon could not verify the latest alert data."),
            "{rerouted}"
        );

        let mut clock_unknown = update.clone();
        clock_unknown.latest_publication_monotonic = None;
        let missing_clock =
            watch_card_text(root.path(), clock_unknown, Some(&site), Duration::ZERO);
        assert!(
            missing_clock.contains("ShakeMon could not verify the alert timing."),
            "{missing_clock}"
        );

        // The recovery snapshot retains the original active envelope. Its
        // storage qualification must withhold the card before the next poll.
        let mut recovery = update.clone();
        recovery.qualification = Some(eew_backend::site::STORAGE_RECOVERY_QUALIFICATION.to_owned());
        let uncertain = watch_card_text(root.path(), recovery, Some(&site), Duration::ZERO);
        assert!(
            uncertain.contains("ShakeMon could not verify the saved monitoring location."),
            "{uncertain}"
        );

        let mut disconnected = update;
        disconnected.connection = Connection::Disconnected {
            since: disconnected.publication_received_at,
        };
        let offline = watch_card_text(root.path(), disconnected, Some(&site), Duration::ZERO);
        assert!(
            offline.contains("Waiting to connect to the ShakeMon service."),
            "{offline}"
        );
        for unavailable in [
            &elapsed,
            &unselected,
            &unbound,
            &altered,
            &rerouted,
            &missing_clock,
            &uncertain,
            &offline,
        ] {
            assert!(!unavailable.contains("Shaking alert."), "{unavailable}");
        }

        let mut original = None;
        for name in ["terminal", "reconnected"] {
            let backend = load(name)?;
            let projected = Projected::from_envelopes(&backend.products);
            let view = projected
                .current_site_decision()
                .ok_or("bound terminal decision")?;
            let CurrentSiteDecisionStatus::Terminal { record, .. } = &view.status else {
                return Err("expected a producer-authored terminal record".into());
            };
            assert_eq!(record.identity.decision_id, revised.identity.decision_id);
            assert!(record.identity.revision > revised.identity.revision);
            if let Some(earlier) = &original {
                assert_eq!(record, earlier);
            }
            original = Some(record.clone());
            let card = watch_card_readback(root.path(), backend, Some(&site), Duration::ZERO, true);
            let state = format!("Last shaking alert · {:?}", record.state);
            assert!(card.contains(&state), "{card}");
            assert!(!card.contains("Shaking alert."), "{card}");
            assert!(!card.contains("Inspect original motion field"), "{card}");
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires an original authored below-threshold regional monitor snapshot and writer clock"]
    fn watch_card_exposes_only_a_bound_current_below_threshold_cut()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let fixture = std::path::PathBuf::from(std::env::var("EEW_WATCH_LIVE_QUIET_SITE_INPUT")?);
        let backend = retained_live_site_cut(&fixture)?;
        let projected = Projected::from_envelopes(&backend.products);
        let view = projected.current_site_decision().ok_or("bound quiet cut")?;
        let CurrentSiteDecisionStatus::EvaluatedBelowThreshold {
            parent,
            score,
            issue_score,
            valid_until_monotonic,
            ..
        } = &view.status
        else {
            return Err("expected a scored below-threshold cut".into());
        };
        let site = Some(&view.site_id);
        let text = watch_card_text(root.path(), backend.clone(), site, Duration::ZERO);
        assert!(text.contains("No shaking alert"), "{text}");
        assert!(
            text.contains("Recent measurements near you are below the alert level."),
            "{text}"
        );
        let details = watch_card_readback(root.path(), backend.clone(), site, Duration::ZERO, true);
        let (_, measure) =
            field_ui::Selection::from_watch(&projected, parent).ok_or("original motion measure")?;
        assert!(
            details.contains(&format!("Evaluated site {}", measure.label())),
            "{details}"
        );
        assert!(
            details.contains(&format!("{score:.6e} {}", measure.units())),
            "{details}"
        );
        assert!(
            details.contains(&format!("{issue_score:.6e} {}", measure.units())),
            "{details}"
        );
        let silent = watch_card_text(
            root.path(),
            backend.clone(),
            site,
            current::PUBLICATION_TIMEOUT,
        );
        assert!(
            silent.contains("Waiting for a current update from the alert service."),
            "{silent}"
        );
        assert!(!silent.contains("No shaking alert"), "{silent}");
        assert!(!text.contains("Shaking alert."), "{text}");
        let expiry = Duration::from_nanos(
            valid_until_monotonic
                .nanos()
                .checked_sub(
                    backend
                        .latest_publication_monotonic
                        .ok_or("writer clock")?
                        .nanos(),
                )
                .ok_or("quiet cut had expired before publication")?,
        );
        let expired = watch_card_text(root.path(), backend.clone(), site, expiry);
        assert!(
            expired.contains("The last shaking assessment has expired."),
            "{expired}"
        );
        let unselected = watch_card_text(root.path(), backend.clone(), None, Duration::ZERO);
        assert!(
            unselected.contains("Select the location this alert service is monitoring"),
            "{unselected}"
        );
        let mut missing_parent = backend.clone();
        missing_parent.products = backend
            .products
            .iter()
            .filter(|product| product.product_id != parent.product_id)
            .cloned()
            .collect::<Vec<_>>()
            .into();
        let unbound = watch_card_text(root.path(), missing_parent, site, Duration::ZERO);
        assert!(
            unbound.contains("ShakeMon could not verify the latest alert data."),
            "{unbound}"
        );
        for unavailable in [&expired, &unselected, &unbound] {
            assert!(!unavailable.contains("No shaking alert"), "{unavailable}");
        }
        Ok(())
    }
}
