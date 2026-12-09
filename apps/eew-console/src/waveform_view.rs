//! The waveform surface: stacked component traces on one shared time axis.
//!
//! A serious instrument display rather than a decorative sparkline. What that
//! means concretely is that five things are always visible and never inferred:
//! which channel a trace is, what its values are in, where it has no data, and
//! where the replay cursor and station-product evidence times are. A trace
//! missing any of those is a picture a reader has to guess at.
//!
//! Everything drawn here came from a backend viewport. The console does not
//! resample, interpolate across a gap, or convert units — it draws what it was
//! sent, at the resolution it asked for, and says what that was. Candidate and
//! pick marks are placed only on exact current-schema contributing-source identities;
//! no station, suffix, component, or display-order inference is permitted.

use std::collections::{BTreeMap, BTreeSet};

use eew_backend::{Reduction, WaveformViewport};
use eew_products::{
    detection::{DETECTION_CANDIDATE_SCHEMA, DetectionCandidate, ThresholdBasis},
    phase_pick::{OnsetUncertainty, PhaseFamily, PhasePick, PickState},
};
use eew_viz::{
    layout::Rect,
    raster::{Command, Point, Scene},
    tokens::{map, neutral, status},
};

use crate::{
    client::BackendView,
    projection::StationProduct,
    theme::{self, paint},
};
use eew_viz::layout::rhythm;
use egui::{FontFamily, FontId, RichText};

pub(crate) mod live;

#[derive(Clone, Copy)]
pub(super) enum TimeScope {
    Replay(Option<i64>),
    Live,
}

impl TimeScope {
    const fn replay_cursor(self) -> Option<i64> {
        match self {
            Self::Replay(cursor) => cursor,
            Self::Live => None,
        }
    }

    fn status(self, markers: &MarkerProjection, traces: &[Trace<'_>]) -> String {
        match self {
            Self::Replay(cursor) => marker_status_text(markers, traces, cursor),
            Self::Live => {
                "Original sample UTC. Station markers are unavailable in live waveforms.".to_owned()
            }
        }
    }
}

/// Height of one component's trace lane.
const LANE_H: f32 = 96.0;
/// Gap between lanes.
const LANE_GAP: f32 = 8.0;
/// Width reserved at the left for the channel label and units.
const LABEL_W: f32 = 196.0;

/// Converts a viewport dimension into a whole pixel count.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to [1, 16384] before conversion"
)]
fn pixels(value: f32) -> u32 {
    if value.is_nan() {
        return 1;
    }
    value.clamp(1.0, 16_384.0) as u32
}

/// One lane's worth of geometry.
struct Lane {
    top: f32,
    height: f32,
}

impl Lane {
    /// The y for a value, given the extremes this lane is scaled to.
    ///
    /// Each lane scales to its own extremes rather than to a shared one. Three
    /// components of one instrument differ by orders of magnitude on a
    /// horizontal-vs-vertical split, and a shared scale would flatten two of
    /// them into a line. The scale is per-lane and the lane says so.
    fn y_for(&self, value: f64, minimum: f64, maximum: f64) -> f32 {
        let span = (maximum - minimum).abs();
        if !span.is_finite() || span <= f64::EPSILON {
            // A constant trace draws down the middle rather than at an edge:
            // a flat line at the top would read as a saturated one.
            return self.top + self.height * 0.5;
        }
        let fraction = ((value - minimum) / span).clamp(0.0, 1.0);
        // Inverted: larger values draw higher, as every seismogram does.
        self.top + self.height * (1.0 - as_f32(fraction))
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a fraction in [0, 1] converts without meaningful loss"
)]
fn as_f32(value: f64) -> f32 {
    value as f32
}

/// What one trace is drawn from.
pub struct Trace<'a> {
    /// The channel, as the backend named it.
    pub canonical_source: &'a str,
    pub viewport: &'a WaveformViewport,
}

/// Why a current station product could not be placed on an exact waveform
/// lane.
///
/// These are presentation refusals, not scientific failures. The product
/// remains inspectable in Products and Stations; the waveform view simply
/// declines to invent the missing join.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MarkerNotice {
    /// Candidate schema 1 did not retain exact contributing channels.
    ExactSourcesUnavailable { candidate_id: String },
    /// A pick names no candidate in the current client state.
    PickCandidateUnavailable {
        pick_id: String,
        candidate_id: String,
    },
    /// More than one current candidate has the identity named by a pick.
    PickCandidateAmbiguous {
        pick_id: String,
        candidate_id: String,
        candidate_count: usize,
    },
}

/// What one exact waveform-lane marker means.
#[derive(Clone, Debug, PartialEq)]
pub enum MarkerKind {
    /// A detector's retained first threshold crossing.
    Detection {
        threshold_basis: Option<ThresholdBasis>,
    },
    /// A station-local pick onset, never an event association.
    Pick {
        family: PhaseFamily,
        state: PickState,
        uncertainty: OnsetUncertainty,
        threshold_basis: Option<ThresholdBasis>,
    },
}

/// One station product projected onto one explicitly contributing channel.
#[derive(Clone, Debug, PartialEq)]
pub struct WaveformMarker {
    /// Exact canonical source copied from the current candidate schema.
    pub canonical_source: String,
    /// Retained evidence time: first crossing or pick onset.
    pub evidence_unix_nanos: i64,
    /// Envelope creation time: when the product became publishable. A replay
    /// cursor before this instant cannot display the marker even when a stale
    /// client snapshot still contains it.
    pub available_unix_nanos: i64,
    /// Stable protocol product identity, distinct from payload observation
    /// identity and used when counting current products.
    pub product_id: String,
    /// Stable station-candidate identity used for the only permitted join.
    pub candidate_id: String,
    /// Candidate or pick identity shown by the textual equivalent.
    pub record_id: String,
    /// Whether the source payload says it is experimental.
    pub experimental: bool,
    pub kind: MarkerKind,
}

impl WaveformMarker {
    fn rank(&self) -> u8 {
        match self.kind {
            MarkerKind::Detection { .. } => 0,
            MarkerKind::Pick { .. } => 1,
        }
    }

    fn threshold_basis(&self) -> Option<ThresholdBasis> {
        match self.kind {
            MarkerKind::Detection { threshold_basis }
            | MarkerKind::Pick {
                threshold_basis, ..
            } => threshold_basis,
        }
    }
}

/// Exact markers plus every join the console refused to guess.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MarkerProjection {
    markers: Vec<WaveformMarker>,
    notices: Vec<MarkerNotice>,
}

impl MarkerProjection {
    /// Current products whose lane join was withheld.
    #[must_use]
    pub fn notices(&self) -> &[MarkerNotice] {
        &self.notices
    }

    /// Exact markers visible on one trace at one replay cursor.
    #[must_use]
    pub fn visible_for<'a>(
        &'a self,
        trace: &Trace<'_>,
        cursor_unix_nanos: Option<i64>,
    ) -> Vec<&'a WaveformMarker> {
        let Some(cursor) = cursor_unix_nanos else {
            return Vec::new();
        };
        self.markers
            .iter()
            .filter(|marker| marker_is_on_trace(marker, trace))
            .filter(|marker| marker.available_unix_nanos <= cursor)
            .collect()
    }
}

/// The backend's current archive data time on the waveform's UTC axis.
pub(crate) fn replay_cursor(backend: &BackendView, replay_clock_stale: bool) -> Option<i64> {
    let clock = backend.clock?;
    if replay_clock_stale
        || !backend.connection.is_current()
        || backend.mode != Some(eew_protocol::BackendMode::ArchiveReplay)
        || clock.state == eew_protocol::ClockRunState::Stalled
    {
        return None;
    }
    clock.data_time_utc.map(|time| time.utc().unix_nanos())
}

/// Projects current detections and picks onto exact current-schema contributor
/// identities.
///
/// No fallback uses `canonical_source`, component suffixes, station identity,
/// or arrival order. A pick must name exactly one current candidate, and that
/// candidate must carry the current schema's exact contributor list.
#[must_use]
pub fn project_markers(
    detections: &[StationProduct<DetectionCandidate>],
    picks: &[StationProduct<PhasePick>],
) -> MarkerProjection {
    let mut projection = MarkerProjection::default();
    let mut candidates: BTreeMap<&str, Vec<&StationProduct<DetectionCandidate>>> = BTreeMap::new();

    for detection in detections {
        let candidate = &detection.payload;
        candidates
            .entry(candidate.candidate_id.as_str())
            .or_default()
            .push(detection);

        let Some(sources) = exact_sources(candidate) else {
            projection
                .notices
                .push(MarkerNotice::ExactSourcesUnavailable {
                    candidate_id: candidate.candidate_id.clone(),
                });
            continue;
        };
        for source in sources {
            projection.markers.push(WaveformMarker {
                canonical_source: source.to_owned(),
                evidence_unix_nanos: candidate.first_crossing_utc.unix_nanos(),
                available_unix_nanos: detection.created_utc.utc().unix_nanos(),
                product_id: detection.product_id.as_str().to_owned(),
                candidate_id: candidate.candidate_id.clone(),
                record_id: candidate.candidate_id.clone(),
                experimental: candidate.experimental,
                kind: MarkerKind::Detection {
                    threshold_basis: candidate.detector.threshold_basis,
                },
            });
        }
    }

    for product in picks {
        let pick = &product.payload;
        let Some(matching) = candidates.get(pick.candidate_id.as_str()) else {
            projection
                .notices
                .push(MarkerNotice::PickCandidateUnavailable {
                    pick_id: pick.pick_id.clone(),
                    candidate_id: pick.candidate_id.clone(),
                });
            continue;
        };
        let [candidate] = matching.as_slice() else {
            projection
                .notices
                .push(MarkerNotice::PickCandidateAmbiguous {
                    pick_id: pick.pick_id.clone(),
                    candidate_id: pick.candidate_id.clone(),
                    candidate_count: matching.len(),
                });
            continue;
        };
        let Some(sources) = exact_sources(&candidate.payload) else {
            projection
                .notices
                .push(MarkerNotice::ExactSourcesUnavailable {
                    candidate_id: pick.candidate_id.clone(),
                });
            continue;
        };
        for source in sources {
            projection.markers.push(WaveformMarker {
                canonical_source: source.to_owned(),
                evidence_unix_nanos: pick.onset_utc.unix_nanos(),
                available_unix_nanos: product.created_utc.utc().unix_nanos(),
                product_id: product.product_id.as_str().to_owned(),
                candidate_id: pick.candidate_id.clone(),
                record_id: pick.pick_id.clone(),
                experimental: pick.experimental,
                kind: MarkerKind::Pick {
                    family: pick.family,
                    state: pick.state,
                    uncertainty: pick.uncertainty,
                    threshold_basis: pick.picker.threshold_basis,
                },
            });
        }
    }

    projection.markers.sort_by(|left, right| {
        (
            &left.canonical_source,
            left.evidence_unix_nanos,
            left.rank(),
            &left.product_id,
            &left.record_id,
        )
            .cmp(&(
                &right.canonical_source,
                right.evidence_unix_nanos,
                right.rank(),
                &right.product_id,
                &right.record_id,
            ))
    });
    projection
        .notices
        .sort_by(|left, right| notice_key(left).cmp(&notice_key(right)));
    projection
}

fn exact_sources(candidate: &DetectionCandidate) -> Option<BTreeSet<&str>> {
    (candidate.schema_version == DETECTION_CANDIDATE_SCHEMA
        && !candidate.stream.contributing_sources.is_empty())
    .then(|| {
        candidate
            .stream
            .contributing_sources
            .iter()
            .map(String::as_str)
            .collect()
    })
}

fn notice_key(notice: &MarkerNotice) -> (&str, &str, usize) {
    match notice {
        MarkerNotice::ExactSourcesUnavailable { candidate_id } => {
            (candidate_id.as_str(), "exact", 0)
        }
        MarkerNotice::PickCandidateUnavailable {
            pick_id,
            candidate_id,
        } => (candidate_id.as_str(), pick_id.as_str(), 0),
        MarkerNotice::PickCandidateAmbiguous {
            pick_id,
            candidate_id,
            candidate_count,
        } => (candidate_id.as_str(), pick_id.as_str(), *candidate_count),
    }
}

/// Visible explanation of the marker grammar and current replay scope.
#[must_use]
pub fn marker_status_text(
    projection: &MarkerProjection,
    traces: &[Trace<'_>],
    cursor_unix_nanos: Option<i64>,
) -> String {
    let Some(cursor) = cursor_unix_nanos else {
        return "Replay data time unavailable. Waveform cursor and station markers are withheld. Station observations. No event association. No warning capability.".to_owned();
    };
    let mut lane_marks = 0_usize;
    let mut future_marks = 0_usize;
    let mut records = BTreeSet::new();
    let mut bases = BTreeSet::new();
    let mut all_experimental = true;

    for trace in traces {
        for marker in projection
            .markers
            .iter()
            .filter(|marker| marker_is_on_trace(marker, trace))
        {
            if marker.available_unix_nanos > cursor {
                future_marks += 1;
                continue;
            }
            lane_marks += 1;
            records.insert(marker.product_id.as_str());
            bases.insert(threshold_basis_label(marker.threshold_basis()));
            all_experimental &= marker.experimental;
        }
    }

    let mut status = format!("Replay data time {}. ", utc_label(cursor));
    if lane_marks == 0 {
        status.push_str(
            "No exact station marker is available in these lanes at this replay position.",
        );
    } else {
        status.push_str(&format!(
            "{lane_marks} exact lane mark(s) from {} current station product(s).",
            records.len()
        ));
    }
    if future_marks > 0 {
        status.push_str(&format!(
            " {future_marks} lane mark(s) withheld until their backend publication time."
        ));
    }
    if !projection.notices.is_empty() {
        status.push_str(&format!(
            " {} current product mapping(s) withheld because an exact contributor/candidate join is unavailable or ambiguous.",
            projection.notices.len()
        ));
    }
    if !bases.is_empty() {
        status.push_str(" Threshold basis: ");
        status.push_str(&bases.into_iter().collect::<Vec<_>>().join(", "));
        status.push('.');
    }
    if lane_marks > 0 && all_experimental {
        status.push_str(" Experimental station observations.");
    } else {
        status.push_str(" Station observations.");
    }
    status.push_str(
        " No event association. No warning capability. Dashed line = detector first crossing; P triangle, S diamond, or indeterminate bar = pick onset; bracket = numeric onset uncertainty. Exact contributing-source match only.",
    );
    status
}

/// Complete textual equivalent of one waveform lane and its currently visible
/// markers.
#[must_use]
pub fn lane_accessible_label(
    trace: &Trace<'_>,
    projection: &MarkerProjection,
    cursor_unix_nanos: Option<i64>,
) -> String {
    let mut label = trace_description(trace);
    let visible = projection.visible_for(trace, cursor_unix_nanos);
    if cursor_unix_nanos.is_none() {
        label.push_str(" Replay data time unavailable. Station markers are withheld.");
    } else if visible.is_empty() {
        label.push_str(
            " No exact detection or phase-pick marker is visible at this replay position.",
        );
    }
    for marker in visible {
        label.push(' ');
        match marker.kind {
            MarkerKind::Detection { threshold_basis } => {
                label.push_str(&format!(
                    "Detection product {}; candidate {}; first crossing {}; available {}; threshold basis {}.",
                    marker.product_id,
                    marker.record_id,
                    utc_label(marker.evidence_unix_nanos),
                    utc_label(marker.available_unix_nanos),
                    threshold_basis_label(threshold_basis)
                ));
            }
            MarkerKind::Pick {
                family,
                state,
                uncertainty,
                threshold_basis,
            } => {
                label.push_str(&format!(
                    "{} {} pick product {}; pick {}; candidate {}; onset {}; uncertainty {}; available {}; threshold basis {}.",
                    pick_state_label(state),
                    phase_label(family),
                    marker.product_id,
                    marker.record_id,
                    marker.candidate_id,
                    utc_label(marker.evidence_unix_nanos),
                    uncertainty_label(uncertainty),
                    utc_label(marker.available_unix_nanos),
                    threshold_basis_label(threshold_basis)
                ));
            }
        }
    }
    label.push_str(" Station observations; no event association; no warning capability.");
    label
}

fn amplitude_range(v: &WaveformViewport) -> String {
    let (min, max) = extremes(v);
    if !min.is_finite() || !max.is_finite() {
        return "Amplitude unavailable".into();
    }
    format!(
        "{} – {} {}",
        crate::station_array::amplitude(min),
        crate::station_array::amplitude(max),
        v.units.as_deref().unwrap_or("unknown units")
    )
}
fn trace_description(trace: &Trace<'_>) -> String {
    let values = values_label(trace.viewport);
    let reduction = match trace.viewport.reduction {
        Reduction::ExactSamples => "exact samples",
        Reduction::MinMaxEnvelope => "min/max envelope",
    };
    let settling = trace
        .viewport
        .display_filter
        .as_ref()
        .map_or(String::new(), |applied| {
            format!(
                " The display filter changes only this drawing and is still settling in {} span(s).",
                applied.warmup_spans.len()
            )
        });
    format!(
        "Waveform {}. {values}; {reduction}; {} gap(s). Amplitude {}.{settling}",
        trace.canonical_source,
        trace.viewport.gaps.len(),
        amplitude_range(trace.viewport)
    )
}

/// Whether a held viewport was drawn through the filter now requested.
pub(crate) fn matches_display_filter(
    viewport: &WaveformViewport,
    wanted: Option<eew_protocol::WaveformDisplayFilter>,
) -> bool {
    viewport
        .display_filter
        .as_ref()
        .map(|applied| requested_as(applied.filter))
        == wanted
}

/// The request that names a filter the backend reports it applied.
const fn requested_as(filter: eew_backend::DisplayFilter) -> eew_protocol::WaveformDisplayFilter {
    match filter {
        eew_backend::DisplayFilter::BandPass2To5Hz => {
            eew_protocol::WaveformDisplayFilter::BandPass2To5Hz
        }
        eew_backend::DisplayFilter::ShortLongRatio2To5Hz => {
            eew_protocol::WaveformDisplayFilter::ShortLongRatio2To5Hz
        }
    }
}

/// Name of a registered display filter, as labels show it.
pub(crate) const fn display_filter_name(filter: eew_backend::DisplayFilter) -> &'static str {
    match filter {
        eew_backend::DisplayFilter::BandPass2To5Hz => "2\u{2013}5 Hz display filter",
        eew_backend::DisplayFilter::ShortLongRatio2To5Hz => {
            "2\u{2013}5 Hz short/long \u{b7} log scale"
        }
    }
}

/// A ratio lane's lowest drawn ratio. Lower values, including the zeros of a
/// band-pass warm-up, rest on the lane's floor.
const RATIO_SCALE_FLOOR: f64 = 0.5;

/// A ratio lane reaches at least this ratio, so steady background near one is
/// not stretched across the lane as if it were an arrival.
const RATIO_SCALE_CEILING: f64 = 20.0;

fn draws_ratio(viewport: &WaveformViewport) -> bool {
    viewport
        .display_filter
        .as_ref()
        .is_some_and(|applied| applied.filter.is_ratio())
}

/// Whether a viewport was drawn from raw counts: the counts themselves, their
/// display band-pass, or that band-pass's short/long ratio, whose values carry
/// ratio units instead.
pub(crate) fn drawn_from_counts(viewport: &WaveformViewport) -> bool {
    let units = if draws_ratio(viewport) {
        eew_backend::RATIO_UNITS
    } else {
        "counts"
    };
    viewport.representation == eew_backend::Representation::RawCounts
        && viewport.units.as_deref() == Some(units)
}

/// The value a lane positions. A short/long ratio is drawn by its base-10
/// logarithm, so background near one and an arrival thousands of times larger
/// share a lane; every other value is drawn as sent.
pub(crate) fn drawn_value(viewport: &WaveformViewport, value: f64) -> f64 {
    if draws_ratio(viewport) {
        value.max(RATIO_SCALE_FLOOR).log10()
    } else {
        value
    }
}

/// The drawn range a lane scales to, from the extremes of what was sent.
pub(crate) fn drawn_range(viewport: &WaveformViewport, (low, high): (f64, f64)) -> (f64, f64) {
    if draws_ratio(viewport) {
        (
            RATIO_SCALE_FLOOR.log10(),
            high.max(RATIO_SCALE_CEILING).log10(),
        )
    } else {
        (low, high)
    }
}

/// What a viewport's values are: its units, and the display filter the
/// backend says it applied. Taken from the viewport, never from the current
/// switch, so a trace drawn before the switch changed keeps its own label.
pub(crate) fn values_label(viewport: &WaveformViewport) -> String {
    let units = viewport.units.as_deref().unwrap_or("unknown units");
    match &viewport.display_filter {
        Some(applied) => format!("{units} \u{b7} {}", display_filter_name(applied.filter)),
        None => units.to_owned(),
    }
}

/// How the requested traces are drawn, for a view's caption.
pub(crate) const fn drawn_counts(
    filter: Option<eew_protocol::WaveformDisplayFilter>,
) -> &'static str {
    match filter {
        None => "raw counts",
        Some(eew_protocol::WaveformDisplayFilter::BandPass2To5Hz) => {
            "counts through the 2\u{2013}5 Hz display filter"
        }
        Some(eew_protocol::WaveformDisplayFilter::ShortLongRatio2To5Hz) => {
            "ratio of short to long 2\u{2013}5 Hz averages"
        }
    }
}

/// Translucent tint for spans where the display filter is still settling.
pub(crate) fn settling_fill() -> egui::Color32 {
    paint(status::INFO).linear_multiply(SETTLING_ALPHA)
}

const SETTLING_ALPHA: f32 = 0.14;

/// The console-wide choice of how station traces are drawn: the original
/// counts, the registered causal 2–5 Hz band-pass, or the ratio of its short
/// to its long average. Detection, motion and alerts never read it.
pub(crate) fn display_filter_choice(
    ui: &mut egui::Ui,
    filter: &mut Option<eew_protocol::WaveformDisplayFilter>,
) {
    const SETTLING: &str = "The filter restarts after every gap; tinted spans are still settling.";
    let choices = [
        (
            None,
            "Raw",
            "Draw station traces as the original counts.".to_owned(),
            "Raw counts",
        ),
        (
            Some(eew_protocol::WaveformDisplayFilter::BandPass2To5Hz),
            "2\u{2013}5 Hz",
            format!(
                "Draw station traces through a causal 2\u{2013}5 Hz Butterworth band-pass. \
                 Display only: detection, motion and alerts use the original samples. {SETTLING}"
            ),
            "2 to 5 hertz display filter",
        ),
        (
            Some(eew_protocol::WaveformDisplayFilter::ShortLongRatio2To5Hz),
            "Ratio",
            format!(
                "Draw the ratio of a 0.5 s to a 200 s average of the 2\u{2013}5 Hz band-pass \
                 magnitude, the ratio GlobalQuake 0.11.0's station detector tests. The long \
                 average holds while the ratio is 4 or more. Display only: ShakeMon's detector \
                 does not use this ratio. {SETTLING} Settling takes 201 s."
            ),
            "Short to long average ratio of the 2 to 5 hertz band",
        ),
    ];
    for (choice, text, hover, spoken) in choices {
        let selected = *filter == choice;
        let response = ui.selectable_label(selected, text).on_hover_text(hover);
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_label(if selected {
                format!("{spoken}, selected")
            } else {
                spoken.to_owned()
            });
        });
        if response.clicked() {
            *filter = choice;
        }
    }
}

/// Registers one selectable, named widget per painted lane.
///
/// The trace itself is painter output and emits no accessibility node. Keeping
/// this interaction beside the marker projection makes the visible lane and
/// its textual equivalent consume the same exact mapping.
pub(super) fn interact_lanes(
    ui: &mut egui::Ui,
    available: egui::Rect,
    traces: &[Trace<'_>],
    projection: &MarkerProjection,
    scope: TimeScope,
    selected_channel: &mut Option<String>,
) -> Option<egui::Rect> {
    let status = scope.status(projection, traces);
    let canvas = ui.allocate_rect(available, egui::Sense::hover());
    canvas.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Label,
            true,
            format!("Waveform viewport. {status}"),
        )
    });
    let mut focused = None;
    for (index, trace) in traces.iter().enumerate() {
        let lane_rect = egui::Rect::from_min_size(
            egui::pos2(available.min.x, available.min.y + lane_top(index)),
            egui::vec2(available.width(), lane_height()),
        );
        let selected = selected_channel.as_deref() == Some(trace.canonical_source);
        let response = ui.interact(
            lane_rect,
            ui.id().with(("waveform-lane", trace.canonical_source)),
            egui::Sense::click(),
        );
        let accessible = match scope {
            TimeScope::Replay(cursor) => lane_accessible_label(trace, projection, cursor),
            TimeScope::Live => trace_description(trace),
        };
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                true,
                selected,
                accessible.clone(),
            )
        });
        if response.clicked() {
            response.request_focus();
            *selected_channel = Some(trace.canonical_source.to_owned());
        }
        if response.gained_focus() {
            response.scroll_to_me(None);
        }
        if response.has_focus() {
            focused = Some(lane_rect);
        }
    }
    focused
}

/// The complete waveform surface: a fixed provenance footer and one lane
/// viewport. Scientific samples, marker projection and per-lane scales are
/// unchanged; scrolling only changes which original channels are in view.
pub(super) fn show(
    ui: &mut egui::Ui,
    traces: &[Trace<'_>],
    markers: &MarkerProjection,
    scope: TimeScope,
    selected_channel: &mut Option<String>,
    reveal_selection: &mut bool,
    footer: Option<&str>,
) {
    if let Some(footer) = footer {
        egui::TopBottomPanel::bottom("waveform-provenance")
            .frame(egui::Frame::NONE.inner_margin(egui::Margin::same(6)))
            .show_inside(ui, |ui| {
                ui.label(
                    RichText::new(footer)
                        .size(theme::SMALL_PT)
                        .color(paint(neutral::TEXT_SECONDARY)),
                );
            });
    }
    let cursor = scope.replay_cursor();
    let caption = match scope {
        TimeScope::Replay(Some(time)) => {
            let visible = markers
                .markers
                .iter()
                .filter(|m| {
                    m.available_unix_nanos <= time
                        && traces.iter().any(|t| marker_is_on_trace(m, t))
                })
                .count();
            format!("Phase evidence · {visible} visible markers")
        }
        TimeScope::Replay(None) => "Phase evidence · data time unavailable".to_owned(),
        TimeScope::Live => "Phase evidence · live station".to_owned(),
    };
    ui.horizontal_wrapped(|ui| {
        egui::CollapsingHeader::new(caption)
            .id_salt("waveform phase evidence")
            .show(ui, |ui| {
                theme::note(ui, &scope.status(markers, traces));
            });
        if !markers.notices().is_empty() {
            ui.colored_label(
                paint(status::WARN),
                format!("{} marker notices", markers.notices().len()),
            );
        }
    });
    ui.add_space(rhythm::LABEL_GAP);
    let span = traces
        .iter()
        .map(|t| t.viewport.requested_start_unix_nanos)
        .min()
        .zip(
            traces
                .iter()
                .map(|t| t.viewport.requested_end_exclusive_unix_nanos)
                .max(),
        );
    if let Some((start, end)) = span.filter(|(a, b)| b > a) {
        let (rect, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 19.), egui::Sense::hover());
        let left = rect.left() + LABEL_W;
        let width = (rect.right() - left).max(1.);
        ui.painter().text(
            rect.left_center() + egui::vec2(6., 0.),
            egui::Align2::LEFT_CENTER,
            "Sample time · UTC",
            FontId::monospace(10.5),
            paint(neutral::TEXT_SECONDARY),
        );
        let mut right = left - 1.;
        for tick in crate::station_array::ticks(start, end) {
            let x = left + crate::station_array::fraction(tick, start, end) * width;
            let origin = x.clamp(left, (rect.right() - 58.).max(left));
            if origin < right {
                continue;
            }
            ui.painter().text(
                egui::pos2(origin, rect.center().y),
                egui::Align2::LEFT_CENTER,
                crate::station_array::time_label(tick),
                FontId::monospace(10.),
                paint(neutral::TEXT_SECONDARY),
            );
            right = origin + 58.;
        }
    }
    let selection_key = ui.id().with("waveform-visible-selection");
    let previous = ui.data_mut(|data| data.get_temp::<String>(selection_key));
    egui::ScrollArea::vertical()
        .id_salt("waveform-lanes")
        .animated(false)
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, viewport| {
            let available = egui::Rect::from_min_size(
                ui.available_rect_before_wrap().min,
                egui::vec2(
                    ui.available_width(),
                    required_height(traces.len()).max(viewport.height()),
                ),
            );
            let plot = Rect::new(
                available.min.x,
                available.min.y,
                available.width(),
                available.height(),
            );
            let focused_lane =
                interact_lanes(ui, available, traces, markers, scope, selected_channel);
            if (*reveal_selection || previous.as_deref() != selected_channel.as_deref())
                && let Some(index) = traces
                    .iter()
                    .position(|trace| Some(trace.canonical_source) == selected_channel.as_deref())
            {
                ui.scroll_to_rect(
                    egui::Rect::from_min_size(
                        available.min + egui::vec2(0.0, lane_top(index)),
                        egui::vec2(available.width(), lane_height()),
                    ),
                    None,
                );
                // Explicit Open-waveform intent survives incomplete viewport
                // delivery, and can reveal the same channel after manual scroll.
                *reveal_selection = false;
            }
            let scene = build(traces, markers, plot, cursor, selected_channel.as_deref());
            paint_native_stack(ui, &scene, available, traces);
            if let Some(rect) = focused_lane {
                ui.painter().rect_stroke(
                    rect.shrink(1.0),
                    0.0,
                    egui::Stroke::new(2.0_f32, paint(neutral::ACCENT)),
                    egui::StrokeKind::Inside,
                );
            }
            // Labels in the reserved inset: channel, units, and what the trace
            // actually is. A trace without its units is a shape, not a measurement.
            let painter = ui.painter_at(available);
            for (index, trace) in traces.iter().enumerate() {
                let top = available.min.y + lane_top(index);
                let selected = selected_channel.as_deref() == Some(trace.canonical_source);
                painter.text(
                    egui::pos2(available.min.x + 8.0, top + 4.0),
                    egui::Align2::LEFT_TOP,
                    trace.canonical_source,
                    FontId::new(theme::SMALL_PT, FontFamily::Monospace),
                    paint(if selected {
                        neutral::ACCENT
                    } else {
                        neutral::TEXT_PRIMARY
                    }),
                );
                painter.text(
                    egui::pos2(available.min.x + 8.0, top + 20.0),
                    egui::Align2::LEFT_TOP,
                    format!(
                        "{} \u{b7} {}",
                        trace.viewport.units.as_deref().unwrap_or("unknown units"),
                        match trace.viewport.reduction {
                            eew_backend::Reduction::ExactSamples => "exact samples",
                            eew_backend::Reduction::MinMaxEnvelope => "min/max envelope",
                        }
                    ),
                    FontId::new(theme::SMALL_PT, FontFamily::Proportional),
                    paint(neutral::TEXT_SECONDARY),
                );
                // The filter gets its own line: appended to the one above, it
                // ran past the label inset into the trace.
                let filtered = trace.viewport.display_filter.as_ref();
                let below = if filtered.is_some() { 14.0 } else { 0.0 };
                if let Some(applied) = filtered {
                    painter.text(
                        egui::pos2(available.min.x + 8.0, top + 34.0),
                        egui::Align2::LEFT_TOP,
                        display_filter_name(applied.filter),
                        FontId::new(theme::SMALL_PT, FontFamily::Proportional),
                        paint(status::INFO),
                    );
                }
                painter.text(
                    egui::pos2(available.min.x + 8., top + 36. + below),
                    egui::Align2::LEFT_TOP,
                    amplitude_range(trace.viewport),
                    FontId::monospace(10.5),
                    paint(neutral::TEXT_SECONDARY),
                );
                if !trace.viewport.gaps.is_empty() {
                    painter.text(
                        egui::pos2(available.min.x + 8.0, top + 50.0 + below),
                        egui::Align2::LEFT_TOP,
                        format!("{} gap(s)", trace.viewport.gaps.len()),
                        FontId::new(theme::SMALL_PT, FontFamily::Proportional),
                        paint(status::WARN),
                    );
                }
                if matches!(scope, TimeScope::Live) {
                    continue;
                }
                let visible = markers.visible_for(trace, cursor);
                let detections = visible
                    .iter()
                    .filter(|marker| matches!(marker.kind, MarkerKind::Detection { .. }))
                    .count();
                let picks = visible.len().saturating_sub(detections);
                let marker_count = if cursor.is_some() {
                    format!("{detections} crossing \u{b7} {picks} pick onset")
                } else {
                    "Markers withheld".to_owned()
                };
                painter.text(
                    egui::pos2(
                        available.min.x + 8.0,
                        top + below
                            + if trace.viewport.gaps.is_empty() {
                                52.0
                            } else {
                                66.0
                            },
                    ),
                    egui::Align2::LEFT_TOP,
                    marker_count,
                    FontId::new(theme::SMALL_PT, FontFamily::Proportional),
                    paint(if visible.is_empty() {
                        neutral::TEXT_TERTIARY
                    } else {
                        status::INFO
                    }),
                );
            }
        });
    ui.data_mut(|data| {
        if let Some(selected) = selected_channel.as_ref().filter(|selected| {
            traces
                .iter()
                .any(|trace| trace.canonical_source == selected.as_str())
        }) {
            data.insert_temp(selection_key, selected.clone());
        } else {
            data.remove::<String>(selection_key);
        }
    });
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "A nonnegative screen ordinate selects its painted channel lane."
)]
fn paint_native_stack(ui: &egui::Ui, scene: &Scene, bounds: egui::Rect, traces: &[Trace<'_>]) {
    let painter = ui.painter_at(bounds);
    let dark = ui.visuals().dark_mode;
    let clip = painter.clip_rect();
    let ink_for = |y: f32| {
        let index = ((y - bounds.top()) / (LANE_H + LANE_GAP)).floor().max(0.) as usize;
        traces.get(index).map_or(paint(neutral::TEXT_PRIMARY), |t| {
            crate::station_array::component_color(t.canonical_source, dark)
        })
    };
    for cmd in scene.commands() {
        match cmd {
            Command::FilledRect {
                x,
                y,
                width,
                height,
                colour,
                ..
            } if *colour == neutral::SURFACE_2 || *colour == neutral::SURFACE_3 => {
                let r = egui::Rect::from_min_size(egui::pos2(*x, *y), egui::vec2(*width, *height));
                if !clip.intersects(r) {
                    continue;
                }
                let fill = if *colour == neutral::SURFACE_3 {
                    paint(neutral::SELECTION_BG)
                } else {
                    paint(neutral::CANVAS)
                };
                painter.rect_filled(r, 0., fill);
                painter.hline(
                    r.x_range(),
                    r.bottom(),
                    egui::Stroke::new(0.7_f32, paint(neutral::HAIRLINE)),
                );
            }
            Command::Hatch {
                x,
                y,
                width,
                height,
                ..
            } => {
                crate::station_array::hatch(
                    &painter,
                    egui::Rect::from_min_size(egui::pos2(*x, *y), egui::vec2(*width, *height)),
                    dark,
                );
            }
            Command::Polyline { colour, .. } if *colour == neutral::CANVAS => {}
            Command::Polyline { points, colour, .. } if *colour == neutral::TEXT_PRIMARY => {
                if let Some(first) = points.first()
                    && first.y >= clip.top() - LANE_H
                    && first.y <= clip.bottom() + LANE_H
                {
                    painter.add(egui::Shape::line(
                        points.iter().map(|p| egui::pos2(p.x, p.y)).collect(),
                        egui::Stroke::new(1_f32, ink_for(first.y)),
                    ));
                }
            }
            Command::Polyline { points, colour, .. }
                if *colour == status::INFO && points.len() == 2 && points[0].x == points[1].x =>
            {
                painter.vline(
                    points[0].x,
                    points[0].y..=points[1].y,
                    egui::Stroke::new(
                        1_f32,
                        if dark {
                            egui::Color32::from_rgb(243, 186, 118)
                        } else {
                            egui::Color32::from_rgb(160, 78, 43)
                        },
                    ),
                );
            }
            Command::Disc {
                centre,
                radius,
                colour,
            } if *colour == neutral::TEXT_PRIMARY => {
                painter.circle_filled(egui::pos2(centre.x, centre.y), *radius, ink_for(centre.y));
            }
            _ => crate::paint::paint_command(&painter, cmd),
        }
    }
}

fn marker_is_on_trace(marker: &WaveformMarker, trace: &Trace<'_>) -> bool {
    marker.canonical_source == trace.canonical_source
        && marker.evidence_unix_nanos >= trace.viewport.requested_start_unix_nanos
        && marker.evidence_unix_nanos < trace.viewport.requested_end_exclusive_unix_nanos
}

fn utc_label(unix_nanos: i64) -> String {
    eew_domain::UtcTimestamp::from_unix_nanos(unix_nanos).map_or_else(
        |_| format!("UTC nanoseconds {unix_nanos}"),
        |timestamp| eew_protocol::ProtocolTimestamp::from_utc(timestamp).to_string(),
    )
}

const fn threshold_basis_label(basis: Option<ThresholdBasis>) -> &'static str {
    match basis {
        Some(ThresholdBasis::Unselected) => "unselected",
        Some(ThresholdBasis::Synthetic) => "synthetic",
        Some(ThresholdBasis::Development) => "development",
        Some(ThresholdBasis::ProtectedFrozen) => "protected frozen",
        None => "unavailable in payload schema",
    }
}

const fn phase_label(family: PhaseFamily) -> &'static str {
    match family {
        PhaseFamily::P => "P-family",
        PhaseFamily::S => "S-family",
        PhaseFamily::Indeterminate => "indeterminate-phase",
    }
}

const fn pick_state_label(state: PickState) -> &'static str {
    match state {
        PickState::Preliminary => "Preliminary",
        PickState::Refined => "Refined",
        PickState::Retracted => "Retracted",
        PickState::Expired => "Expired",
    }
}

fn uncertainty_label(uncertainty: OnsetUncertainty) -> String {
    match uncertainty {
        OnsetUncertainty::StandardDeviationSeconds { seconds } => {
            format!("standard deviation {seconds:.6} seconds")
        }
        OnsetUncertainty::IntervalSeconds { earlier, later } => {
            format!("minus {earlier:.6}, plus {later:.6} seconds")
        }
        OnsetUncertainty::Categorical { quality } => {
            format!("categorical {}", format!("{quality:?}").to_lowercase())
        }
        OnsetUncertainty::Unavailable => "unavailable".to_owned(),
    }
}

/// Builds the waveform scene.
///
/// `cursor_unix_nanos` is the backend's replay position. It is drawn only when
/// it falls inside the window: a cursor pinned to an edge would tell a reader
/// the replay is somewhere it is not.
#[must_use]
pub fn build(
    traces: &[Trace<'_>],
    markers: &MarkerProjection,
    viewport: Rect,
    cursor_unix_nanos: Option<i64>,
    selected: Option<&str>,
) -> Scene {
    let mut scene = Scene::new(
        pixels(viewport.width),
        pixels(viewport.height),
        neutral::CANVAS,
    );
    if traces.is_empty() {
        return scene;
    }

    let plot_left = viewport.x + LABEL_W;
    let plot_width = (viewport.width - LABEL_W).max(1.0);

    // One shared time window across every lane, taken from the widest
    // requested range. Lanes on different windows would let a reader compare
    // two traces that are not aligned.
    let window_start = traces
        .iter()
        .map(|trace| trace.viewport.requested_start_unix_nanos)
        .min()
        .unwrap_or(0);
    let window_end = traces
        .iter()
        .map(|trace| trace.viewport.requested_end_exclusive_unix_nanos)
        .max()
        .unwrap_or(window_start + 1);
    let window_span = (window_end - window_start).max(1);

    let x_for = |instant: i64| -> f32 {
        let offset = instant.saturating_sub(window_start).clamp(0, window_span);
        plot_left + plot_width * as_f32(ratio(offset, window_span))
    };

    for (index, trace) in traces.iter().enumerate() {
        let lane = Lane {
            top: viewport.y + (LANE_H + LANE_GAP) * as_f32(ratio_usize(index)),
            height: LANE_H,
        };
        let visible_markers = markers.visible_for(trace, cursor_unix_nanos);

        // The lane's own background, so a lane with no data is visibly a lane
        // rather than empty canvas. A selected lane is lifted rather than
        // tinted: hue alone would be the only thing distinguishing it, and a
        // reader who cannot see that hue would have no selection at all.
        let chosen = selected == Some(trace.canonical_source);
        scene.push(Command::FilledRect {
            x: plot_left,
            y: lane.top,
            width: plot_width,
            height: lane.height,
            colour: if chosen {
                neutral::SURFACE_3
            } else {
                neutral::SURFACE_2
            },
            alpha: 1.0,
        });
        if chosen {
            // An accent bar down the left edge, as the reference rail marks its
            // active destination. Position and weight carry the state; the
            // colour only reinforces it.
            scene.push(Command::FilledRect {
                x: plot_left,
                y: lane.top,
                width: 3.0,
                height: lane.height,
                colour: neutral::ACCENT,
                alpha: 1.0,
            });
        }

        // Gaps first, under the trace: a gap is a property of the span, and
        // hatching it makes it unmistakably different from a flat line, which
        // is what a reader would otherwise see.
        for gap in &trace.viewport.gaps {
            let left = x_for(gap.start_unix_nanos);
            let right = x_for(gap.end_exclusive_unix_nanos);
            if right > left {
                scene.push(Command::Hatch {
                    x: left,
                    y: lane.top,
                    width: right - left,
                    height: lane.height,
                    colour: status::WARN_DIM,
                    alpha: 1.0,
                    // Rising hatch, distinct from the falling one the map uses
                    // for extrapolation, so a reader who has seen both does not
                    // read one as the other.
                    pitch: 6.0,
                    rising: true,
                });
            }
        }

        // Where a display filter restarted, its first second is still
        // settling. Tint it rather than hide it: the values are drawn, and a
        // reader should not take the transient for ground motion.
        for span in trace
            .viewport
            .display_filter
            .iter()
            .flat_map(|applied| &applied.warmup_spans)
        {
            let left = x_for(span.start_unix_nanos);
            let right = x_for(span.end_exclusive_unix_nanos);
            if right > left {
                scene.push(Command::FilledRect {
                    x: left,
                    y: lane.top,
                    width: right - left,
                    height: lane.height,
                    colour: status::INFO,
                    alpha: SETTLING_ALPHA,
                });
            }
        }

        // Numeric pick uncertainty is a bounded interval, not a thicker onset
        // line. Paint its quiet band below the trace, then its bracket after
        // the trace so both the evidence and the interval remain legible.
        for marker in &visible_markers {
            push_uncertainty_band(&mut scene, &lane, trace.viewport, marker, &x_for);
        }

        let (minimum, maximum) = drawn_range(trace.viewport, extremes(trace.viewport));
        let y_for = |value: f64| lane.y_for(drawn_value(trace.viewport, value), minimum, maximum);
        match trace.viewport.reduction {
            Reduction::ExactSamples => {
                push_exact_samples(&mut scene, trace.viewport, |instant, value| {
                    Point::new(x_for(instant), y_for(value))
                });
            }
            Reduction::MinMaxEnvelope => {
                // One vertical stroke per column, between that column's
                // extremes. Drawing a line through the midpoints instead would
                // be drawing a signal nobody measured.
                for column in &trace.viewport.columns {
                    let x = x_for(column.start_unix_nanos);
                    scene.push_cased_polyline(
                        vec![
                            Point::new(x, y_for(column.minimum)),
                            Point::new(x, y_for(column.maximum)),
                        ],
                        neutral::TEXT_PRIMARY,
                        neutral::CANVAS,
                        None,
                    );
                }
            }
        }

        for marker in &visible_markers {
            push_uncertainty_bracket(&mut scene, &lane, trace.viewport, marker, &x_for);
            push_marker(&mut scene, &lane, marker, &x_for);
        }
    }

    // The cursor last, over every lane, and only where it belongs.
    if let Some(cursor) = cursor_unix_nanos
        && cursor >= window_start
        && cursor < window_end
    {
        let x = x_for(cursor);
        let bottom =
            viewport.y + (LANE_H + LANE_GAP) * as_f32(ratio_usize(traces.len())) - LANE_GAP;
        scene.push_cased_polyline(
            vec![Point::new(x, viewport.y), Point::new(x, bottom)],
            status::INFO,
            neutral::CANVAS,
            Some([6.0, 4.0]),
        );
    }
    scene
}

/// The backend returns packed values, with their missing spans kept separately.
/// Resume at each gap's end and start a new stroke at the next original sample.
fn push_exact_samples(
    scene: &mut Scene,
    viewport: &WaveformViewport,
    point_at: impl Fn(i64, f64) -> Point,
) {
    let mut points = Vec::new();
    exact_samples(viewport, |instant, value, break_before| {
        if break_before {
            push_exact_run(scene, std::mem::take(&mut points));
        }
        points.push(point_at(instant, value));
    });
    push_exact_run(scene, points);
}

/// Visit packed exact samples in sample time. The first sample after a reported
/// gap starts a new run in every native waveform surface.
pub(super) fn exact_samples(viewport: &WaveformViewport, mut visit: impl FnMut(i64, f64, bool)) {
    let period = period_nanos(viewport);
    let mut instant = viewport.returned_start_unix_nanos;
    let mut gaps = viewport.gaps.iter().peekable();
    for &value in &viewport.samples {
        let mut new_run = false;
        while gaps
            .peek()
            .is_some_and(|gap| gap.start_unix_nanos <= instant)
        {
            if let Some(gap) = gaps.next()
                && gap.end_exclusive_unix_nanos > instant
            {
                instant = gap.end_exclusive_unix_nanos;
                new_run = true;
            }
        }
        if instant >= viewport.returned_end_exclusive_unix_nanos {
            break;
        }
        visit(instant, value, new_run);
        instant = instant.saturating_add(period);
    }
}

fn push_exact_run(scene: &mut Scene, points: Vec<Point>) {
    match points.as_slice() {
        [] => {}
        [centre] => scene.push(Command::Disc {
            centre: *centre,
            radius: 1.5,
            colour: neutral::TEXT_PRIMARY,
        }),
        _ => scene.push_cased_polyline(points, neutral::TEXT_PRIMARY, neutral::CANVAS, None),
    }
}

fn push_uncertainty_band(
    scene: &mut Scene,
    lane: &Lane,
    viewport: &WaveformViewport,
    marker: &WaveformMarker,
    x_for: &impl Fn(i64) -> f32,
) {
    let Some((start, end)) = uncertainty_bounds(marker) else {
        return;
    };
    let start = start.max(viewport.requested_start_unix_nanos);
    let end = end.min(viewport.requested_end_exclusive_unix_nanos);
    if end <= start {
        return;
    }
    let left = x_for(start);
    let right = x_for(end);
    if right <= left {
        return;
    }
    scene.push(Command::FilledRect {
        x: left,
        y: lane.top,
        width: right - left,
        height: lane.height,
        colour: marker_colour(marker),
        alpha: 0.14,
    });
}

fn push_uncertainty_bracket(
    scene: &mut Scene,
    lane: &Lane,
    viewport: &WaveformViewport,
    marker: &WaveformMarker,
    x_for: &impl Fn(i64) -> f32,
) {
    let Some((start, end)) = uncertainty_bounds(marker) else {
        return;
    };
    let start = start.max(viewport.requested_start_unix_nanos);
    let end = end.min(viewport.requested_end_exclusive_unix_nanos);
    if end <= start {
        return;
    }
    let left = x_for(start);
    let right = x_for(end);
    if right <= left {
        return;
    }
    let bottom = lane.top + lane.height - 4.0;
    scene.push_cased_polyline(
        vec![
            Point::new(left, bottom - 5.0),
            Point::new(left, bottom),
            Point::new(right, bottom),
            Point::new(right, bottom - 5.0),
        ],
        marker_colour(marker),
        neutral::CANVAS,
        None,
    );
}

fn push_marker(
    scene: &mut Scene,
    lane: &Lane,
    marker: &WaveformMarker,
    x_for: &impl Fn(i64) -> f32,
) {
    let x = x_for(marker.evidence_unix_nanos);
    match marker.kind {
        MarkerKind::Detection { .. } => {
            scene.push_cased_polyline(
                vec![
                    Point::new(x, lane.top + 3.0),
                    Point::new(x, lane.top + lane.height - 3.0),
                ],
                status::INFO,
                neutral::CANVAS,
                Some([5.0, 4.0]),
            );
        }
        MarkerKind::Pick { family, state, .. } => {
            push_pick_marker(scene, lane, x, marker_colour(marker), family, state)
        }
    }
}

fn push_pick_marker(
    scene: &mut Scene,
    lane: &Lane,
    x: f32,
    colour: eew_viz::color::Rgb,
    family: PhaseFamily,
    state: PickState,
) {
    let centre_y = lane.top + 11.0;
    let withdrawn = matches!(state, PickState::Retracted | PickState::Expired);
    if withdrawn {
        for points in [
            vec![
                Point::new(x - 5.0, centre_y - 5.0),
                Point::new(x + 5.0, centre_y + 5.0),
            ],
            vec![
                Point::new(x + 5.0, centre_y - 5.0),
                Point::new(x - 5.0, centre_y + 5.0),
            ],
        ] {
            scene.push_cased_polyline(points, colour, neutral::CANVAS, None);
        }
    } else {
        let points = match family {
            // Open triangle: P remains recognizable when desaturated.
            PhaseFamily::P => vec![
                Point::new(x - 6.0, centre_y + 5.0),
                Point::new(x, centre_y - 6.0),
                Point::new(x + 6.0, centre_y + 5.0),
                Point::new(x - 6.0, centre_y + 5.0),
            ],
            // Diamond: no shared outline with the P triangle.
            PhaseFamily::S => vec![
                Point::new(x, centre_y - 6.0),
                Point::new(x + 6.0, centre_y),
                Point::new(x, centre_y + 6.0),
                Point::new(x - 6.0, centre_y),
                Point::new(x, centre_y - 6.0),
            ],
            // A horizontal bar is a deliberately non-phase-shaped mark.
            PhaseFamily::Indeterminate => {
                vec![Point::new(x - 7.0, centre_y), Point::new(x + 7.0, centre_y)]
            }
        };
        scene.push_cased_polyline(points, colour, neutral::CANVAS, None);
    }

    scene.push_cased_polyline(
        vec![
            Point::new(x, centre_y + 7.0),
            Point::new(x, lane.top + 30.0),
        ],
        colour,
        neutral::CANVAS,
        match state {
            PickState::Preliminary | PickState::Retracted | PickState::Expired => Some([3.0, 3.0]),
            PickState::Refined => None,
        },
    );
}

fn marker_colour(marker: &WaveformMarker) -> eew_viz::color::Rgb {
    match marker.kind {
        MarkerKind::Detection { .. } => status::INFO,
        MarkerKind::Pick {
            state: PickState::Retracted | PickState::Expired,
            ..
        } => status::FAIL,
        MarkerKind::Pick {
            family: PhaseFamily::P,
            ..
        } => map::PHASE_P,
        MarkerKind::Pick {
            family: PhaseFamily::S,
            ..
        } => map::PHASE_S,
        MarkerKind::Pick {
            family: PhaseFamily::Indeterminate,
            ..
        } => neutral::TEXT_PRIMARY,
    }
}

fn uncertainty_bounds(marker: &WaveformMarker) -> Option<(i64, i64)> {
    let MarkerKind::Pick { uncertainty, .. } = marker.kind else {
        return None;
    };
    let (earlier, later) = match uncertainty {
        OnsetUncertainty::StandardDeviationSeconds { seconds } => {
            let nanos = seconds_to_nanos(seconds)?;
            (nanos, nanos)
        }
        OnsetUncertainty::IntervalSeconds { earlier, later } => {
            (seconds_to_nanos(earlier)?, seconds_to_nanos(later)?)
        }
        OnsetUncertainty::Categorical { .. } | OnsetUncertainty::Unavailable => return None,
    };
    Some((
        marker.evidence_unix_nanos.saturating_sub(earlier),
        marker.evidence_unix_nanos.saturating_add(later),
    ))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "validated finite seconds are range-checked before integer conversion"
)]
fn seconds_to_nanos(seconds: f64) -> Option<i64> {
    let nanos = seconds * 1.0e9;
    if !nanos.is_finite() || nanos < 0.0 || nanos > i64::MAX as f64 {
        return None;
    }
    Some(nanos.round() as i64)
}

/// The height every lane of `count` traces needs.
#[must_use]
pub fn required_height(count: usize) -> f32 {
    if count == 0 {
        return 0.0;
    }
    (LANE_H + LANE_GAP) * as_f32(ratio_usize(count)) - LANE_GAP
}

/// Height of one selectable waveform lane.
#[must_use]
pub const fn lane_height() -> f32 {
    LANE_H
}

/// The top of lane `index`.
#[must_use]
pub fn lane_top(index: usize) -> f32 {
    (LANE_H + LANE_GAP) * as_f32(ratio_usize(index))
}

/// The extremes a lane scales to.
///
/// Taken from what was actually sent. A lane scaled to a nominal range would
/// draw a quiet channel as a flat line and a loud one as a clipped block.
fn extremes(viewport: &WaveformViewport) -> (f64, f64) {
    match viewport.reduction {
        Reduction::ExactSamples => viewport
            .samples
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), value| {
                (low.min(*value), high.max(*value))
            }),
        Reduction::MinMaxEnvelope => viewport
            .columns
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), column| {
                (low.min(column.minimum), high.max(column.maximum))
            }),
    }
}

/// The sample period of a viewport, in nanoseconds.
fn period_nanos(viewport: &WaveformViewport) -> i64 {
    if !viewport.sample_rate_hz.is_finite() || viewport.sample_rate_hz <= 0.0 {
        return 1;
    }
    let period = (1.0e9 / viewport.sample_rate_hz).round();
    if (1.0..=1.0e18).contains(&period) {
        whole(period)
    } else {
        1
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is checked to be within range before conversion"
)]
const fn whole(value: f64) -> i64 {
    value as i64
}

/// `offset / span` as a fraction, in integers until the last step.
#[expect(
    clippy::cast_precision_loss,
    reason = "instants and spans are far inside exact f64 integers"
)]
fn ratio(offset: i64, span: i64) -> f64 {
    if span == 0 {
        return 0.0;
    }
    offset as f64 / span as f64
}

#[expect(clippy::cast_precision_loss, reason = "a lane index is a small count")]
fn ratio_usize(value: usize) -> f64 {
    value as f64
}

#[cfg(test)]
mod tests {
    use super::{
        MarkerKind, MarkerNotice, MarkerProjection, TimeScope, Trace, build, extremes,
        interact_lanes, lane_accessible_label, lane_top, marker_status_text, project_markers,
        replay_cursor, required_height,
    };
    use crate::{
        client::{BackendView, Connection},
        projection::StationProduct,
    };
    use eew_backend::{EnvelopeColumn, GapSpan, Reduction, Representation, WaveformViewport};
    use eew_domain::{DurationNanos, MonotonicTimestamp, UtcTimestamp};
    use eew_products::{
        detection::{
            CandidateLatency, DETECTION_CANDIDATE_SCHEMA, DETECTION_CANDIDATE_SCHEMA_V1,
            DetectionCandidate, DetectorIdentity, Eligibility, InputCondition, InputLineage,
            StreamIdentity, ThresholdBasis,
        },
        phase_pick::{
            ComponentEvidence, OnsetUncertainty, PHASE_PICK_SCHEMA, PhaseFamily, PhasePick,
            PickConfidence, PickState, PickerIdentity, Polarity, RefinerIdentity,
        },
        timing::{
            PickProcessingTiming, StationMonotonicBoundaries, StationProcessingTiming,
            StationUtcBoundaries,
        },
    };
    use eew_protocol::{
        BackendMode, ClockRunState, ClockState, Lifecycle, OpaqueId, ProtocolTimestamp, Rate,
        Revision,
    };
    use eew_viz::{
        layout::Rect,
        raster::{Command, Frame, rasterize},
        tokens::{map, status},
    };
    use std::{fs, path::PathBuf};

    const ORIGIN: i64 = 1_484_006_400_000_000_000;

    fn write_marker_review_if_requested(frame: &Frame) {
        if std::env::var("UPDATE_WAVEFORM_MARKER_REVIEW").as_deref() != Ok("1") {
            return;
        }
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/waveform-marker-review");
        fs::create_dir_all(&directory).expect("create marker review directory");
        let mut ppm = format!("P6\n{} {}\n255\n", frame.width(), frame.height()).into_bytes();
        for y in 0..frame.height() {
            for x in 0..frame.width() {
                let pixel = frame.pixel(x, y).expect("frame coordinate");
                ppm.extend_from_slice(&[pixel.r, pixel.g, pixel.b]);
            }
        }
        fs::write(directory.join("marker-shapes.ppm"), ppm).expect("write marker review frame");
    }

    fn viewport(reduction: Reduction) -> WaveformViewport {
        let (samples, columns) = match reduction {
            Reduction::ExactSamples => ((0..100).map(f64::from).collect(), Vec::new()),
            Reduction::MinMaxEnvelope => (
                Vec::new(),
                (0..20)
                    .map(|index| EnvelopeColumn {
                        start_unix_nanos: ORIGIN + i64::from(index) * 50_000_000,
                        minimum: f64::from(-index),
                        maximum: f64::from(index),
                        sample_count: 5,
                    })
                    .collect(),
            ),
        };
        WaveformViewport {
            schema_version: eew_backend::WAVEFORM_VIEWPORT_SCHEMA.to_owned(),
            canonical_source: "FDSN:XF_TEST_00_H_H_Z".to_owned(),
            representation: Representation::RawCounts,
            reduction,
            requested_start_unix_nanos: ORIGIN,
            requested_end_exclusive_unix_nanos: ORIGIN + 1_000_000_000,
            returned_start_unix_nanos: ORIGIN,
            returned_end_exclusive_unix_nanos: ORIGIN + 1_000_000_000,
            sample_rate_hz: 100.0,
            input_sample_count: 100,
            output_point_count: 100,
            envelope_bin_count: None,
            units: Some("counts".to_owned()),
            samples,
            columns,
            gaps: Vec::new(),
            reduction_method: eew_backend::ENVELOPE_METHOD.to_owned(),
            display_filter: None,
        }
    }

    fn viewport_for(source: &str) -> WaveformViewport {
        let mut viewport = viewport(Reduction::ExactSamples);
        viewport.canonical_source = source.to_owned();
        viewport
    }

    fn utc(offset: i64) -> UtcTimestamp {
        UtcTimestamp::from_unix_nanos(ORIGIN + offset).expect("a valid fixture time")
    }

    fn station_product<T>(id: &str, created_offset: i64, payload: T) -> StationProduct<T> {
        StationProduct {
            product_id: OpaqueId::new("test", id).expect("a valid product id"),
            revision: Revision::FIRST,
            lifecycle: Lifecycle::Active,
            producer: "test".to_owned(),
            created_utc: ProtocolTimestamp::from_utc(utc(created_offset)),
            effective_utc: ProtocolTimestamp::from_utc(utc(created_offset)),
            payload,
        }
    }

    fn candidate() -> DetectionCandidate {
        let timing = station_timing();
        DetectionCandidate {
            schema_version: DETECTION_CANDIDATE_SCHEMA.to_owned(),
            candidate_id: "candidate.exact".to_owned(),
            stream: StreamIdentity {
                // A composed representation, deliberately not a waveform
                // lane. Falling back to this value would make the test fail.
                canonical_source: "REPRESENTATION:XF_DEMO_ZNE".to_owned(),
                network: "XF".to_owned(),
                station: "DEMO".to_owned(),
                provider: "fixture".to_owned(),
                metadata_epoch: "epoch.fixture".to_owned(),
                component: None,
                contributing_sources: vec![
                    "FDSN:XF_DEMO_00_H_H_Z".to_owned(),
                    "FDSN:XF_DEMO_00_H_H_N".to_owned(),
                    // A duplicate cannot create a second lane mark.
                    "FDSN:XF_DEMO_00_H_H_Z".to_owned(),
                ],
            },
            detector: DetectorIdentity {
                detector: "recursive-sta-lta".to_owned(),
                detector_version: "fixture/1".to_owned(),
                configuration_sha256: "0".repeat(64),
                threshold_version: "unselected/fixture".to_owned(),
                threshold_basis: Some(ThresholdBasis::Unselected),
            },
            first_sample_utc: utc(0),
            latest_sample_utc: utc(500_000_000),
            created_at_utc: utc(600_000_000),
            created_at_monotonic: MonotonicTimestamp::from_nanos(600_000_000),
            first_crossing_utc: utc(400_000_000),
            characteristic_value: 5.0,
            threshold: 4.0,
            peak_characteristic_value: 6.0,
            eligibility: Eligibility::Eligible,
            eligibility_reasons: Vec::new(),
            condition: InputCondition::default(),
            lineage: InputLineage {
                pipeline_identity: "fixture-pipeline/1".to_owned(),
                unit: "counts".to_owned(),
                response_corrected: false,
                sample_rate_hz: 100.0,
                canonical_orientation: true,
                reset_reasons: vec!["fixture_start".to_owned()],
                source_reference: None,
            },
            latency: CandidateLatency {
                observation_wait_nanos: Some(timing.arrival_to_product.duration.nanos()),
                preprocessing_nanos: Some(timing.preprocessing_compute.duration.nanos()),
                queue_nanos: Some(timing.adapter_handoff.duration.nanos()),
                compute_nanos: Some(timing.adapter_compute.duration.nanos()),
            },
            timing: Some(timing),
            declares_event: false,
            experimental: true,
            warning_capability: false,
        }
    }

    fn pick() -> PhasePick {
        PhasePick {
            schema_version: PHASE_PICK_SCHEMA.to_owned(),
            pick_id: "pick.exact".to_owned(),
            candidate_id: "candidate.exact".to_owned(),
            picker: PickerIdentity {
                algorithm: "fixture-picker".to_owned(),
                algorithm_version: "fixture/1".to_owned(),
                model_id: None,
                training_provenance: None,
                matching_version: "unselected/fixture".to_owned(),
                debounce_version: "unselected/fixture".to_owned(),
                threshold_version: "unselected/fixture".to_owned(),
                threshold_basis: Some(ThresholdBasis::Unselected),
                refiner: Some(RefinerIdentity {
                    algorithm: "fixture-refiner".to_owned(),
                    algorithm_version: "fixture/1".to_owned(),
                    configuration_version: "unselected/fixture".to_owned(),
                    threshold_basis: Some(ThresholdBasis::Unselected),
                }),
            },
            family: PhaseFamily::P,
            detailed_phase: None,
            onset_utc: utc(450_000_000),
            uncertainty: OnsetUncertainty::IntervalSeconds {
                earlier: 0.05,
                later: 0.10,
            },
            confidence: PickConfidence {
                score: 0.0,
                calibration_version: None,
            },
            polarity: Polarity::Undetermined,
            evidence: ComponentEvidence {
                vertical_available: true,
                horizontal_available: true,
                polarization_used: true,
                amplitude_evolution_used: true,
            },
            state: PickState::Refined,
            state_reason: None,
            refinement_wait_nanos: Some(100_000_000),
            timing: Some(PickProcessingTiming::new(
                station_timing(),
                DurationNanos::from_nanos(100_000_000),
            )),
            experimental: true,
            warning_capability: false,
        }
    }

    fn station_timing() -> StationProcessingTiming {
        StationProcessingTiming::from_boundaries(
            StationUtcBoundaries {
                preprocessing_started_at: utc(400_000_000),
                preprocessing_completed_at: utc(500_000_000),
                product_created_at: utc(600_000_000),
            },
            StationMonotonicBoundaries {
                first_observed_at: MonotonicTimestamp::from_nanos(0),
                preprocessing_started_at: MonotonicTimestamp::from_nanos(400_000_000),
                preprocessing_completed_at: MonotonicTimestamp::from_nanos(500_000_000),
                adapter_started_at: MonotonicTimestamp::from_nanos(550_000_000),
                product_created_at: MonotonicTimestamp::from_nanos(600_000_000),
            },
        )
        .expect("coherent fixture timing")
    }

    fn exact_projection() -> MarkerProjection {
        let mut detection = station_product("detection.exact", 600_000_000, candidate());
        detection.effective_utc = ProtocolTimestamp::from_utc(utc(400_000_000));
        let mut pick = station_product("pick.exact", 700_000_000, pick());
        pick.effective_utc = ProtocolTimestamp::from_utc(utc(450_000_000));
        project_markers(&[detection], &[pick])
    }

    #[test]
    fn nothing_to_draw_produces_an_empty_scene_of_the_right_size() {
        let scene = build(
            &[],
            &MarkerProjection::default(),
            Rect::new(0.0, 0.0, 800.0, 400.0),
            None,
            None,
        );
        assert_eq!(scene.width(), 800);
        assert_eq!(scene.height(), 400);
        assert!(scene.commands().is_empty());
    }

    fn filtered(warmup: Vec<GapSpan>) -> WaveformViewport {
        WaveformViewport {
            display_filter: Some(eew_backend::AppliedDisplayFilter {
                filter: eew_backend::DisplayFilter::BandPass2To5Hz,
                method: "eew-core/causal-butterworth-passband/1".to_owned(),
                high_pass_hz: 2.0,
                low_pass_hz: 5.0,
                preroll_nanos: eew_backend::DISPLAY_FILTER_PREROLL_NANOS,
                warmup_nanos: eew_backend::DISPLAY_FILTER_WARMUP_NANOS,
                warmup_spans: warmup,
                ratio: None,
            }),
            ..viewport(Reduction::ExactSamples)
        }
    }

    fn settling_bands(viewport: &WaveformViewport) -> Vec<(f32, f32)> {
        let scene = build(
            &[Trace {
                canonical_source: "FDSN:XF_TEST_00_H_H_Z",
                viewport,
            }],
            &MarkerProjection::default(),
            Rect::new(0.0, 0.0, 800.0, 400.0),
            None,
            None,
        );
        scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                eew_viz::raster::Command::FilledRect {
                    x, width, colour, ..
                } if *colour == eew_viz::tokens::status::INFO => Some((*x, *width)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_display_filter_tints_its_settling_span_and_names_itself() {
        let raw = viewport(Reduction::ExactSamples);
        assert!(settling_bands(&raw).is_empty());
        assert_eq!(super::values_label(&raw), "counts");

        let settled = filtered(Vec::new());
        assert!(settling_bands(&settled).is_empty());
        assert_eq!(
            super::values_label(&settled),
            "counts \u{b7} 2\u{2013}5 Hz display filter"
        );

        let restarted = filtered(vec![GapSpan {
            start_unix_nanos: ORIGIN + 500_000_000,
            end_exclusive_unix_nanos: ORIGIN + 1_000_000_000,
        }]);
        let bands = settling_bands(&restarted);
        assert_eq!(bands.len(), 1);
        let plot = 800.0 - super::LABEL_W;
        assert!((bands[0].0 - (super::LABEL_W + plot * 0.5)).abs() < 0.1);
        assert!((bands[0].1 - plot * 0.5).abs() < 0.1);
        let label = lane_accessible_label(
            &Trace {
                canonical_source: "FDSN:XF_TEST_00_H_H_Z",
                viewport: &restarted,
            },
            &MarkerProjection::default(),
            None,
        );
        assert!(label.contains("2\u{2013}5 Hz display filter"), "{label}");
        assert!(label.contains("still settling in 1 span(s)"), "{label}");
    }

    #[test]
    fn a_held_viewport_satisfies_only_the_filter_it_was_drawn_through() {
        let wanted = Some(eew_protocol::WaveformDisplayFilter::BandPass2To5Hz);
        let raw = viewport(Reduction::ExactSamples);
        let filtered = filtered(Vec::new());
        assert!(super::matches_display_filter(&raw, None));
        assert!(!super::matches_display_filter(&raw, wanted));
        assert!(super::matches_display_filter(&filtered, wanted));
        assert!(!super::matches_display_filter(&filtered, None));

        let ratio = Some(eew_protocol::WaveformDisplayFilter::ShortLongRatio2To5Hz);
        assert!(!super::matches_display_filter(&filtered, ratio));
        let mut drawn_as_ratio = filtered;
        if let Some(applied) = drawn_as_ratio.display_filter.as_mut() {
            applied.filter = eew_backend::DisplayFilter::ShortLongRatio2To5Hz;
        }
        drawn_as_ratio.units = Some(eew_backend::RATIO_UNITS.to_owned());
        assert!(super::matches_display_filter(&drawn_as_ratio, ratio));
        assert!(!super::matches_display_filter(&drawn_as_ratio, wanted));
        assert_eq!(
            super::values_label(&drawn_as_ratio),
            "ratio \u{b7} 2\u{2013}5 Hz short/long \u{b7} log scale"
        );

        // A ratio lane is logarithmic from one half to at least twenty, so
        // background near one stays low and a large arrival still fits.
        let floor = 0.5_f64.log10();
        assert_eq!(super::drawn_value(&drawn_as_ratio, 100.0), 2.0);
        assert_eq!(super::drawn_value(&drawn_as_ratio, 0.0), floor);
        assert_eq!(
            super::drawn_range(&drawn_as_ratio, (0.0, 3.0)),
            (floor, 20.0_f64.log10())
        );
        assert_eq!(
            super::drawn_range(&drawn_as_ratio, (0.0, 1000.0)),
            (floor, 3.0)
        );
        // Amplitudes keep their linear scale.
        assert_eq!(super::drawn_value(&raw, 100.0), 100.0);
        assert_eq!(super::drawn_range(&raw, (-4.0, 9.0)), (-4.0, 9.0));

        // Views that draw raw counts accept each of the three, each with its
        // own units, and nothing that claims the wrong ones.
        assert!(super::drawn_from_counts(&raw));
        assert!(super::drawn_from_counts(&self::filtered(Vec::new())));
        assert!(super::drawn_from_counts(&drawn_as_ratio));
        let mut mislabelled = drawn_as_ratio.clone();
        mislabelled.units = Some("counts".to_owned());
        assert!(!super::drawn_from_counts(&mislabelled));
        let mut ratio_units_unfiltered = raw.clone();
        ratio_units_unfiltered.units = Some(eew_backend::RATIO_UNITS.to_owned());
        assert!(!super::drawn_from_counts(&ratio_units_unfiltered));
    }

    #[test]
    fn a_trace_draws_and_a_gap_draws_differently_from_a_flat_line() {
        let mut with_gap = viewport(Reduction::ExactSamples);
        with_gap.samples.drain(30..50);
        with_gap.input_sample_count = 80;
        with_gap.output_point_count = 80;
        with_gap.gaps = vec![GapSpan {
            start_unix_nanos: ORIGIN + 300_000_000,
            end_exclusive_unix_nanos: ORIGIN + 500_000_000,
        }];
        let trace = Trace {
            canonical_source: "FDSN:XF_TEST_00_H_H_Z",
            viewport: &with_gap,
        };
        let scene = build(
            &[trace],
            &MarkerProjection::default(),
            Rect::new(0.0, 0.0, 800.0, 400.0),
            None,
            None,
        );

        let hatches = scene
            .commands()
            .iter()
            .filter(|command| matches!(command, eew_viz::raster::Command::Hatch { .. }))
            .count();
        // A gap is hatched, not left blank and not drawn at zero. Blank would
        // be indistinguishable from a lane nobody asked for, and zero is a
        // value the instrument did not report.
        assert_eq!(hatches, 1);
        let samples: Vec<_> = scene
            .commands()
            .iter()
            .filter_map(|command| match command {
                eew_viz::raster::Command::Polyline { points, colour, .. }
                    if *colour == eew_viz::tokens::neutral::TEXT_PRIMARY =>
                {
                    Some(points)
                }
                _ => None,
            })
            .collect();
        assert_eq!(samples.len(), 2, "the stroke must break at the gap");
        assert_eq!(samples[0].len(), 30);
        assert_eq!(samples[1].len(), 50);
        let plot = 800.0 - super::LABEL_W;
        assert!((samples[0][29].x - (super::LABEL_W + plot * 0.29)).abs() < 0.1);
        assert!((samples[1][0].x - (super::LABEL_W + plot * 0.50)).abs() < 0.1);
        assert!((samples[1][49].x - (super::LABEL_W + plot * 0.99)).abs() < 0.1);
    }

    #[test]
    fn an_envelope_draws_one_stroke_per_column_rather_than_a_midpoint_line() {
        let reduced = viewport(Reduction::MinMaxEnvelope);
        let trace = Trace {
            canonical_source: "FDSN:XF_TEST_00_H_H_Z",
            viewport: &reduced,
        };
        let scene = build(
            &[trace],
            &MarkerProjection::default(),
            Rect::new(0.0, 0.0, 800.0, 400.0),
            None,
            None,
        );
        let strokes = scene
            .commands()
            .iter()
            .filter(|command| matches!(command, eew_viz::raster::Command::Polyline { .. }))
            .count();
        // Two commands per column, because every stroke is cased. Drawing a
        // line through the midpoints instead would be drawing a signal nobody
        // measured.
        assert_eq!(strokes, reduced.columns.len() * 2);
    }

    #[test]
    fn the_cursor_is_drawn_only_where_it_belongs() {
        let exact = viewport(Reduction::ExactSamples);
        let trace = || Trace {
            canonical_source: "FDSN:XF_TEST_00_H_H_Z",
            viewport: &exact,
        };
        let inside = build(
            &[trace()],
            &MarkerProjection::default(),
            Rect::new(0.0, 0.0, 800.0, 400.0),
            Some(ORIGIN + 500_000_000),
            None,
        );
        let outside = build(
            &[trace()],
            &MarkerProjection::default(),
            Rect::new(0.0, 0.0, 800.0, 400.0),
            // An hour later: outside the window entirely.
            Some(ORIGIN + 3_600_000_000_000),
            None,
        );
        // A cursor pinned to an edge would tell a reader the replay is
        // somewhere it is not, so out of range means not drawn at all.
        assert!(inside.commands().len() > outside.commands().len());
    }

    #[test]
    fn only_current_schema_exact_contributors_receive_candidate_and_pick_markers() {
        let projection = exact_projection();
        let sources: Vec<_> = projection
            .markers
            .iter()
            .map(|marker| marker.canonical_source.as_str())
            .collect();
        assert_eq!(
            sources,
            vec![
                "FDSN:XF_DEMO_00_H_H_N",
                "FDSN:XF_DEMO_00_H_H_N",
                "FDSN:XF_DEMO_00_H_H_Z",
                "FDSN:XF_DEMO_00_H_H_Z",
            ]
        );
        assert!(
            projection
                .markers
                .iter()
                .all(|marker| marker.canonical_source != "REPRESENTATION:XF_DEMO_ZNE"),
            "the composed representation must never be guessed to be a lane"
        );
        assert!(projection.notices().is_empty());

        let viewport = viewport_for("FDSN:XF_DEMO_00_H_H_Z");
        let trace = Trace {
            canonical_source: &viewport.canonical_source,
            viewport: &viewport,
        };
        let status = marker_status_text(
            &projection,
            &[Trace { ..trace }],
            Some(ORIGIN + 800_000_000),
        );
        assert!(status.contains("2 exact lane mark(s) from 2 current station product(s)"));
        assert!(status.contains("Threshold basis: unselected"));
        assert!(status.contains("No event association"));
        assert!(status.contains("No warning capability"));

        let label = lane_accessible_label(&trace, &projection, Some(ORIGIN + 800_000_000));
        assert!(label.contains("candidate.exact"));
        assert!(label.contains("pick.exact"));
        assert!(label.contains("first crossing"));
        assert!(label.contains("onset"));
        assert!(label.contains("minus 0.050000, plus 0.100000 seconds"));
    }

    #[test]
    fn publication_time_not_visual_peak_or_evidence_time_controls_replay_visibility() {
        let projection = exact_projection();
        assert!(
            projection
                .markers
                .iter()
                .all(|marker| { marker.available_unix_nanos > marker.evidence_unix_nanos })
        );
        let viewport = viewport_for("FDSN:XF_DEMO_00_H_H_Z");
        let trace = Trace {
            canonical_source: &viewport.canonical_source,
            viewport: &viewport,
        };

        assert!(
            projection.visible_for(&trace, None).is_empty(),
            "retained markers have no replay visibility without an authoritative data time"
        );
        let unavailable = lane_accessible_label(&trace, &projection, None);
        assert!(unavailable.contains("Replay data time unavailable"));
        assert!(!unavailable.contains("candidate.exact"));

        // Both retained evidence instants are earlier than 550 ms, but neither
        // product has been published then.
        assert!(
            projection
                .visible_for(&trace, Some(ORIGIN + 550_000_000))
                .is_empty()
        );
        let clock = ClockState {
            state: ClockRunState::Paused,
            observed_at_utc: ProtocolTimestamp::from_utc(utc(0)),
            data_time_utc: Some(ProtocolTimestamp::from_utc(utc(650_000_000))),
            replay_position_ns: Some(800_000_000),
            clock_uncertainty_ns: 0,
            rate: Rate::ORIGINAL,
        };
        let backend = BackendView {
            mode: Some(BackendMode::ArchiveReplay),
            connection: Connection::Compatible,
            clock: Some(clock),
            ..BackendView::default()
        };
        let cursor = replay_cursor(&backend, false);
        assert_eq!(cursor, Some(ORIGIN + 650_000_000));
        assert_eq!(replay_cursor(&backend, true), None);
        let relative_only = BackendView {
            clock: Some(ClockState {
                data_time_utc: None,
                ..clock
            }),
            ..backend
        };
        assert_eq!(replay_cursor(&relative_only, false), None);
        let candidate_only = projection.visible_for(&trace, cursor);
        assert_eq!(candidate_only.len(), 1);
        assert!(matches!(
            candidate_only[0].kind,
            MarkerKind::Detection { .. }
        ));
        let both = projection.visible_for(&trace, Some(ORIGIN + 750_000_000));
        assert_eq!(both.len(), 2);
        assert!(
            marker_status_text(&projection, &[trace], cursor)
                .contains("1 lane mark(s) withheld until their backend publication time")
        );
    }

    #[test]
    fn backend_replay_snapshots_release_markers_at_their_scheduled_publications() {
        for (offset, detections, picks, lane_marks) in [
            (1_999_999_999, 0, 0, 0),
            (2_000_000_000, 1, 0, 3),
            (2_500_000_000, 1, 1, 6),
        ] {
            let projected = crate::projection::bundled_at_for_tests(offset);
            let markers = project_markers(projected.detections(), projected.picks());
            assert_eq!(projected.detections().len(), detections, "offset {offset}");
            assert_eq!(projected.picks().len(), picks, "offset {offset}");
            assert_eq!(markers.markers.len(), lane_marks, "offset {offset}");
        }
    }

    #[test]
    fn legacy_candidate_sources_or_missing_candidate_links_are_withheld_not_inferred() {
        let mut legacy = candidate();
        legacy.schema_version = DETECTION_CANDIDATE_SCHEMA_V1.to_owned();
        legacy.stream.contributing_sources.clear();
        legacy.detector.threshold_basis = None;
        legacy.timing = None;
        let detection = station_product("detection.legacy", 600_000_000, legacy);
        let linked_pick = station_product("pick.linked", 700_000_000, pick());
        let legacy_projection = project_markers(&[detection], &[linked_pick]);
        assert!(legacy_projection.markers.is_empty());
        assert_eq!(legacy_projection.notices().len(), 2);
        assert!(legacy_projection.notices().iter().all(|notice| matches!(
            notice,
            MarkerNotice::ExactSourcesUnavailable { candidate_id }
                if candidate_id == "candidate.exact"
        )));

        let mut orphan = pick();
        orphan.pick_id = "pick.orphan".to_owned();
        orphan.candidate_id = "candidate.absent".to_owned();
        let orphan = station_product("pick.orphan", 700_000_000, orphan);
        let orphan_projection = project_markers(&[], &[orphan]);
        assert!(orphan_projection.markers.is_empty());
        assert!(matches!(
            &orphan_projection.notices()[0],
            MarkerNotice::PickCandidateUnavailable {
                pick_id,
                candidate_id
            } if pick_id == "pick.orphan" && candidate_id == "candidate.absent"
        ));
    }

    #[test]
    fn a_legacy_pick_can_use_a_current_candidates_exact_sources_without_inventing_provenance() {
        let detection = station_product("detection.current", 600_000_000, candidate());
        let mut legacy_pick = pick();
        legacy_pick.schema_version = eew_products::phase_pick::PHASE_PICK_SCHEMA_V1.to_owned();
        legacy_pick.picker.threshold_basis = None;
        legacy_pick.picker.refiner = None;
        legacy_pick.timing = None;
        let legacy_pick = station_product("pick.legacy", 700_000_000, legacy_pick);
        let projection = project_markers(&[detection], &[legacy_pick]);
        assert_eq!(projection.markers.len(), 4);
        assert!(projection.notices().is_empty());

        let viewport = viewport_for("FDSN:XF_DEMO_00_H_H_Z");
        let trace = Trace {
            canonical_source: &viewport.canonical_source,
            viewport: &viewport,
        };
        let label = lane_accessible_label(&trace, &projection, Some(ORIGIN + 800_000_000));
        assert!(label.contains("threshold basis unavailable in payload schema"));
    }

    #[test]
    fn a_pick_with_an_ambiguous_candidate_identity_is_not_put_on_either_lane_set() {
        let first = station_product("detection.first", 600_000_000, candidate());
        let mut second_candidate = candidate();
        second_candidate.stream.contributing_sources = vec!["FDSN:XF_OTHER_00_H_H_Z".to_owned()];
        let second = station_product("detection.second", 600_000_000, second_candidate);
        let pick = station_product("pick.ambiguous", 700_000_000, pick());
        let projection = project_markers(&[first, second], &[pick]);

        assert!(
            projection
                .markers
                .iter()
                .all(|marker| matches!(marker.kind, MarkerKind::Detection { .. }))
        );
        assert!(matches!(
            &projection.notices()[0],
            MarkerNotice::PickCandidateAmbiguous {
                pick_id,
                candidate_id,
                candidate_count: 2
            } if pick_id == "pick.exact" && candidate_id == "candidate.exact"
        ));
    }

    #[test]
    fn marker_projection_is_deterministic_under_product_arrival_order() {
        let first_detection = station_product("detection.first", 600_000_000, candidate());
        let first_pick = station_product("pick.first", 700_000_000, pick());
        let mut second_candidate = candidate();
        second_candidate.candidate_id = "candidate.second".to_owned();
        second_candidate.stream.contributing_sources = vec!["FDSN:XF_DEMO_00_H_H_E".to_owned()];
        second_candidate.first_crossing_utc = utc(420_000_000);
        let second_detection = station_product("detection.second", 620_000_000, second_candidate);
        let mut second_pick_payload = pick();
        second_pick_payload.pick_id = "pick.second".to_owned();
        second_pick_payload.candidate_id = "candidate.second".to_owned();
        second_pick_payload.onset_utc = utc(470_000_000);
        let second_pick = station_product("pick.second", 720_000_000, second_pick_payload);

        let forward = project_markers(
            &[first_detection.clone(), second_detection.clone()],
            &[first_pick.clone(), second_pick.clone()],
        );
        let reverse = project_markers(
            &[second_detection, first_detection],
            &[second_pick, first_pick],
        );
        assert_eq!(forward, reverse);
    }

    #[test]
    fn markers_outside_a_lane_window_are_omitted_instead_of_pinned_to_an_edge() {
        let projection = exact_projection();
        let mut viewport = viewport_for("FDSN:XF_DEMO_00_H_H_Z");
        viewport.requested_start_unix_nanos = ORIGIN + 500_000_000;
        viewport.returned_start_unix_nanos = ORIGIN + 500_000_000;
        let trace = || Trace {
            canonical_source: &viewport.canonical_source,
            viewport: &viewport,
        };
        assert!(
            projection
                .visible_for(&trace(), Some(ORIGIN + 800_000_000))
                .is_empty()
        );
        let with_markers = build(
            &[trace()],
            &projection,
            Rect::new(0.0, 0.0, 800.0, 200.0),
            Some(ORIGIN + 800_000_000),
            None,
        );
        let without_markers = build(
            &[trace()],
            &MarkerProjection::default(),
            Rect::new(0.0, 0.0, 800.0, 200.0),
            Some(ORIGIN + 800_000_000),
            None,
        );
        assert_eq!(with_markers.commands(), without_markers.commands());
    }

    #[test]
    fn marker_shapes_uncertainty_and_withdrawal_survive_without_colour() {
        let detection = station_product("detection.exact", 600_000_000, candidate());
        let p_pick = station_product("pick.p", 700_000_000, pick());
        let mut s = pick();
        s.pick_id = "pick.s".to_owned();
        s.family = PhaseFamily::S;
        s.onset_utc = utc(500_000_000);
        let s_pick = station_product("pick.s", 710_000_000, s);
        let mut indeterminate = pick();
        indeterminate.pick_id = "pick.indeterminate".to_owned();
        indeterminate.family = PhaseFamily::Indeterminate;
        indeterminate.onset_utc = utc(550_000_000);
        indeterminate.uncertainty = OnsetUncertainty::Unavailable;
        let indeterminate_pick = station_product("pick.indeterminate", 720_000_000, indeterminate);
        let mut retracted = pick();
        retracted.pick_id = "pick.retracted".to_owned();
        retracted.onset_utc = utc(580_000_000);
        retracted.state = PickState::Retracted;
        retracted.state_reason = Some("fixture withdrawal".to_owned());
        let retracted_pick = station_product("pick.retracted", 730_000_000, retracted);
        let projection = project_markers(
            &[detection],
            &[p_pick, s_pick, indeterminate_pick, retracted_pick],
        );
        let viewport = viewport_for("FDSN:XF_DEMO_00_H_H_Z");
        let trace = Trace {
            canonical_source: &viewport.canonical_source,
            viewport: &viewport,
        };
        let scene = build(
            &[trace],
            &projection,
            Rect::new(0.0, 0.0, 800.0, 200.0),
            Some(ORIGIN + 800_000_000),
            None,
        );

        assert!(scene.commands().iter().any(|command| matches!(
            command,
            Command::Polyline { points, colour, .. }
                if *colour == map::PHASE_P && points.len() == 4
        )));
        assert!(scene.commands().iter().any(|command| matches!(
            command,
            Command::Polyline { points, colour, .. }
                if *colour == map::PHASE_S && points.len() == 5
        )));
        assert!(scene.commands().iter().any(|command| matches!(
            command,
            Command::Polyline { colour, .. } if *colour == status::FAIL
        )));
        assert!(scene.commands().iter().any(|command| matches!(
            command,
            Command::FilledRect { colour, alpha, .. }
                if *colour == map::PHASE_P && (*alpha - 0.14).abs() < f32::EPSILON
        )));
        let frame = rasterize(&scene);
        // Set `UPDATE_WAVEFORM_MARKER_REVIEW=1` to write a reviewable PPM under
        // `target/waveform-marker-review` before accepting a deliberate hash
        // change. The environment switch never weakens the assertion.
        write_marker_review_if_requested(&frame);
        assert_eq!(
            frame.digest(),
            15_528_547_110_244_159_359,
            "the deterministic marker reference frame changed; review before updating"
        );
    }

    fn painted_text(output: &egui::FullOutput, value: &str) -> Option<egui::Rect> {
        output.shapes.iter().find_map(|clipped| {
            if let egui::epaint::Shape::Text(text) = &clipped.shape
                && text.galley.job.text == value
            {
                let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                clipped.clip_rect.contains_rect(rect).then_some(rect)
            } else {
                None
            }
        })
    }

    const NAVIGATION_FOOTER: &str =
        "SESSION authored-navigation-fixture · synthetic fixture · raw counts as admitted";

    fn draw_navigation_fixture(
        ctx: &egui::Context,
        size: egui::Vec2,
        traces: &[Trace<'_>],
        selected: &mut Option<String>,
        reveal: &mut bool,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    super::show(
                        ui,
                        traces,
                        &MarkerProjection::default(),
                        TimeScope::Replay(Some(ORIGIN + 800_000_000)),
                        selected,
                        reveal,
                        Some(NAVIGATION_FOOTER),
                    );
                });
                assert!(crate::pressed_actions(ctx, None).is_empty());
            },
        )
    }

    #[test]
    fn selected_late_lane_and_provenance_footer_remain_readable_without_overlap() {
        let viewports: Vec<_> = (0..18)
            .map(|index| viewport_for(&format!("FDSN:XF_DEMO_{index:02}_H_H_Z")))
            .collect();
        let traces: Vec<_> = viewports
            .iter()
            .map(|viewport| Trace {
                canonical_source: &viewport.canonical_source,
                viewport,
            })
            .collect();
        let last = &viewports.last().unwrap().canonical_source;
        for size in [egui::vec2(768.0, 480.0), egui::vec2(560.0, 320.0) / 1.5] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            let mut selected = Some(last.clone());
            let mut reveal = true;
            drop(draw_navigation_fixture(
                &ctx,
                size,
                &traces[..17],
                &mut selected,
                &mut reveal,
                vec![],
            ));
            assert!(reveal, "navigation intent must wait for its exact viewport");
            drop(draw_navigation_fixture(
                &ctx,
                size,
                &traces,
                &mut selected,
                &mut reveal,
                vec![],
            ));
            assert!(!reveal);
            let output =
                draw_navigation_fixture(&ctx, size, &traces, &mut selected, &mut false, vec![]);
            let lane = painted_text(&output, last)
                .expect("selected original channel is painted inside the lane clip");
            let provenance = painted_text(&output, NAVIGATION_FOOTER)
                .expect("original session provenance is painted inside the footer clip");
            assert!(
                lane.bottom() < provenance.top(),
                "lane label overlaps footer at {size:?}"
            );
            assert_eq!(selected.as_ref(), Some(last));
            // Real wheel input must remain effective after navigation reveals
            // the selected channel; an unchanged selection must not snap back.
            drop(draw_navigation_fixture(
                &ctx,
                size,
                &traces,
                &mut selected,
                &mut false,
                vec![
                    egui::Event::PointerMoved(lane.center()),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0.0, 240.0),
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            ));
            for _ in 0..4 {
                drop(draw_navigation_fixture(
                    &ctx,
                    size,
                    &traces,
                    &mut selected,
                    &mut false,
                    vec![],
                ));
            }
            let scrolled =
                draw_navigation_fixture(&ctx, size, &traces, &mut selected, &mut false, vec![]);
            assert!(
                painted_text(&scrolled, last).is_none(),
                "manual scroll was reset at {size:?}"
            );
            assert_eq!(painted_text(&scrolled, NAVIGATION_FOOTER), Some(provenance));
            assert_eq!(selected.as_ref(), Some(last));
            // Reopening this same original channel is a new navigation intent.
            reveal = true;
            drop(draw_navigation_fixture(
                &ctx,
                size,
                &traces,
                &mut selected,
                &mut reveal,
                vec![],
            ));
            assert!(!reveal);
            let reopened = draw_navigation_fixture(
                &ctx,
                size,
                &traces,
                &mut selected,
                &mut reveal,
                vec![egui::Event::PointerGone],
            );
            assert!(painted_text(&reopened, last).is_some());
        }
    }

    #[test]
    fn keyboard_focus_reveals_later_original_lanes_without_replaying() {
        let viewports: Vec<_> = (0..18)
            .map(|index| viewport_for(&format!("FDSN:XF_DEMO_{index:02}_H_H_Z")))
            .collect();
        let traces: Vec<_> = viewports
            .iter()
            .map(|viewport| Trace {
                canonical_source: &viewport.canonical_source,
                viewport,
            })
            .collect();
        let last = &viewports.last().unwrap().canonical_source;
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let size = egui::vec2(768.0, 480.0);
        let mut selected = None;
        let key = |key| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let mut reached = false;
        for index in 0..48 {
            let events = if index < 2 {
                vec![]
            } else {
                vec![key(egui::Key::Tab)]
            };
            let output =
                draw_navigation_fixture(&ctx, size, &traces, &mut selected, &mut false, events);
            let tree = output.platform_output.accesskit_update.as_ref().unwrap();
            if tree.nodes.iter().any(|(id, node)| {
                *id == tree.focus && node.label().is_some_and(|label| label.contains(last))
            }) {
                let settled =
                    draw_navigation_fixture(&ctx, size, &traces, &mut selected, &mut false, vec![]);
                assert!(
                    painted_text(&settled, last).is_some(),
                    "focused original channel is clipped"
                );
                drop(draw_navigation_fixture(
                    &ctx,
                    size,
                    &traces,
                    &mut selected,
                    &mut false,
                    vec![key(egui::Key::Space)],
                ));
                assert_eq!(
                    selected.as_ref(),
                    Some(last),
                    "Space must select the focused original channel"
                );
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab never reached the last original channel");
    }

    #[test]
    fn clicking_a_painted_lane_requests_keyboard_focus() {
        let projection = exact_projection();
        let viewport = viewport_for("FDSN:XF_DEMO_00_H_H_Z");
        let ctx = egui::Context::default();
        let mut selected = None;

        fn run_frame(
            ctx: &egui::Context,
            input: egui::RawInput,
            viewport: &WaveformViewport,
            projection: &MarkerProjection,
            selected: &mut Option<String>,
        ) -> (egui::Pos2, egui::Id, Option<egui::Rect>) {
            let mut result = None;
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(800.0, 200.0));
                    let available = ui.available_rect_before_wrap();
                    let click = available.min + egui::vec2(20.0, 20.0);
                    let expected_id = ui
                        .id()
                        .with(("waveform-lane", viewport.canonical_source.as_str()));
                    let focused_rect = interact_lanes(
                        ui,
                        available,
                        &[Trace {
                            canonical_source: &viewport.canonical_source,
                            viewport,
                        }],
                        projection,
                        TimeScope::Replay(Some(ORIGIN + 800_000_000)),
                        selected,
                    );
                    result = Some((click, expected_id, focused_rect));
                });
            });
            drop(output);
            result.expect("the central panel runs")
        }

        let (click, expected_id, _) = run_frame(
            &ctx,
            egui::RawInput::default(),
            &viewport,
            &projection,
            &mut selected,
        );
        let press = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(click),
                egui::Event::PointerButton {
                    pos: click,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::default(),
                },
            ],
            ..egui::RawInput::default()
        };
        let _pressed = run_frame(&ctx, press, &viewport, &projection, &mut selected);
        let release = egui::RawInput {
            events: vec![
                egui::Event::PointerMoved(click),
                egui::Event::PointerButton {
                    pos: click,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::default(),
                },
            ],
            ..egui::RawInput::default()
        };
        let (_, released_id, focused_rect) =
            run_frame(&ctx, release, &viewport, &projection, &mut selected);

        assert_eq!(selected.as_deref(), Some("FDSN:XF_DEMO_00_H_H_Z"));
        assert_eq!(released_id, expected_id);
        assert_eq!(ctx.memory(|memory| memory.focused()), Some(expected_id));
        assert!(
            focused_rect.is_some(),
            "focused lanes must return a focus ring"
        );
    }

    #[test]
    fn a_lane_scales_to_what_it_was_sent() {
        let exact = viewport(Reduction::ExactSamples);
        let (low, high) = extremes(&exact);
        assert!((low - 0.0).abs() < f64::EPSILON);
        assert!((high - 99.0).abs() < f64::EPSILON);

        let reduced = viewport(Reduction::MinMaxEnvelope);
        let (low, high) = extremes(&reduced);
        // The envelope's own extremes, not the midpoints'.
        assert!((low + 19.0).abs() < f64::EPSILON);
        assert!((high - 19.0).abs() < f64::EPSILON);
    }

    #[test]
    fn lanes_stack_without_overlapping() {
        assert!((lane_top(0) - 0.0).abs() < f32::EPSILON);
        assert!(lane_top(1) > lane_top(0));
        assert!(lane_top(2) - lane_top(1) - (lane_top(1) - lane_top(0)) < 0.001);
        // Three components need three lanes' height, with two gaps and no
        // trailing one.
        assert!(required_height(3) > required_height(2));
        assert!((required_height(0) - 0.0).abs() < f32::EPSILON);
    }
}
