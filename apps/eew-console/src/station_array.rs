//! Station inventory, component comparison and the map's trace inspector.
use crate::{Console, View, projection::Projected, waveform_view};
use eew_backend::{Reduction, WaveformViewport};
use eew_products::geometry::GeoPoint;
use egui::{Align2, Color32, FontId, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, serde::Deserialize)]
pub(super) struct Epoch {
    source: String,
    latitude: f64,
    longitude: f64,
    start_unix_nanos: i64,
    end_exclusive_unix_nanos: i64,
    // Missing or malformed provenance leaves older geography usable for raw traces.
    #[serde(default)]
    snapshot_sha256: serde_json::Value,
    #[serde(default)]
    epoch_sha256: serde_json::Value,
}
impl Epoch {
    pub(super) fn position(&self) -> Option<GeoPoint> {
        GeoPoint::new(self.latitude, self.longitude, 0.).ok()
    }
    fn includes(&self, time: Option<i64>) -> bool {
        time.is_none_or(|t| self.start_unix_nanos <= t && t < self.end_exclusive_unix_nanos)
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Station {
    pub key: String,
    pub name: String,
    pub channels: Vec<String>,
    pub location: Option<GeoPoint>,
    conflicted: bool,
}
impl Station {
    fn add_position(&mut self, point: GeoPoint) {
        if self.conflicted {
            return;
        }
        if self.location.is_some_and(|p| {
            p.latitude_deg() != point.latitude_deg() || p.longitude_deg() != point.longitude_deg()
        }) {
            self.location = None;
            self.conflicted = true;
        } else {
            self.location = Some(point);
        }
    }
}
/// Keep location and instrument family in the grouping key. Unknown source
/// conventions stay intact so two different instruments never share a trace.
fn identity(source: &str) -> (String, String, String) {
    if let Some(id) = source.strip_prefix("FDSN:") {
        let parts: Vec<_> = id.split('_').collect();
        if parts.len() == 6 || parts.len() == 4 {
            let family = parts[3..].join("");
            if family.is_ascii() && family.len() >= 2 {
                let location = if parts[2].is_empty() { "--" } else { parts[2] };
                let station = format!("{}.{}", parts[0], parts[1]);
                let key = format!("{station}.{location}.{}", &family[..family.len() - 1]);
                return (key, station, family);
            }
        }
    }
    (source.to_owned(), source.to_owned(), source.to_owned())
}
pub(super) fn short_channel(source: &str) -> String {
    identity(source).2
}
fn axis(source: &str) -> char {
    short_channel(source).chars().last().unwrap_or('?')
}
pub(super) fn sort_channels(channels: &mut [String]) {
    channels
        .sort_by_cached_key(|source| (identity(source).0, channel_order(source).0, source.clone()));
}
fn channel_order(source: &str) -> (u8, &str) {
    (
        match axis(source) {
            'Z' => 0,
            'N' => 1,
            'E' => 2,
            '1' => 3,
            '2' => 4,
            _ => 5,
        },
        source,
    )
}
fn add_channel<'a>(map: &'a mut BTreeMap<String, Station>, source: &str) -> &'a mut Station {
    let (key, name, _) = identity(source);
    let station = map.entry(key.clone()).or_insert_with(|| Station {
        key,
        name,
        ..Station::default()
    });
    if !station.channels.iter().any(|s| s == source) {
        station.channels.push(source.to_owned());
    }
    station
}
pub(super) fn stations(projected: &Projected, time: Option<i64>) -> Vec<Station> {
    let mut result = BTreeMap::new();
    for source in projected.session_channels() {
        add_channel(&mut result, &source);
    }
    for epoch in &projected.channel_geography {
        if epoch.includes(time)
            && let Some(point) = epoch.position()
        {
            add_channel(&mut result, &epoch.source).add_position(point);
        }
    }
    for health in projected.live_station_healths() {
        for source in &health.configured_sources {
            add_channel(&mut result, source);
        }
        for ch in &health.channels {
            let s = add_channel(&mut result, &ch.canonical_source);
            if let Ok(p) = GeoPoint::new(ch.latitude_degrees, ch.longitude_degrees, 0.) {
                s.add_position(p);
            }
        }
    }
    for motion in projected.station_motion() {
        for input in &motion.payload.inputs {
            let station = add_channel(&mut result, &input.canonical_source);
            if let Some(point) = motion.payload.location {
                station.add_position(point);
            }
        }
    }
    for obs in projected.stations() {
        let named = result.values().any(|s| {
            s.name == obs.station_id
                && s.location.is_some_and(|p| {
                    p.latitude_deg() == obs.location.latitude_deg()
                        && p.longitude_deg() == obs.location.longitude_deg()
                })
        });
        if !named {
            result
                .entry(obs.station_id.clone())
                .or_insert_with(|| Station {
                    key: obs.station_id.clone(),
                    name: obs.station_id.clone(),
                    ..Station::default()
                })
                .add_position(obs.location);
        }
    }
    for station in result.values_mut() {
        station
            .channels
            .sort_by(|a, b| channel_order(a).cmp(&channel_order(b)));
    }
    result.into_values().collect()
}

/// Joins the raw archive instrument to a unique motion product on the same cut.
/// A raw source with two active epochs cannot identify an original observation.
pub(super) fn current_archive_motion<'a>(
    projected: &'a Projected,
    station: &Station,
    replay_utc: i64,
) -> Option<&'a eew_protocol::OpaqueId> {
    let mut matching = projected.station_motion().iter().filter(|motion| {
        !motion.payload.inputs.is_empty()
            && motion.payload.inputs.iter().all(|input| {
                if !station.channels.contains(&input.canonical_source) {
                    return false;
                }
                let mut epochs = projected.channel_geography.iter().filter(|epoch| {
                    epoch.source == input.canonical_source && epoch.includes(Some(replay_utc))
                });
                let Some(epoch) = epochs.next() else {
                    return false;
                };
                epochs.next().is_none()
                    && epoch.position().is_some()
                    && epoch.snapshot_sha256.as_str()
                        == Some(input.metadata_snapshot_sha256.as_str())
                    && epoch.epoch_sha256.as_str() == Some(input.metadata_epoch_sha256.as_str())
            })
    });
    let motion = matching.next()?;
    matching.next().is_none().then_some(&motion.product_id)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Coverage {
    Unknown,
    Available,
    Partial,
    Gap,
}
pub(super) fn raw_view<'a>(p: &'a Projected, source: &str) -> Option<&'a WaveformViewport> {
    p.viewport(source)
        .filter(|v| waveform_view::drawn_from_counts(v))
}
fn known_sample(v: &WaveformViewport, t: i64) -> Option<bool> {
    if t < v.requested_start_unix_nanos || t >= v.requested_end_exclusive_unix_nanos {
        return None;
    }
    Some(
        t >= v.returned_start_unix_nanos
            && t < v.returned_end_exclusive_unix_nanos
            && v.input_sample_count > 0
            && !v
                .gaps
                .iter()
                .any(|g| g.start_unix_nanos <= t && t < g.end_exclusive_unix_nanos),
    )
}
pub(super) fn coverage(station: &Station, projected: &Projected, time: Option<i64>) -> Coverage {
    let Some(time) = time else {
        return Coverage::Unknown;
    };
    if station.channels.is_empty() {
        return Coverage::Unknown;
    }
    let states: Vec<_> = station
        .channels
        .iter()
        .map(|s| raw_view(projected, s).and_then(|v| known_sample(v, time)))
        .collect();
    if states.iter().any(Option::is_none) {
        return Coverage::Unknown;
    }
    let count = states.iter().filter(|v| **v == Some(true)).count();
    if count == 0 {
        Coverage::Gap
    } else if count == states.len() {
        Coverage::Available
    } else {
        Coverage::Partial
    }
}

fn latest_live_sample_end(projected: &Projected, retained_support: bool) -> Option<i64> {
    if retained_support {
        return projected
            .live_waveform_channels()
            .iter()
            .map(|channel| channel.end_exclusive_utc.unix_nanos())
            .max();
    }
    projected
        .live_station_healths()
        .flat_map(|health| &health.channels)
        .map(|channel| channel.sample_end_utc.unix_nanos())
        .max()
}

#[derive(Default)]
pub(super) struct Array {
    pub ready: bool,
    pub station: Option<String>,
    instrument_record: Option<String>,
    observations: bool,
    filter: String,
    axis: Option<char>,
    list_hidden: bool,
    page: usize,
    span_seconds: Option<i64>,
    range_anchor: Option<i64>,
    local_time: Option<i64>,
    live_window: Option<(Instant, (i64, i64))>,
}
impl Array {
    pub(super) fn set_inspection_time(&mut self, time: Option<i64>) {
        self.local_time = time;
    }
    pub(super) fn clear_cursor(&mut self) {
        self.local_time = None;
    }
    pub(super) fn reset_session(&mut self) {
        self.station = None;
        self.instrument_record = None;
        self.ready = false;
        self.local_time = None;
        self.range_anchor = None;
        self.live_window = None;
        self.page = 0;
    }

    fn live_waveform_window(
        &mut self,
        projected: &Projected,
        retained_support: bool,
        now: Instant,
    ) -> Option<(i64, i64)> {
        let end = latest_live_sample_end(projected, retained_support)?;
        let span = self.span_seconds.unwrap_or(30) * 1_000_000_000;
        let latest = (end.saturating_sub(span), end);
        if let Some((since, prior)) = self.live_window
            && prior != latest
            && now.saturating_duration_since(since) < crate::requests::LIVE_REFRESH_INTERVAL
        {
            return Some(prior);
        }
        if self.live_window.is_none_or(|old| old.1 != latest) {
            self.live_window = Some((now, latest));
        }
        Some(latest)
    }

    fn live_window_repaint_after(
        &self,
        projected: &Projected,
        retained_support: bool,
        now: Instant,
    ) -> Option<Duration> {
        let (since, prior) = self.live_window?;
        latest_live_sample_end(projected, retained_support)
            .filter(|end| *end != prior.1)
            .map(|_| {
                crate::requests::LIVE_REFRESH_INTERVAL
                    .saturating_sub(now.saturating_duration_since(since))
            })
    }
}

pub(super) fn admit_traces(
    console: &mut Console,
    sources: &[String],
    width: f32,
    window: (i64, i64),
    ctx: &egui::Context,
) {
    if sources.is_empty() || window.1 <= window.0 {
        return;
    }
    if console.projected.is_live_shadow() && !console.backend.waveform_viewport_supported {
        return;
    }
    if let Some(delay) = console.array.live_window_repaint_after(
        &console.projected,
        console.backend.live_waveform_support_advertised,
        Instant::now(),
    ) {
        ctx.request_repaint_after(delay);
    }
    let wanted = console.requests.display_filter;
    if console.requests.viewports(
        &console.client,
        &console.backend,
        sources,
        window,
        crate::nanos_points(width.clamp(96., 1600.)),
        |source, points| {
            (
                console.projected.viewport(source).is_some_and(|v| {
                    (
                        v.requested_start_unix_nanos,
                        v.requested_end_exclusive_unix_nanos,
                    ) == window
                        && v.envelope_bin_count.is_none_or(|n| n >= points)
                        && waveform_view::matches_display_filter(v, wanted)
                }),
                console
                    .projected
                    .live_waveform_channel(source)
                    .map(|c| c.retained_revision),
            )
        },
    ) {
        ctx.request_repaint_after(Duration::from_millis(80));
    }
}
pub(super) fn window(console: &mut Console, now: Instant) -> Option<(i64, i64)> {
    if console.projected.is_live_shadow() {
        return console.array.live_waveform_window(
            &console.projected,
            console.backend.live_waveform_support_advertised,
            now,
        );
    }
    let (a, b) = console.waveform_window();
    if console.projected.session().is_none() || b <= a {
        return None;
    }
    let Some(span) = console
        .array
        .span_seconds
        .map(|s| s * 1_000_000_000)
        .filter(|s| *s < b - a)
    else {
        return Some((a, b));
    };
    let t = *console.array.range_anchor.get_or_insert_with(|| {
        console
            .array
            .local_time
            .or_else(|| waveform_view::replay_cursor(&console.backend, false))
            .unwrap_or(a)
    });
    let begin = t.saturating_sub(span / 2).clamp(a, b - span);
    Some((begin, begin + span))
}

pub(super) fn time_label(t: i64) -> String {
    let s = t.div_euclid(1_000_000_000).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}
pub(super) fn component_color(code: &str, dark: bool) -> Color32 {
    let c = match (axis(code), dark) {
        ('Z', false) => [45, 79, 127],
        ('N' | '1', false) => [38, 107, 99],
        ('E' | '2', false) => [129, 81, 51],
        ('Z', true) => [146, 214, 197],
        ('N' | '1', true) => [232, 179, 136],
        ('E' | '2', true) => [152, 183, 224],
        (_, false) => [75, 82, 83],
        (_, true) => [186, 203, 196],
    };
    Color32::from_rgb(c[0], c[1], c[2])
}
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "Only a relative fraction is narrowed to display coordinates. Time subtraction remains exact in i128."
)]
pub(super) fn fraction(t: i64, a: i64, b: i64) -> f32 {
    ((i128::from(t) - i128::from(a)) as f64 / (i128::from(b) - i128::from(a)).max(1) as f64) as f32
}
fn tick_step(span: i64) -> i64 {
    let target = span.max(1) / 4;
    [
        100_000_000,
        500_000_000,
        1_000_000_000,
        5_000_000_000,
        10_000_000_000,
        30_000_000_000,
        60_000_000_000,
        300_000_000_000,
        3_600_000_000_000,
    ]
    .into_iter()
    .find(|s| *s >= target)
    .unwrap_or(target.max(1))
}
pub(super) fn ticks(a: i64, b: i64) -> impl Iterator<Item = i64> {
    let step = tick_step(b.saturating_sub(a));
    let first = a.saturating_add((step - a.rem_euclid(step)).rem_euclid(step));
    (0..8)
        .map(move |i| first.saturating_add(i * step))
        .take_while(move |x| *x <= b)
}
pub(super) fn hatch(p: &egui::Painter, rect: Rect, dark: bool) {
    if !rect.is_positive() {
        return;
    }
    let painter = p.with_clip_rect(p.clip_rect().intersect(rect));
    painter.rect_filled(
        rect,
        0.,
        if dark {
            Color32::from_rgb(44, 55, 57)
        } else {
            Color32::from_rgb(222, 227, 217)
        },
    );
    let mut x = rect.left() - rect.height();
    while x < rect.right() {
        painter.line_segment(
            [pos2(x, rect.bottom()), pos2(x + rect.height(), rect.top())],
            Stroke::new(
                0.65_f32,
                if dark {
                    Color32::from_rgb(62, 75, 74)
                } else {
                    Color32::from_rgb(170, 183, 171)
                },
            ),
        );
        x += 8.;
    }
}
pub(super) fn amplitude(value: f64) -> String {
    let abs = value.abs();
    if abs >= 1_000_000. {
        format!("{:.2}M", value / 1_000_000.)
    } else if abs >= 10_000. {
        format!("{:.1}k", value / 1000.)
    } else if value.fract() == 0. || abs >= 1000. {
        format!("{value:.0}")
    } else if abs < 0.001 {
        format!("{value:.2e}")
    } else {
        format!("{value:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Viewport width is bounded to 1600 display bins. Amplitude and pointer positions are converted only at the rendering boundary."
)]
pub(super) fn trace(
    ui: &mut Ui,
    source: &str,
    viewport: Option<&WaveformViewport>,
    window: Option<(i64, i64)>,
    cursor: Option<i64>,
    height: f32,
    header: Option<Rect>,
) -> Option<i64> {
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width().max(12.), height.max(18.)),
        Sense::click_and_drag(),
    );
    if !ui.is_rect_visible(rect) {
        return None;
    }

    let dark = ui.visuals().dark_mode;
    let secondary = crate::theme::paint(eew_viz::tokens::neutral::TEXT_SECONDARY);
    let p = ui.painter_at(rect);
    p.rect_filled(
        rect,
        0.,
        if dark {
            Color32::from_rgb(24, 36, 38)
        } else {
            Color32::from_rgb(248, 249, 243)
        },
    );
    let message = |text: &str| {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(11.),
            secondary,
        );
    };
    let Some((a, b)) = window else {
        message("No sample window");
        return None;
    };
    if b <= a {
        return None;
    }
    let x = |t| rect.left() + fraction(t, a, b) * rect.width();
    for tick in ticks(a, b) {
        p.vline(
            x(tick),
            rect.y_range(),
            Stroke::new(
                0.6_f32,
                if dark {
                    Color32::from_rgb(56, 70, 70)
                } else {
                    Color32::from_rgb(203, 212, 202)
                },
            ),
        );
    }
    if let Some(v) = viewport
        .filter(|v| v.requested_end_exclusive_unix_nanos > a && v.requested_start_unix_nanos < b)
    {
        for gap in &v.gaps {
            let l = x(gap.start_unix_nanos.max(a));
            let r = x(gap.end_exclusive_unix_nanos.min(b));
            if r > l {
                hatch(
                    &p,
                    Rect::from_min_max(pos2(l, rect.top()), pos2(r, rect.bottom())),
                    dark,
                );
            }
        }
        // A display filter's first second after a restart is still settling.
        for span in v.display_filter.iter().flat_map(|f| &f.warmup_spans) {
            let l = x(span.start_unix_nanos.max(a));
            let r = x(span.end_exclusive_unix_nanos.min(b));
            if r > l {
                p.rect_filled(
                    Rect::from_min_max(pos2(l, rect.top()), pos2(r, rect.bottom())),
                    0.,
                    waveform_view::settling_fill(),
                );
            }
        }
        let columns = sample_columns(v, a, b, (rect.width().ceil() as usize).clamp(1, 1600));
        let range = columns
            .iter()
            .flatten()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), &(lo, hi)| {
                (l.min(lo), h.max(hi))
            });
        if range.0.is_finite() {
            // The header below reports the values sent; only drawing uses the
            // drawn (for a ratio, logarithmic) range.
            let drawn = waveform_view::drawn_range(v, range);
            let dy = (drawn.1 - drawn.0).max(1.);
            let y = |n: f64| {
                let fraction = ((waveform_view::drawn_value(v, n) - drawn.0) / dy).clamp(0., 1.);
                rect.bottom() - 2. - fraction as f32 * (rect.height() - 4.)
            };
            let colour = component_color(source, dark);
            let step = rect.width() / columns.len() as f32;
            match v.reduction {
                Reduction::ExactSamples => {
                    let mut run = Vec::new();
                    let stroke = Stroke::new(1_f32, colour);
                    let flush = |run: &mut Vec<egui::Pos2>| {
                        if run.len() == 1 {
                            p.circle_filled(run[0], 1., colour);
                        } else if !run.is_empty() {
                            p.add(egui::Shape::line(std::mem::take(run), stroke));
                        }
                        run.clear();
                    };
                    waveform_view::exact_samples(v, |t, value, break_before| {
                        if break_before {
                            flush(&mut run);
                        }
                        if t >= a && t < b {
                            run.push(pos2(x(t), y(value)));
                        }
                    });
                    flush(&mut run);
                }
                Reduction::MinMaxEnvelope => {
                    let mut mesh = egui::Mesh::default();
                    for (i, column) in columns.iter().enumerate() {
                        if let Some((lo, hi)) = column {
                            let left = rect.left() + i as f32 * step;
                            let top = y(*hi);
                            let bottom = y(*lo);
                            let extra =
                                ((1.5 / ui.ctx().pixels_per_point()) - (bottom - top)).max(0.) / 2.;
                            mesh.add_colored_rect(
                                Rect::from_min_max(
                                    pos2(left, top - extra),
                                    pos2(left + step, bottom + extra),
                                ),
                                colour,
                            );
                        }
                    }
                    p.add(egui::Shape::mesh(mesh));
                }
            }
            if let Some(header) = header.filter(|r| r.width() > 82.) {
                let label = format!(
                    "{} – {} {}",
                    amplitude(range.0),
                    amplitude(range.1),
                    waveform_view::values_label(v)
                );
                let painter = ui.painter_at(header);
                let galley = painter.layout_no_wrap(label, FontId::monospace(10.), secondary);
                if galley.size().x <= header.width() {
                    painter.galley(
                        pos2(
                            header.right() - galley.size().x,
                            header.center().y - galley.size().y / 2.,
                        ),
                        galley,
                        secondary,
                    );
                }
            }
        } else {
            message("No samples in this time window");
        }
    } else {
        message(if viewport.is_some() {
            "Outside returned window"
        } else {
            "No trace received"
        });
    }
    if let Some(t) = cursor.filter(|t| a <= *t && *t < b) {
        p.vline(
            x(t),
            rect.y_range(),
            Stroke::new(
                1_f32,
                if dark {
                    Color32::from_rgb(242, 185, 117)
                } else {
                    Color32::from_rgb(161, 86, 42)
                },
            ),
        );
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            1.,
            ui.visuals().selection.stroke,
            egui::StrokeKind::Inside,
        );
        let key = ui.input_mut(|i| {
            for (key, step) in [
                (egui::Key::ArrowLeft, -1),
                (egui::Key::ArrowRight, 1),
                (egui::Key::Enter, 0),
                (egui::Key::Space, 0),
            ] {
                if i.consume_key(egui::Modifiers::NONE, key) {
                    return Some(step);
                }
            }
            None
        });
        if let Some(step) = key {
            let delta = b.saturating_sub(a);
            return Some(
                cursor
                    .unwrap_or(a.saturating_add(delta / 2))
                    .saturating_add(i64::from(step) * (delta / 100).max(1))
                    .clamp(a, b - 1),
            );
        }
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Other,
            true,
            format!(
                "{source} · {} to {} UTC · {}",
                time_label(a),
                time_label(b),
                viewport.map_or_else(|| "no samples".to_owned(), waveform_view::values_label)
            ),
        )
    });
    if (response.clicked() || response.dragged())
        && let Some(pt) = response.interact_pointer_pos()
    {
        return Some(
            i64::try_from(
                i128::from(a)
                    + ((i128::from(b) - i128::from(a)) as f64
                        * f64::from(((pt.x - rect.left()) / rect.width()).clamp(0., 1.)))
                    .round() as i128,
            )
            .unwrap_or(b)
            .clamp(a, b.saturating_sub(1)),
        );
    }
    None
}

fn sample_columns(v: &WaveformViewport, a: i64, b: i64, count: usize) -> Vec<Option<(f64, f64)>> {
    let mut columns = vec![None; count];
    let span = i128::from(b) - i128::from(a);
    if span <= 0 || count == 0 {
        return columns;
    }
    let pixels = i128::try_from(count).unwrap_or(i128::MAX);
    let mut add = |start: i64, end: i64, low: f64, high: f64| {
        let left = start.max(a);
        let right = end.min(b);
        if left >= right || !low.is_finite() || !high.is_finite() {
            return;
        }
        let px = |t: i64| (i128::from(t) - i128::from(a)) * pixels;
        let first = usize::try_from(px(left) / span).unwrap_or(count);
        let after = usize::try_from((px(right) + span - 1) / span)
            .unwrap_or(count)
            .min(count);
        for slot in &mut columns[first.min(after)..after] {
            let (lo, hi) = slot.unwrap_or((low, high));
            *slot = Some((f64::min(lo, low), f64::max(hi, high)));
        }
    };
    match v.reduction {
        Reduction::ExactSamples => {
            waveform_view::exact_samples(v, |t, value, _| add(t, t.saturating_add(1), value, value))
        }
        Reduction::MinMaxEnvelope => {
            for column in &v.columns {
                if column.sample_count == 0 {
                    continue;
                }
                let (start, end) = v.envelope_interval(column).unwrap_or((
                    column.start_unix_nanos,
                    column.start_unix_nanos.saturating_add(1),
                ));
                let mut next = start.max(v.returned_start_unix_nanos);
                let end = end.min(v.returned_end_exclusive_unix_nanos);
                let first = v
                    .gaps
                    .partition_point(|g| g.end_exclusive_unix_nanos <= next);
                for gap in v.gaps[first..]
                    .iter()
                    .take_while(|g| g.start_unix_nanos < end)
                {
                    add(
                        next,
                        end.min(gap.start_unix_nanos),
                        column.minimum,
                        column.maximum,
                    );
                    next = next.max(gap.end_exclusive_unix_nanos);
                }
                add(next, end, column.minimum, column.maximum);
            }
        }
    }
    columns
}

#[expect(
    clippy::cast_precision_loss,
    reason = "At most three station columns and the displayed instrument components divide the available screen width and height."
)]
pub(super) fn show(console: &mut Console, ui: &mut Ui, now: Instant) {
    let cursor = console.array.local_time.or_else(|| {
        waveform_view::replay_cursor(&console.backend, console.backend.replay_clock_stale_at(now))
    });
    let stations = stations(&console.projected, cursor);
    let wide = ui.available_width() > 660.;
    if wide && !console.array.list_hidden {
        egui::SidePanel::left("array station list")
            .resizable(true)
            .default_width(160.)
            .width_range(116.0..=290.)
            .show_inside(ui, |ui| {
                ui.strong("Stations");
                ui.add(
                    egui::TextEdit::singleline(&mut console.array.filter)
                        .hint_text("Filter stations")
                        .desired_width(f32::INFINITY),
                );
                egui::ScrollArea::vertical()
                    .id_salt("array names")
                    .show(ui, |ui| {
                        let filter = console.array.filter.to_lowercase();
                        for (index, s) in stations
                            .iter()
                            .enumerate()
                            .filter(|(_, s)| s.key.to_lowercase().contains(&filter))
                        {
                            if ui
                                .selectable_label(
                                    console.array.station.as_ref() == Some(&s.key),
                                    &s.key,
                                )
                                .clicked()
                            {
                                console.array.station = Some(s.key.clone());
                                console.array.page = index;
                            }
                        }
                    });
            });
    }
    let n = if ui.available_width() >= 720. {
        3
    } else if ui.available_width() >= 440. {
        2
    } else {
        1
    };
    if let Some(key) = console.array.station.as_ref()
        && let Some(i) = stations.iter().position(|s| s.key == *key)
        && !(console.array.page..console.array.page + n).contains(&i)
    {
        console.array.page = i / n * n;
    }
    console.array.page = console.array.page.min(stations.len().saturating_sub(1)) / n * n;
    ui.horizontal_wrapped(|ui| {
        if !wide {
            ui.menu_button("Stations", |ui| {
                ui.set_min_width(150.);
                egui::ScrollArea::vertical()
                    .max_height(210.)
                    .show(ui, |ui| {
                        for (i, s) in stations.iter().enumerate() {
                            if ui
                                .selectable_label(
                                    console.array.station.as_ref() == Some(&s.key),
                                    &s.key,
                                )
                                .clicked()
                            {
                                console.array.station = Some(s.key.clone());
                                console.array.page = i / n * n;
                                ui.close();
                            }
                        }
                    });
            });
        }
        if wide
            && ui
                .selectable_label(!console.array.list_hidden, "Station list")
                .clicked()
        {
            console.array.list_hidden = !console.array.list_hidden;
        }
        ui.strong("Component comparison");
        let selector = egui::ComboBox::from_id_salt("array component")
            .selected_text(
                console
                    .array
                    .axis
                    .map_or_else(|| "All components".into(), |c| c.to_string()),
            )
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut console.array.axis, None, "All components");
                let offered: std::collections::BTreeSet<_> = stations
                    .iter()
                    .flat_map(|s| s.channels.iter().map(|s| axis(s)))
                    .collect();
                for c in offered {
                    ui.selectable_value(&mut console.array.axis, Some(c), c.to_string());
                }
            });
        ui.ctx()
            .accesskit_node_builder(selector.response.id, |node| {
                node.set_label("Station array component")
            });
        let selector = egui::ComboBox::from_id_salt("array span")
            .selected_text(match console.array.span_seconds {
                Some(10) => "10 s",
                Some(60) => "60 s",
                _ => "Full window",
            })
            .show_ui(ui, |ui| {
                for (v, label) in [
                    (None, "Full window"),
                    (Some(60), "60 s"),
                    (Some(10), "10 s"),
                ] {
                    if ui
                        .selectable_value(&mut console.array.span_seconds, v, label)
                        .changed()
                    {
                        console.array.range_anchor = None;
                        console.array.live_window = None;
                    }
                }
            });
        ui.ctx()
            .accesskit_node_builder(selector.response.id, |node| {
                node.set_label("Station array time window")
            });
        if stations.len() > n {
            if ui
                .add_enabled(console.array.page > 0, egui::Button::new("Previous"))
                .clicked()
            {
                console.array.page = console.array.page.saturating_sub(n);
                console.array.station = None;
            }
            if ui
                .add_enabled(
                    console.array.page + n < stations.len(),
                    egui::Button::new("Next"),
                )
                .clicked()
            {
                console.array.page += n;
                console.array.station = None;
            }
        }
    });
    ui.separator();
    if stations.iter().all(|station| station.channels.is_empty()) {
        ui.horizontal_wrapped(|ui| {
            ui.label(if stations.is_empty() {
                "No station inventory received."
            } else {
                "This session has no waveform channels."
            });
            if console.backend.can_open_replay()
                && ui
                    .add_enabled(
                        !console.requests.opening_session(),
                        egui::Button::new("Open recording…"),
                    )
                    .clicked()
            {
                console.operator.open_recording = true;
            }
        });
        if stations.is_empty() {
            console.array.ready = console.backend.connection.is_current();
            return;
        }
    }
    let visible = &stations[console.array.page..(console.array.page + n).min(stations.len())];
    let window = window(console, now);
    let channels: Vec<_> = visible
        .iter()
        .flat_map(|s| s.channels.iter())
        .filter(|s| console.array.axis.is_none_or(|c| axis(s) == c))
        .cloned()
        .collect();
    if let Some(span) = window {
        admit_traces(
            console,
            &channels,
            ui.available_width() / visible.len() as f32,
            span,
            ui.ctx(),
        );
    }
    let wanted = console.requests.display_filter;
    console.array.ready = channels.is_empty()
        || channels.iter().all(|ch| {
            raw_view(&console.projected, ch)
                .is_some_and(|v| waveform_view::matches_display_filter(v, wanted))
        });
    let cursor = cursor.or_else(|| {
        console
            .projected
            .is_live_shadow()
            .then(|| window.map(|r| r.1 - 1))
            .flatten()
    });
    egui::TopBottomPanel::bottom("array time basis").show_inside(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            if let Some(t) = console.array.local_time {
                ui.monospace(format!("Inspection · {} UTC", time_label(t)));
                if ui.small_button("Follow data time").clicked() {
                    console.array.local_time = None;
                }
            } else if let Some(t) = cursor {
                ui.monospace(format!("{} UTC", time_label(t)));
            }
            waveform_view::display_filter_choice(ui, &mut console.requests.display_filter);
            ui.weak(format!(
                "Sample time · {} · independent channel scales",
                waveform_view::drawn_counts(console.requests.display_filter)
            ));
        });
    });
    let axis_filter = console.array.axis;
    let rows = visible
        .iter()
        .map(|s| {
            s.channels
                .iter()
                .filter(|s| console.array.axis.is_none_or(|c| axis(s) == c))
                .count()
        })
        .max()
        .unwrap_or(3)
        .max(1);
    let height = ((ui.available_height() - 115.) / rows as f32 - 30.).clamp(28., 205.);
    egui::ScrollArea::vertical()
        .id_salt("array plots")
        .show(ui, |ui| {
            ui.columns(visible.len(), |cols| {
                for (index, (col, station)) in cols.iter_mut().zip(visible).enumerate() {
                    if index > 0 {
                        let r = col.max_rect();
                        col.painter().vline(
                            r.left() - 3.,
                            r.top()..=r.top() + height * rows as f32 + 65.,
                            egui::Stroke::new(
                                0.6_f32,
                                crate::theme::paint(eew_viz::tokens::neutral::HAIRLINE),
                            ),
                        );
                    }
                    egui::Frame::new()
                        .inner_margin(egui::Margin::symmetric(5, 0))
                        .show(col, |col| {
                            col.push_id(&station.key, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(RichText::new(&station.name).strong().size(19.));
                                        if let Some(point) = station.location {
                                            ui.monospace(format!(
                                                "{:.3}°, {:.3}°",
                                                point.latitude_deg(),
                                                point.longitude_deg()
                                            ));
                                        } else {
                                            ui.weak("Position unavailable");
                                        }
                                    });
                                    if let Some(point) = station.location
                                        && ui.available_width() >= 70.
                                    {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let (r, hit) = ui.allocate_exact_size(
                                                    vec2(66., 43.),
                                                    Sense::click(),
                                                );
                                                if let Some(tx) = locator_transform(
                                                    point,
                                                    r,
                                                    ui.ctx().pixels_per_point(),
                                                ) {
                                                    let painter = ui.painter_at(r);
                                                    console.atlas.base(
                                                        &painter,
                                                        tx,
                                                        console.operator.dark,
                                                    );
                                                    console.atlas.roads(
                                                        &painter,
                                                        tx,
                                                        console.operator.dark,
                                                    );
                                                    crate::operator::symbol(
                                                        &painter,
                                                        r.center(),
                                                        coverage(
                                                            station,
                                                            &console.projected,
                                                            station_sample_time(
                                                                station,
                                                                &console.projected,
                                                                cursor,
                                                            ),
                                                        ),
                                                        false,
                                                        stale_receipt(
                                                            console,
                                                            station,
                                                            now,
                                                            ui.ctx(),
                                                        ),
                                                        console.operator.dark,
                                                    );
                                                }
                                                if hit.has_focus() {
                                                    ui.painter().rect_stroke(
                                                        r,
                                                        1.,
                                                        ui.visuals().selection.stroke,
                                                        egui::StrokeKind::Inside,
                                                    );
                                                }
                                                hit.widget_info(|| {
                                                    egui::WidgetInfo::labeled(
                                                        egui::WidgetType::Button,
                                                        true,
                                                        format!("Locate {}", station.name),
                                                    )
                                                });
                                                if hit
                                                    .on_hover_text("Open station on map")
                                                    .clicked()
                                                {
                                                    locate(console, station);
                                                }
                                            },
                                        );
                                    }
                                });
                                ui.separator();
                                if station.channels.is_empty() {
                                    ui.weak("Channel identity unavailable");
                                }
                                for source in station
                                    .channels
                                    .iter()
                                    .filter(|s| axis_filter.is_none_or(|c| axis(s) == c))
                                {
                                    ui.add_space(4.);
                                    let column_right = ui.max_rect().right();
                                    let header = ui
                                        .horizontal(|ui| {
                                            if ui
                                                .small_button(short_channel(source))
                                                .on_hover_text(source)
                                                .clicked()
                                            {
                                                console.selected_channel = Some(source.clone());
                                                console.live_waveform.select(source);
                                                console.reveal_waveform_channel = true;
                                                console.view = View::Waveforms;
                                            }
                                            if console.projected.is_live_shadow() {
                                                ui.weak(live_label(console, source, now, ui.ctx()));
                                            }
                                        })
                                        .response
                                        .rect;
                                    let header = Rect::from_min_max(
                                        pos2(header.right() + 5., header.top()),
                                        pos2(column_right, header.bottom()),
                                    );
                                    if let Some(t) = trace(
                                        ui,
                                        source,
                                        raw_view(&console.projected, source),
                                        window,
                                        cursor,
                                        height,
                                        Some(header),
                                    ) {
                                        console.array.local_time = Some(t);
                                    }
                                }
                                if let Some((a, b)) = window {
                                    ui.horizontal(|ui| {
                                        ui.small(time_label(a));
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.small(time_label(b));
                                            },
                                        );
                                    });
                                }
                            })
                        });
                }
            })
        });
}
fn locator_transform(
    point: GeoPoint,
    r: Rect,
    dpi: f32,
) -> Option<eew_viz::camera::DisplayTransform> {
    let (lat, lon) = (point.latitude_deg(), point.longitude_deg());
    let b = eew_viz::camera::GeographicBounds::new(lat - 0.08, lat + 0.08, lon - 0.11, lon + 0.11)
        .ok()?;
    let viewport = eew_viz::layout::Rect::new(r.left(), r.top(), r.width(), r.height());
    eew_viz::camera::MapCameraState::fit_bounds(b, viewport, dpi)
        .ok()?
        .display_transform_for_bounds(b)
        .ok()
}
fn locate(console: &mut Console, station: &Station) {
    console.view = View::Map;
    console.layers.set(eew_viz::layers::Layer::Stations, true);
    console.operator.station = Some(station.key.clone());
    console.array.station = Some(station.key.clone());
    if let Some((tx, loc)) =
        crate::scene::map_projection(&console.projected, console.map_camera.as_ref())
            .zip(station.location)
    {
        let target = tx.project_point(&loc);
        let r = console.map_viewport;
        console.apply_map_command(crate::map_interaction::MapCommand::Pan {
            delta_x: r.x + r.width / 2. - target.x,
            delta_y: r.y + r.height / 2. - target.y,
        });
    }
}

/// Opens the original instrument identity regardless of map zoom and hit-test order.
pub(super) fn inspect_instrument(console: &mut Console, station: &Station) {
    console.array.instrument_record = Some(station.key.clone());
    console.array.observations = false;
    console.array.station = Some(station.key.clone());
    console.operator.station = None;
    console.inspector_visible = false;
    console.view = View::Stations;
}

fn instrument_record(console: &mut Console, ui: &mut Ui, station: &Station) {
    ui.separator();
    ui.horizontal(|ui| {
        ui.heading(&station.key);
        if ui.small_button("Close record").clicked() {
            console.array.instrument_record = None;
        }
    });
    if let Some(p) = station.location {
        ui.monospace(format!(
            "{:.5}°, {:.5}°",
            p.latitude_deg(),
            p.longitude_deg()
        ));
    } else {
        ui.weak("Admitted position unavailable");
    }
    if !station.channels.is_empty() {
        if let Some(span) = window(console, Instant::now()) {
            admit_traces(
                console,
                &station.channels,
                ui.available_width().min(640.),
                span,
                ui.ctx(),
            );
        }
        ui.add_space(4.);
        for source in &station.channels {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button(RichText::new(source).monospace())
                    .on_hover_text("Open channel waveform")
                    .clicked()
                {
                    console.selected_channel = Some(source.clone());
                    console.live_waveform.select(source);
                    console.reveal_waveform_channel = true;
                    console.view = View::Waveforms;
                }
                if let Some(v) = raw_view(&console.projected, source) {
                    ui.weak(format!(
                        "{} Hz · {} · {}–{} UTC",
                        v.sample_rate_hz,
                        waveform_view::values_label(v),
                        time_label(v.returned_start_unix_nanos),
                        time_label(v.returned_end_exclusive_unix_nanos)
                    ));
                } else {
                    ui.weak("No returned waveform");
                }
            });
        }
    }
    let mut has_motion = false;
    for rec in console.projected.station_motion() {
        if rec
            .payload
            .inputs
            .iter()
            .any(|source| station.channels.contains(&source.canonical_source))
        {
            has_motion = true;
            if ui
                .button(format!("Inspect motion · {}", rec.product_id))
                .clicked()
            {
                console.selected_motion = Some(rec.product_id.clone());
                console.selected_station_observation = None;
                console.inspector_visible = true;
                console.tab = crate::SideTab::Inspect;
            }
        }
    }
    for obs in console.projected.stations().iter().filter(|obs| {
        obs.station_id == station.name
            && station.location.is_some_and(|p| {
                p.latitude_deg() == obs.location.latitude_deg()
                    && p.longitude_deg() == obs.location.longitude_deg()
            })
    }) {
        has_motion = true;
        if ui
            .button(format!(
                "Inspect {} · {:.2} {}",
                obs.measure, obs.value, obs.units
            ))
            .clicked()
        {
            console.selected_station_observation = Some(obs.observation_id.clone());
            console.selected_motion = None;
            console.view = View::Map;
            console.inspector_visible = true;
            console.tab = crate::SideTab::Inspect;
        }
    }
    if !has_motion {
        ui.weak("No published motion observation for this instrument.");
    }
}

/// Returns true when the original observation ledger is selected.
pub(super) fn inventory(console: &mut Console, ui: &mut Ui) -> bool {
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut console.array.observations, false, "Station register");
        ui.selectable_value(&mut console.array.observations, true, "Motion observations");
        if !console.array.observations {
            ui.add(
                egui::TextEdit::singleline(&mut console.array.filter)
                    .hint_text("Filter stations")
                    .desired_width(145.),
            );
        }
    });
    ui.separator();
    if console.array.observations {
        return true;
    }
    let now = Instant::now();
    let time =
        waveform_view::replay_cursor(&console.backend, console.backend.replay_clock_stale_at(now));
    let list = stations(&console.projected, time);
    let filter = console.array.filter.to_lowercase();
    if list.is_empty() {
        ui.label("No stations published.");
        if ui.button("Open recording").clicked() {
            console.operator.open_recording = true;
        }
        return false;
    }
    let visible: Vec<_> = list
        .iter()
        .filter(|s| s.key.to_lowercase().contains(&filter))
        .collect();
    if visible.is_empty() {
        ui.weak("No instruments match this filter.");
        return false;
    }
    egui::ScrollArea::horizontal()
        .id_salt("station inventory")
        .show(ui, |ui| {
            egui::Grid::new("instrument register")
                .striped(true)
                .min_row_height(26.)
                .spacing([16., 4.])
                .show(ui, |ui| {
                    for label in [
                        "Station / instrument",
                        "Channels",
                        "Position",
                        "Sample coverage",
                        "",
                    ] {
                        ui.strong(label);
                    }
                    ui.end_row();
                    for station in &visible {
                        if ui
                            .selectable_label(
                                console.array.instrument_record.as_ref() == Some(&station.key),
                                RichText::new(&station.key).monospace(),
                            )
                            .clicked()
                        {
                            console.array.instrument_record = Some(station.key.clone());
                        }
                        ui.label(if station.channels.is_empty() {
                            "Unavailable".into()
                        } else {
                            station
                                .channels
                                .iter()
                                .map(|s| short_channel(s))
                                .collect::<Vec<_>>()
                                .join("  ")
                        });
                        ui.label(station.location.map_or_else(
                            || "Unavailable".into(),
                            |p| format!("{:.3}°, {:.3}°", p.latitude_deg(), p.longitude_deg()),
                        ));
                        let label = match coverage(
                            station,
                            &console.projected,
                            station_sample_time(station, &console.projected, time),
                        ) {
                            Coverage::Available => "Samples present",
                            Coverage::Partial => "Partial",
                            Coverage::Gap => "Gap",
                            Coverage::Unknown => "Unknown",
                        };
                        ui.label(label);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    station.location.is_some(),
                                    egui::Button::new("Locate"),
                                )
                                .clicked()
                            {
                                locate(console, station);
                            }
                            if ui.small_button("Compare").clicked() {
                                console.array.station = Some(station.key.clone());
                                console.view = View::Array;
                            }
                        });
                        ui.end_row();
                    }
                });
        });
    if let Some(key) = console.array.instrument_record.clone() {
        if let Some(station) = list.iter().find(|s| s.key == key) {
            instrument_record(console, ui, station);
        } else {
            ui.weak(format!("{key} · instrument unavailable in this cut"));
        }
    }
    false
}

#[expect(
    clippy::cast_precision_loss,
    reason = "At most three instruments divide the dock dimensions."
)]
pub(super) fn dock(console: &mut Console, ui: &mut Ui, beside: bool) {
    let now = Instant::now();
    let time =
        waveform_view::replay_cursor(&console.backend, console.backend.replay_clock_stale_at(now));
    let stations = stations(&console.projected, time);
    let mut visible: Vec<_> = stations.iter().filter(|s| !s.channels.is_empty()).collect();
    if let Some(key) = &console.operator.station {
        visible.sort_by_key(|s| &s.key != key);
    }
    visible.truncate(if beside || ui.available_width() >= 660. {
        3
    } else {
        2
    });
    if visible.is_empty() {
        ui.weak("No waveform channels published");
        return;
    }
    let sources: Vec<_> = visible
        .iter()
        .filter_map(|s| s.channels.first().cloned())
        .collect();
    let span = window(console, now);
    if let Some(w) = span {
        admit_traces(
            console,
            &sources,
            if beside {
                ui.available_width()
            } else {
                ui.available_width() / visible.len() as f32
            },
            w,
            ui.ctx(),
        );
    }
    let count = sources.len();
    let available = ui.available_height();
    let clock_height = if span.is_some() { 20. } else { 0. };
    let height = ((available - clock_height) / if beside { count as f32 } else { 1. } - 36.)
        .clamp(22., 230.);
    let mut lane = |ui: &mut Ui, s: &Station, source: &str| {
        let right = ui.max_rect().right();
        let header = ui
            .horizontal(|ui| {
                if ui
                    .selectable_label(console.operator.station.as_ref() == Some(&s.key), &s.name)
                    .on_hover_text(&s.key)
                    .clicked()
                {
                    console.operator.station = Some(s.key.clone());
                    console.array.station = Some(s.key.clone());
                }
                ui.label(RichText::new(short_channel(source)).size(11.).weak());
            })
            .response
            .rect;
        let range = Rect::from_min_max(
            pos2(header.right() + 6., header.top()),
            pos2(right, header.bottom()),
        );
        if let Some(t) = trace(
            ui,
            source,
            raw_view(&console.projected, source),
            span,
            time,
            height,
            Some(range),
        ) {
            console.array.local_time = Some(t);
            console.array.station = Some(s.key.clone());
            console.view = View::Array;
        }
    };
    if let Some((a, b)) = span {
        ui.small(format!(
            "{}–{} UTC · {}",
            time_label(a),
            time_label(b),
            waveform_view::drawn_counts(console.requests.display_filter)
        ));
    }
    if beside {
        egui::ScrollArea::vertical()
            .id_salt("beside traces")
            .max_height((available - clock_height).max(28.))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (s, source) in visible.iter().zip(&sources) {
                    lane(ui, s, source);
                    ui.separator();
                }
            });
    } else {
        ui.columns(count, |cols| {
            for ((ui, s), source) in cols.iter_mut().zip(visible).zip(&sources) {
                lane(ui, s, source);
            }
        });
    }
}

fn newest_recorded_sample(v: &WaveformViewport, record_start: i64, record_end: i64) -> Option<i64> {
    let sample = v.returned_end_exclusive_unix_nanos.checked_sub(1)?;
    (v.input_sample_count > 0 && record_start <= sample && sample < record_end).then_some(sample)
}
pub(super) fn station_sample_time(
    station: &Station,
    p: &Projected,
    replay: Option<i64>,
) -> Option<i64> {
    if !p.is_live_shadow() {
        return replay;
    }
    p.live_station_healths()
        .flat_map(|health| &health.channels)
        .filter(|ch| station.channels.contains(&ch.canonical_source))
        .filter_map(|ch| {
            newest_recorded_sample(
                raw_view(p, &ch.canonical_source)?,
                ch.sample_start_utc.unix_nanos(),
                ch.sample_end_utc.unix_nanos(),
            )
        })
        .max()
}
pub(super) fn stale_receipt(
    console: &Console,
    station: &Station,
    now: Instant,
    ctx: &egui::Context,
) -> bool {
    console.projected.is_live_shadow()
        && station
            .channels
            .iter()
            .any(|source| live_label(console, source, now, ctx) != "Latest receipt")
}
pub(super) fn live_label(
    console: &Console,
    source: &str,
    now: Instant,
    ctx: &egui::Context,
) -> &'static str {
    let remaining = if let Some(monitor) = console.projected.regional_station_monitor() {
        monitor.stations.iter().find_map(|station| {
            let channel = station
                .health
                .channels
                .iter()
                .find(|channel| channel.canonical_source == source)?;
            crate::station_monitor::receipt_remaining(&console.backend, station, channel, now)
        })
    } else {
        console
            .projected
            .development_station_health()
            .and_then(|health| {
                let channel = health
                    .channels
                    .iter()
                    .find(|channel| channel.canonical_source == source)?;
                waveform_view::live::receipt_remaining(
                    &console.backend,
                    health,
                    console.projected.feed(),
                    channel,
                    now,
                )
            })
    };
    if let Some(delay) = remaining {
        ctx.request_repaint_after(delay);
        return "Latest receipt";
    }
    "Last observed"
}

#[cfg(test)]
mod tests {
    use super::*;
    fn exact() -> WaveformViewport {
        WaveformViewport {
            schema_version:eew_backend::WAVEFORM_VIEWPORT_SCHEMA.into(),
            canonical_source:"FDSN:CI_PDR__H_H_Z".into(),
            representation:eew_backend::Representation::RawCounts,reduction:Reduction::ExactSamples,
            requested_start_unix_nanos:0,requested_end_exclusive_unix_nanos:10_000_000_000,
            returned_start_unix_nanos:0,returned_end_exclusive_unix_nanos:10_000_000_000,
            sample_rate_hz:1.,input_sample_count:4,output_point_count:4,envelope_bin_count:None,units:Some("counts".into()),
            samples:vec![1.,2.,80.,100.],columns:vec![],
            gaps:serde_json::from_value(serde_json::json!([{"start_unix_nanos":2000000000i64,"end_exclusive_unix_nanos":8000000000i64}])).unwrap(),
            reduction_method:"exact".into(),
            display_filter: None,
        }
    }
    #[test]
    fn secondary_live_station_advances_the_window_after_the_shared_throttle()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_backend::live_station::{
            monitor::{Monitor, PRODUCT_ID, SCHEMA, Station as MonitoredStation},
            view::{Channel, Health},
        };
        use eew_backend::waveform::{
            LIVE_WAVEFORM_SUPPORT_PRODUCT_ID, LIVE_WAVEFORM_SUPPORT_SCHEMA, LiveWaveformSupport,
            LiveWaveformSupportChannel,
        };
        use eew_domain::{EvidenceClass, UtcTimestamp};
        use eew_protocol::OpaqueId;

        let mut legacy = crate::projection::development_station_health_for_tests();
        let template: Health = serde_json::from_value(legacy.payload)?;
        let station = |code: &str, end: i64| -> Result<_, Box<dyn std::error::Error>> {
            let mut health = template.clone();
            health.transport_link = eew_backend::LinkState::Connected;
            health.finished = false;
            health.failure_category = None;
            let source = format!("FDSN:XF_{code}_00_H_H_Z");
            health.configured_sources = vec![source.clone()];
            health.channels = vec![Channel {
                canonical_source: source,
                provider: "authored".to_owned(),
                endpoint: "localhost".to_owned(),
                transport_session: code.to_owned(),
                capture_record_id: format!("{code}.{end}"),
                payload_sha256: "a".repeat(64),
                snapshot_sha256: "b".repeat(64),
                epoch_sha256: "c".repeat(64),
                latitude_degrees: 0.0,
                longitude_degrees: 0.0,
                elevation_meters: 0.0,
                sample_start_utc: UtcTimestamp::from_unix_nanos(end - 1)?,
                sample_end_utc: UtcTimestamp::from_unix_nanos(end)?,
                receipt_utc: health.observed.utc,
                receipt_monotonic: health.observed.monotonic,
                evidence_class: EvidenceClass::SyntheticFaultInjection,
            }];
            Ok(MonitoredStation {
                network: "XF".to_owned(),
                station: code.to_owned(),
                health,
                active_transport_session: Some(code.to_owned()),
                display_ratio: None,
            })
        };
        let primary = station("DIF01", 40_000_000_000)?;
        legacy.payload = serde_json::to_value(&primary.health)?;
        let mut roster = legacy.clone();
        roster.product_id = OpaqueId::new("monitor", PRODUCT_ID)?;
        roster.payload_schema_version = SCHEMA.to_owned();
        let projection = |secondary,
                          retained: Option<(u64, i64)>|
         -> Result<Projected, Box<dyn std::error::Error>> {
            let mut roster = roster.clone();
            let monitor = Monitor {
                schema_version: SCHEMA.to_owned(),
                stations: vec![primary.clone(), station("DIF02", secondary)?],
                ntp_clock: None,
            };
            roster.payload = serde_json::to_value(&monitor)?;
            let mut envelopes = vec![legacy.clone(), roster.clone()];
            if let Some((retained_revision, end)) = retained {
                let mut support = roster;
                support.product_id = OpaqueId::new("support", LIVE_WAVEFORM_SUPPORT_PRODUCT_ID)?;
                support.payload_schema_version = LIVE_WAVEFORM_SUPPORT_SCHEMA.to_owned();
                support.payload = serde_json::to_value(LiveWaveformSupport {
                    schema_version: LIVE_WAVEFORM_SUPPORT_SCHEMA.to_owned(),
                    channels: vec![LiveWaveformSupportChannel {
                        canonical_source: "FDSN:XF_DIF02_00_H_H_Z".to_owned(),
                        retained_revision,
                        end_exclusive_utc: UtcTimestamp::from_unix_nanos(end)?,
                    }],
                })?;
                envelopes.push(support);
            }
            let projected = Projected::from_envelopes(&envelopes);
            assert_eq!(projected.regional_station_monitor(), Some(&monitor));
            Ok(projected)
        };

        let now = Instant::now();
        let mut array = Array::default();
        let initial = projection(40_000_000_000, None)?;
        let prior = Some((10_000_000_000, 40_000_000_000));
        assert_eq!(array.live_waveform_window(&initial, false, now), prior);
        assert_eq!(array.live_window_repaint_after(&initial, false, now), None);
        assert_eq!(
            Array::default().live_waveform_window(&initial, true, now),
            None
        );

        let update = now + Duration::from_millis(200);
        let secondary = projection(42_000_000_000, None)?;
        assert_eq!(array.live_waveform_window(&secondary, false, update), prior);
        assert_eq!(
            array.live_window_repaint_after(&secondary, false, update),
            Some(Duration::from_millis(300))
        );
        let wake = now + crate::requests::LIVE_REFRESH_INTERVAL;
        assert_eq!(
            array.live_waveform_window(&secondary, false, wake),
            Some((12_000_000_000, 42_000_000_000))
        );
        assert_eq!(
            array.live_window_repaint_after(&secondary, false, wake),
            None
        );

        let late = projection(41_000_000_000, Some((3, 42_000_000_000)))?;
        assert_eq!(
            Array::default().live_waveform_window(&late, true, wake),
            Some((12_000_000_000, 42_000_000_000)),
            "opening the array after a late receipt still uses retained sample time"
        );
        assert_eq!(
            late.live_waveform_channel("FDSN:XF_DIF02_00_H_H_Z")
                .map(|c| c.retained_revision),
            Some(3)
        );

        // A professional dock and station marks must also work with a regional
        // roster alone. Original samples belong to the selected instrument.
        let mut waveform = exact();
        waveform.canonical_source = "FDSN:XF_DIF02_00_H_H_Z".to_owned();
        let sample_end = waveform.returned_end_exclusive_unix_nanos;
        roster.payload = serde_json::to_value(Monitor {
            schema_version: SCHEMA.to_owned(),
            stations: vec![primary, station("DIF02", sample_end)?],
            ntp_clock: None,
        })?;
        let mut viewport = legacy;
        viewport.product_id = OpaqueId::new("waveform", "viewport.secondary")?;
        viewport.product_kind = eew_protocol::ProductKind::WaveformViewport;
        viewport.payload_schema_version = waveform.schema_version.clone();
        viewport.payload = serde_json::to_value(waveform)?;
        let backend = crate::client::BackendView {
            mode: Some(eew_protocol::BackendMode::LiveShadow),
            products: vec![roster, viewport].into(),
            ..Default::default()
        };
        let projected = Projected::from_backend(&backend, now);
        assert!(projected.development_station_health().is_none());
        let instruments = stations(&projected, None);
        let first = instruments
            .iter()
            .find(|s| s.key.contains("DIF01"))
            .ok_or("first station")?;
        let second = instruments
            .iter()
            .find(|s| s.key.contains("DIF02"))
            .ok_or("second station")?;
        assert_eq!(station_sample_time(first, &projected, None), None);
        assert_eq!(
            station_sample_time(second, &projected, None),
            Some(sample_end - 1)
        );
        Ok(())
    }

    #[test]
    fn live_station_coverage_uses_an_observed_sample_inside_the_latest_record() {
        let mut v = exact();
        v.returned_end_exclusive_unix_nanos = 9_000_000_001;
        assert_eq!(
            newest_recorded_sample(&v, 8_000_000_000, 10_000_000_000),
            Some(9_000_000_000)
        );
        assert!(newest_recorded_sample(&v, 10_000_000_000, 12_000_000_000).is_none());
    }
    #[test]
    fn preview_uses_original_times_after_a_sample_gap() {
        let v = exact();
        let cells = sample_columns(&v, 0, 10_000_000_000, 10);
        assert_eq!(cells[1], Some((2., 2.)));
        assert!(cells[2..8].iter().all(Option::is_none));
        assert_eq!(cells[8], Some((80., 80.)));
        assert_eq!(cells[9], Some((100., 100.)));
        assert_eq!(known_sample(&v, 2_000_000_000), Some(false));
        assert_eq!(known_sample(&v, 8_000_000_000), Some(true));
        assert_eq!(known_sample(&v, 10_000_000_000), None);
    }
    #[test]
    fn reduced_quiet_bins_keep_their_original_time_support_and_break_at_true_gaps() {
        let mut v = exact();
        v.reduction = Reduction::MinMaxEnvelope;
        v.samples.clear();
        v.envelope_bin_count = Some(2);
        v.columns = vec![
            eew_backend::EnvelopeColumn {
                start_unix_nanos: 0,
                minimum: 2.,
                maximum: 2.,
                sample_count: 2,
            },
            eew_backend::EnvelopeColumn {
                start_unix_nanos: 5_000_000_000,
                minimum: 3.,
                maximum: 3.,
                sample_count: 2,
            },
        ];
        for width in [10, 100, 640] {
            let cols = sample_columns(&v, 0, 10_000_000_000, width);
            assert!(cols[..width / 5].iter().all(|v| *v == Some((2., 2.))));
            assert!(cols[width / 5..4 * width / 5].iter().all(Option::is_none));
            assert!(cols[4 * width / 5..].iter().all(|v| *v == Some((3., 3.))));
        }
        let mut old = serde_json::to_value(&v).expect("viewport");
        old.as_object_mut()
            .expect("object")
            .remove("envelope_bin_count");
        let old: WaveformViewport = serde_json::from_value(old).expect("old viewport");
        assert!(old.envelope_interval(&old.columns[0]).is_none());
    }
    #[test]
    fn instruments_preserve_network_location_family_and_original_axes() {
        let a = identity("FDSN:CI_PDR__H_H_Z");
        assert_eq!(a.0, "CI.PDR.--.HH");
        assert_eq!(a.2, "HHZ");
        assert_eq!(a.0, identity("FDSN:CI_PDR__H_H_1").0);
        for other in [
            "FDSN:XX_PDR__H_H_Z",
            "FDSN:CI_PDR_01_H_H_Z",
            "FDSN:CI_PDR__H_N_Z",
        ] {
            assert_ne!(a.0, identity(other).0);
        }
        assert_eq!(identity("opaque").0, "opaque");
    }
    #[test]
    fn inconsistent_component_positions_withhold_the_station_mark() {
        let mut station = Station::default();
        let a = GeoPoint::new(33.9, -118.4, 0.).unwrap();
        let b = GeoPoint::new(33.8, -118.4, 0.).unwrap();
        station.add_position(a);
        station.add_position(b);
        station.add_position(a);
        assert!(station.location.is_none());
    }
}
