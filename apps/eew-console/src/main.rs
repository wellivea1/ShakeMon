//! Native console shell for experimental EEW replay and analysis.
//!
//! This is the application frame described by `planning/14` section 3.1: the
//! persistent claim boundary, the app bar, the navigation rail, the body, and
//! the transport bar, painted with the tokens and rhythm from `eew-viz`.
//!
//! The frame decides where things sit. What they say is decided in `eew-viz`,
//! which has no window and can therefore be tested exhaustively: the legend
//! comes from `legend::legend`, the inspector from `inspect::probe`, the
//! keyboard from `keymap::BINDINGS`. A panel here that invented a value would
//! be a panel that no test could reach.

#![forbid(unsafe_code)]

mod a11y;
mod alerts;
mod atlas;
mod client;
mod context;
mod event_view;
mod field_ui;
mod frame_report;
mod glyphs;
mod jma_map;
mod map_interaction;
mod motion_ui;
mod operator;
mod paint;
mod panels;
mod projection;
mod requests;
mod scene;
mod screenshot;
mod site_fields;
mod site_ui;
mod station_monitor;
mod theme;
mod views;
mod waveform_view;
mod workspace;

use frame_report::FrameReport;

use eew_products::grid::Grid;
use eew_viz::{
    DISCLAIMER,
    camera::{CameraError, FollowMode, MapCameraState},
    context::{ContextRenderCache, ContextRenderError, ContextRenderLimits, RenderedContext},
    inspect::{Hold, Inspection},
    keymap::{Action, BINDINGS},
    layers::{Layer, LayerSet},
    layout::{Rect as VizRect, chrome, rhythm},
    legend::{self, Surface},
    ramp::Measure,
    raster::Point,
    tokens::{neutral, status},
};
use egui::{CornerRadius, FontFamily, FontId, RichText, Stroke, TextStyle};
use theme::{Tone, chip, paint};
use views::View;

/// When the process started, for the cold-start measurement.
///
/// Set before anything else in `main`. Timing from the point the app struct is
/// built would omit window creation, font installation, and GPU setup, which is
/// most of what a cold start actually costs.
static PROCESS_START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn main() -> eframe::Result<()> {
    let _started = PROCESS_START.get_or_init(std::time::Instant::now);
    frame_report::validate_arguments(std::env::args().skip(1)).map_err(|error| {
        eframe::Error::AppCreation(Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            error,
        )))
    })?;
    let include_private_sites = screenshot::include_private_sites(
        &std::env::args().skip(1).collect::<Vec<_>>(),
    )
    .map_err(|error| {
        eframe::Error::AppCreation(Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            error,
        )))
    })?;
    let context_glyph_review = context_glyph_review_argument();
    // A measurement run uses the size the budget is written against, so the
    // number answers the question planning document 14 asks rather than a
    // neighbouring one.
    let size = if let Some(size) = screenshot::argument("--screenshot-size").and_then(|s| {
        let (width, height) = s.split_once(',')?;
        let size = [width.parse::<f32>().ok()?, height.parse::<f32>().ok()?];
        size.iter()
            .all(|v| v.is_finite() && *v >= 800.0 && *v <= 3840.0)
            .then_some(size)
    }) {
        size
    } else if frame_report_argument().is_some() {
        [1280.0, 800.0]
    } else {
        [1440.0, 900.0]
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(size)
            .with_min_inner_size([
                chrome::MAP_MIN_W + chrome::RAIL_COLLAPSED_W + NAV_RAIL_W,
                chrome::MAP_MIN_H + chrome::DISCLAIMER_H + chrome::APP_BAR_H + chrome::TIMELINE_H,
            ])
            .with_title(if context_glyph_review {
                "EEW Context Glyph Review \u{2014} display aid only"
            } else {
                "ShakeMon \u{2014} experimental console"
            }),
        ..Default::default()
    };
    eframe::run_native(
        "eew-console",
        options,
        Box::new(move |cc| {
            install_fonts(&cc.egui_ctx);
            apply_theme(&cc.egui_ctx);
            let app: Box<dyn eframe::App> = if context_glyph_review {
                Box::new(ContextGlyphReview::new(&cc.egui_ctx))
            } else {
                Box::new(Console::new(
                    &cc.egui_ctx,
                    backend_endpoint()?,
                    include_private_sites,
                ))
            };
            Ok(app)
        }),
    )
}

/// Whether this process is the explicit cartographic-glyph review window.
///
/// This mode exists only because the bundled replay extent contains no retained
/// Natural Earth place candidate. It reuses the exact admitted package and the
/// frozen context-golden extent; it does not connect to the backend, construct
/// a scientific product, or change normal console startup.
fn context_glyph_review_argument() -> bool {
    context_glyph_review_requested(std::env::args().skip(1))
}

fn context_glyph_review_requested(arguments: impl IntoIterator<Item = impl AsRef<str>>) -> bool {
    arguments
        .into_iter()
        .any(|argument| argument.as_ref() == "--context-glyph-review")
}

#[cfg(test)]
mod context_glyph_review_argument_tests {
    use super::context_glyph_review_requested;

    #[test]
    fn review_mode_requires_its_exact_explicit_argument() {
        assert!(context_glyph_review_requested(["--context-glyph-review"]));
        assert!(!context_glyph_review_requested(["--context-glyph-revie"]));
        assert!(!context_glyph_review_requested(["--measure-frames"]));
        assert!(context_glyph_review_requested([
            "--measure-frames",
            "--context-glyph-review"
        ]));
    }
}

/// Physical review surface for the exact label layout and bundled glyph path.
///
/// The geographic extent is the same western-North-America extent hash-bound by
/// `context_golden_frames`. It is a cartographic display test, not an event,
/// monitored site, authoritative boundary, or scientific observation.
struct ContextGlyphReview {
    loader: context::ContextLoader,
    cache: ContextRenderCache,
    grid: Result<Grid, String>,
}

impl ContextGlyphReview {
    fn new(ctx: &egui::Context) -> Self {
        Self {
            loader: context::ContextLoader::start(ctx.clone()),
            cache: ContextRenderCache::default(),
            grid: Grid::new(
                "western-north-america-context-review",
                25.0,
                55.0,
                -135.0,
                -95.0,
                30,
                40,
            )
            .map_err(|error| error.to_string()),
        }
    }

    fn header(&self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("context_review_disclaimer")
            .exact_height(chrome::DISCLAIMER_H)
            .frame(egui::Frame::NONE.fill(paint(status::WARN_DIM)))
            .show(ctx, |ui| {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("CARTOGRAPHIC GLYPH REVIEW ONLY \u{b7} NO SCIENTIFIC OR OPERATIONAL EVIDENCE")
                            .size(theme::SMALL_PT)
                            .color(paint(status::WARN)),
                    );
                });
            });
        egui::TopBottomPanel::top("context_review_identity")
            .exact_height(chrome::APP_BAR_H)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::symmetric(rhythm::PANEL_PADDING_INSET, 0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    panels::app_bar_identity(ui, "Context glyph review", "Display aid only");
                    ui.add_space(rhythm::SECTION_GAP);
                    chip(ui, "exact bundled package", Tone::Info);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        chip(ui, "no backend \u{b7} no science", Tone::Warn);
                    });
                });
            });
    }

    fn map(&mut self, ui: &mut egui::Ui) {
        self.loader.poll();
        let available = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(available, egui::Sense::hover());
        let viewport = VizRect::new(
            available.min.x,
            available.min.y,
            available.width(),
            available.height(),
        );
        let result = self.grid.as_ref().map_err(Clone::clone).and_then(|grid| {
            MapCameraState::fit_grid(grid, viewport, ui.ctx().pixels_per_point())
                .map_err(|error| error.to_string())
                .and_then(|camera| {
                    camera
                        .display_transform(grid)
                        .map_err(|error| error.to_string())
                })
                .map(|projection| (grid, projection))
        });

        let status_text = match (self.loader.ready(), result) {
            (Some(loaded), Ok((_grid, projection))) => match self.cache.render(
                loaded.decoded(),
                projection,
                scene::pixels(available.width()),
                scene::pixels(available.height()),
                &[],
                ContextRenderLimits::default(),
            ) {
                Ok(rendered) => {
                    paint::paint_scene(ui.painter(), rendered.scene());
                    paint::paint_context_labels(ui.painter(), rendered.labels());
                    let labels = context::label_accessibility_text(rendered.labels());
                    format!(
                        "Exact bundled Natural Earth context glyph review. {labels}. Display aid only; no backend, scientific product, network access, or operational evidence."
                    )
                }
                Err(error) => format!("Context glyph review unavailable: {error}"),
            },
            (None, _) => self.loader.state().text(),
            (_, Err(error)) => format!("Context glyph review unavailable: {error}"),
        };
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, true, status_text.clone())
        });
    }
}

impl eframe::App for ContextGlyphReview {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.header(ctx);
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(paint(neutral::CANVAS)))
            .show(ctx, |ui| self.map(ui));
    }
}

/// Width of the destination rail.
const NAV_RAIL_W: f32 = 72.0;

/// The console's name, as the application bar states it.
///
/// Deliberately not a version string. A version in the bar invites a reader to
/// treat the number as a release identity, and this is experimental software
/// whose build identity is already carried on every product it draws.
const APP_NAME: &str = "ShakeMon";

/// The one-line statement of what the replay is, shown under the scrubber.
const TRANSPORT_CAPTION: &str = concat!(
    "Bundled deterministic scenario \u{b7} ",
    "source prediction from a project-authored synthetic relation \u{b7} ",
    "development-unqualified"
);

/// Installs the bundled typefaces from `planning/14` section 4.
///
/// Both faces are bundled rather than taken from the system, so the console
/// looks the same on every machine and the numeric columns keep their tabular
/// figures. `default_fonts` is deliberately off in `Cargo.toml`: without this
/// function egui would have no font at all and every label would render blank,
/// which is exactly what happened before the console was first run on a
/// display.
fn install_fonts(ctx: &egui::Context) {
    use std::sync::Arc;

    let mut fonts = egui::FontDefinitions::empty();
    fonts.font_data.insert(
        "inter".to_owned(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../assets/fonts/Inter-Regular.ttf"
        ))),
    );
    fonts.font_data.insert(
        "jetbrains-mono".to_owned(),
        Arc::new(egui::FontData::from_static(include_bytes!(
            "../assets/fonts/JetBrainsMono-Regular.ttf"
        ))),
    );
    fonts
        .families
        .insert(FontFamily::Proportional, vec!["inter".to_owned()]);
    fonts.families.insert(
        FontFamily::Monospace,
        // Inter is the fallback so a glyph missing from the mono face still
        // renders something rather than a blank.
        vec!["jetbrains-mono".to_owned(), "inter".to_owned()],
    );
    ctx.set_fonts(fonts);
}

/// Applies the Console palette and rhythm from `planning/14`.
fn apply_theme(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();

    style.text_styles = [
        (
            TextStyle::Small,
            FontId::new(theme::SMALL_PT, FontFamily::Proportional),
        ),
        (
            TextStyle::Body,
            FontId::new(theme::BODY_PT, FontFamily::Proportional),
        ),
        (
            TextStyle::Button,
            FontId::new(theme::BODY_PT, FontFamily::Proportional),
        ),
        (
            TextStyle::Heading,
            FontId::new(18.0, FontFamily::Proportional),
        ),
        (
            TextStyle::Monospace,
            FontId::new(theme::MONO_PT, FontFamily::Monospace),
        ),
    ]
    .into();

    let visuals = &mut style.visuals;
    visuals.dark_mode = true;
    visuals.panel_fill = paint(neutral::SURFACE_1);
    visuals.window_fill = paint(neutral::SURFACE_3);
    visuals.extreme_bg_color = paint(neutral::CANVAS);
    visuals.faint_bg_color = paint(neutral::SURFACE_2);
    visuals.override_text_color = Some(paint(neutral::TEXT_PRIMARY));
    visuals.selection.bg_fill = paint(neutral::SELECTION_BG);
    visuals.selection.stroke = Stroke::new(1.0_f32, paint(neutral::ACCENT));
    visuals.hyperlink_color = paint(neutral::ACCENT);

    // Small radii throughout: this is an instrument, not a consumer app.
    let radius = CornerRadius::same(3);
    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.corner_radius = radius;
        widget.bg_fill = paint(neutral::SURFACE_2);
        widget.weak_bg_fill = paint(neutral::SURFACE_2);
        widget.bg_stroke = Stroke::new(rhythm::HAIRLINE, paint(neutral::BORDER_STRONG));
        widget.fg_stroke = Stroke::new(1.0_f32, paint(neutral::TEXT_PRIMARY));
    }
    // Separators are hairlines, not borders.
    visuals.widgets.noninteractive.bg_stroke =
        Stroke::new(rhythm::HAIRLINE, paint(neutral::HAIRLINE));
    // Section 9: focus must be visible wherever it can land.
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, paint(neutral::BORDER_STRONG));
    visuals.widgets.active.bg_stroke = Stroke::new(2.0_f32, paint(neutral::ACCENT));

    style.spacing.item_spacing = egui::vec2(rhythm::CONTROL_GAP, rhythm::CONTROL_GAP);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);

    ctx.set_style(style);
}

/// Which side pane is showing above the inspector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SideTab {
    /// Selected product or original station observations.
    Inspect,
    /// What the map draws.
    Layers,
    /// What the marks mean.
    Legend,
    /// Private monitored-site list, draft, and unavailable-impact state.
    Sites,
}

/// Seconds to whole nanoseconds, bounded and non-negative.
///
/// One conversion in one place. Replay positions cross from a float the UI
/// works in to the integer nanoseconds the protocol carries, and doing that
/// inline at each call site is how a negative position or an overflowed
/// duration eventually reaches the wire.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to [0, SECONDS_PER_HOUR] before conversion"
)]
fn nanos(seconds: f64) -> u64 {
    if !seconds.is_finite() {
        return 0;
    }
    (seconds.clamp(0.0, SECONDS_PER_HOUR) * 1.0e9).round() as u64
}

/// Whole nanoseconds back to seconds, bounded.
///
/// The inverse of [`nanos`], and bounded the same way: a descriptor naming a
/// span longer than the transport can draw is clamped rather than allowed to
/// size a scrubber nobody can use.
#[expect(
    clippy::cast_precision_loss,
    reason = "the span is clamped to a drawable range before conversion"
)]
fn seconds(nanoseconds: i64) -> f64 {
    (nanoseconds.max(0) as f64 / 1.0e9).clamp(0.0, SECONDS_PER_HOUR)
}

fn historical_replay_duration_seconds(session: &serde_json::Value) -> Option<f64> {
    let start = session.get("start_unix_nanos")?.as_i64()?;
    let mut end = session.get("end_exclusive_unix_nanos")?.as_i64()?;
    if let Some(review) = session.get("post_event_review_development")
        && review.get("enabled").and_then(serde_json::Value::as_bool) == Some(true)
        && review.get("available").and_then(serde_json::Value::as_bool) == Some(true)
        && let Some(ready) = review
            .get("review_available_unix_nanos")
            .and_then(serde_json::Value::as_i64)
    {
        end = end.max(ready);
    }
    let span = end.checked_sub(start)?;
    (span > 0).then(|| seconds(span))
}

fn published_replay_duration(
    backend: &client::BackendView,
    session: Option<&serde_json::Value>,
) -> Option<f64> {
    match backend.mode? {
        eew_protocol::BackendMode::OfflineDemo => Some(REPLAY_WINDOW_S),
        eew_protocol::BackendMode::ArchiveReplay => historical_replay_duration_seconds(session?),
        eew_protocol::BackendMode::LiveShadow => None,
    }
}

fn replay_timeline(
    ui: &mut egui::Ui,
    backend: &client::BackendView,
    session: Option<&serde_json::Value>,
    show_jma_bulletin: bool,
    last_observed: bool,
) -> Option<(panels::TransportEvent, f64)> {
    use eew_protocol::BackendMode;

    if backend.mode == Some(BackendMode::LiveShadow) {
        ui.label("Development live shadow · finite capture · host clocks unqualified · no warning delivery");
        return None;
    }
    let Some(mut position) = backend.position_s() else {
        ui.label(if backend.mode.is_none() {
            "Replay state unavailable."
        } else {
            "Replay position unavailable."
        });
        return None;
    };
    let Some(duration) = published_replay_duration(backend, session) else {
        ui.label("Replay duration unavailable.");
        return None;
    };
    let caption = if backend.mode == Some(BackendMode::OfflineDemo) {
        TRANSPORT_CAPTION.to_owned()
    } else if show_jma_bulletin {
        "Historical replay · Final JMA station intensity bulletin · Reviewed catalogue origin"
            .to_owned()
    } else {
        let session = session?;
        format!(
            "Historical session {} · {} · raw counts as admitted",
            session["session_id"].as_str().unwrap_or("unnamed"),
            session["evidence_class"]
                .as_str()
                .unwrap_or("unstated")
                .replace('_', " ")
        )
    };
    // The slider edits a copy. Only the next backend publication can move
    // the authoritative playhead.
    let event = panels::transport(
        ui,
        panels::Transport {
            clock_s: &mut position,
            playing: backend.is_playing(),
            last_observed,
            controls_enabled: backend.connection.is_current(),
            duration_s: duration,
            caption: &caption,
        },
    );
    Some((event, position))
}

/// How many output columns a window of `width` pixels can show.
///
/// One column per pixel, bounded by what the backend will answer. Asking for
/// more than can be drawn is asking the backend to do work that is discarded.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to a drawable range before conversion"
)]
fn nanos_points(width: f32) -> u32 {
    if !width.is_finite() {
        return 1;
    }
    (width.clamp(1.0, 8_192.0)) as u32
}

/// The largest replay position the console will ask for, in nanoseconds.
///
/// An hour. Seeking past the end of a replay is answered by the backend
/// clamping to its own duration, which is one round trip instead of a duration
/// this process would have to learn and then keep in step with.
const SECONDS_PER_HOUR: f64 = 3_600.0;

/// The span the transport scrubber covers when the bundled demo is loaded.
///
/// The demo's own length. An open session names its span instead: a scrubber
/// that showed forty seconds for a twenty-second session would put the end of
/// the data in the middle of the bar, and a reader would take the empty half
/// for missing records.
const REPLAY_WINDOW_S: f64 = 40.0;

/// A session descriptor named on the command line, if one was.
///
/// `--session <path>`. The console asks the backend to open it once connected;
/// it does not read the file itself. Verification belongs to the one process
/// that owns the material, and a console that parsed a descriptor would be a
/// second opinion about whether a session is valid.
fn session_argument() -> Option<String> {
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        if argument == "--session" {
            return arguments.next();
        }
    }
    None
}

/// How many frames to measure before reporting and exiting, if asked.
///
/// `--frame-report <N>`. Campaign section 11 asks for a frame-time
/// distribution at the required display sizes, and planning document 14 budgets
/// 8 ms at 1280x800. A number for that has to come from this renderer drawing
/// these panels; anything else would be a claim about a program nobody ran.
fn frame_report_argument() -> Option<usize> {
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        if argument == "--frame-report" {
            return arguments.next().and_then(|value| value.parse().ok());
        }
    }
    None
}

/// Explicit public-key pins; malformed configuration cannot become unsigned.
fn backend_trust_arguments(
    arguments: impl Iterator<Item = String>,
) -> Result<Option<Vec<eew_protocol::signed::TrustedBackendKey>>, String> {
    const PIN_FORMAT: &str =
        "--trusted-backend-key requires a 64-character lowercase hexadecimal Ed25519 public key";
    let mut arguments = arguments;
    let mut keys = Vec::new();
    while let Some(argument) = arguments.next() {
        if argument == "--trusted-backend-key" {
            let value = arguments.next().ok_or(PIN_FORMAT)?;
            let key = eew_protocol::signed::TrustedBackendKey::from_hex(&value)
                .map_err(|_| PIN_FORMAT.to_owned())?;
            if keys.len() >= 8 || keys.contains(&key) {
                return Err("at most eight distinct backend key pins are supported".to_owned());
            }
            keys.push(key);
        }
    }
    Ok(if keys.is_empty() { None } else { Some(keys) })
}

/// Where the console looks for its backend.
///
/// The platform-local endpoint from ADR-0043, overridable for a developer
/// running a second daemon. There is no network default: a console that could
/// be pointed at a host would be a console that could be pointed at the wrong
/// one.
fn backend_endpoint() -> std::io::Result<String> {
    match std::env::var("EEW_BACKEND_ENDPOINT") {
        Ok(endpoint) => Ok(endpoint),
        Err(std::env::VarError::NotPresent) => eew_backend::local_endpoint::default_endpoint(),
        Err(std::env::VarError::NotUnicode(_)) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "EEW_BACKEND_ENDPOINT must be UTF-8",
        )),
    }
}

/// Console state.
///
/// Split deliberately. The first three fields are the backend's answer to
/// "what is true", copied per frame and never written here. Everything after
/// them is presentation, which the backend has no opinion about.
///
/// The old `scenario`, `clock_s`, and `playing` fields are gone rather than
/// kept behind a compatibility path. A console that could still advance its own
/// clock would drift from the backend the moment one of them stalled, and the
/// drift would be invisible because both would look like they were working.
struct HeldCell {
    grid: eew_products::grid::Grid,
    row: u32,
    column: u32,
    point: Point,
}

struct Console {
    /// The connection to the backend.
    client: client::BackendClient,
    /// What the backend last said, as of this frame.
    backend: std::sync::Arc<client::BackendView>,
    /// That state, projected into the products the scene builder draws.
    projected: projection::Projected,
    projection_cache: projection::cache::ProjectionCache,
    /// Frame CPU times, when the console was asked to measure itself.
    ///
    /// `None` in an ordinary run: a console that always accumulated a vector of
    /// frame times would itself be an unbounded backlog, which is the thing
    /// section 11 forbids.
    frame_report: Option<FrameReport>,
    screenshot: Option<screenshot::Capture>,
    /// The local notification router.
    ///
    /// A consumer of decision products, never a producer of them. It decides
    /// how an alert is presented on this machine and nothing about whether one
    /// exists (campaign section 9.3).
    alerts: alerts::Router,
    /// What the router last said to show.
    presentations: Vec<alerts::Presentation>,
    /// A session descriptor to open once the backend is reachable.
    ///
    /// Retain unadmitted intents and track replies without repeating a session
    /// open whose outcome became uncertain after transmission.
    requests: requests::UiRequests,
    /// The channel selected in the waveform view.
    ///
    /// Shared with the map and the table rather than local to one surface: a
    /// selection that meant something different depending on where it was made
    /// is a selection a user cannot rely on.
    selected_channel: Option<String>,
    reveal_waveform_channel: bool,
    live_waveform: waveform_view::live::LiveWaveform,
    /// Exact original window identity; expiry does not leave its values visible.
    selected_motion: Option<eew_protocol::OpaqueId>,
    selected_station_observation: Option<String>,
    selected_jma_station: String,
    /// Original field identity and a held geographic point, independent of the
    /// painted surface's native row/column and camera pixels.
    selected_field: Option<String>,
    field_pinned: Option<eew_products::geometry::GeoPoint>,
    system_visible: bool,
    alert_details_visible: bool,
    replay_controls_visible: bool,
    station_strip_visible: bool,
    archive_open_visible: bool,
    archive_descriptor_path: String,
    cell_edges: bool,
    atlas: Option<Result<atlas::Atlas, String>>,
    /// Which destination the rail has selected.
    view: View,
    /// Which side pane is showing.
    tab: SideTab,
    /// Whether the inspector column is shown.
    inspector_visible: bool,
    /// Whether the shortcut overlay is open.
    shortcuts_visible: bool,
    /// Which layers are drawn.
    layers: LayerSet,
    /// The measure the field is painted on.
    measure: Measure,
    /// The held target: its grid coordinates and the point that chose it.
    pinned: Option<HeldCell>,
    /// The transient target under the pointer.
    hovered: Option<Point>,
    /// The current map canvas may receive shortcuts; focused controls own theirs.
    map_keyboard_focus: Option<egui::Id>,
    /// The map viewport from the last frame, used to convert pointer positions.
    map_viewport: VizRect,
    /// Client-local camera fitted to the current scientific extent.
    ///
    /// This is presentation state only. The backend never receives it and no
    /// camera change can revise a product or journal entry.
    map_camera: Option<MapCameraState>,
    /// Typed reason the current product geometry cannot enter the first
    /// regional display profile.
    map_camera_error: Option<CameraError>,
    /// One-shot, background-only owner of the exact bundled context package.
    map_context: context::ContextLoader,
    /// Client-owned single-entry cache of projected context geometry.
    context_render_cache: ContextRenderCache,
    /// Typed renderer refusal for the current camera, isolated from science.
    context_render_error: Option<ContextRenderError>,
    /// Ordered client-only pointer/keyboard camera interaction state.
    map_interactions: map_interaction::Controller,
    /// Private-site selection and drafts; saved state remains backend-owned.
    site_ui: site_ui::State,
}

impl Console {
    /// Builds the console against the context it will draw into.
    ///
    /// The context rather than nothing: the connection worker uses it to ask
    /// for a frame when the backend says something, which is what lets a paused
    /// console draw nothing at all until there is something to draw.
    fn new(context: &egui::Context, endpoint: String, include_private_sites: bool) -> Self {
        Self {
            client: client::BackendClient::connect(
                endpoint,
                client::Wake::new(context.clone()),
                backend_trust_arguments(std::env::args().skip(1)),
            ),
            backend: std::sync::Arc::new(client::BackendView::default()),
            projected: projection::Projected::default(),
            projection_cache: projection::cache::ProjectionCache::default(),
            frame_report: frame_report_argument().map(FrameReport::new),
            screenshot: screenshot::Capture::from_arguments(include_private_sites),
            alerts: alerts::Router::new(alerts::Preferences::default()),
            presentations: Vec::new(),
            requests: requests::UiRequests::new(session_argument()),
            selected_channel: None,
            reveal_waveform_channel: false,
            live_waveform: waveform_view::live::LiveWaveform::default(),
            selected_motion: None,
            selected_station_observation: None,
            selected_jma_station: String::new(),
            selected_field: None,
            field_pinned: None,
            system_visible: false,
            alert_details_visible: false,
            replay_controls_visible: false,
            station_strip_visible: false,
            archive_open_visible: false,
            archive_descriptor_path: String::new(),
            cell_edges: false,
            atlas: None,
            view: if screenshot::argument("--screenshot-view").as_deref() == Some("waveforms") {
                View::Waveforms
            } else {
                View::Map
            },
            tab: SideTab::Inspect,
            inspector_visible: false,
            shortcuts_visible: false,
            layers: {
                let mut layers = LayerSet::default();
                layers.set(Layer::Graticule, false);
                layers
            },
            measure: Measure::Pga,
            pinned: None,
            hovered: None,
            map_keyboard_focus: None,
            map_viewport: VizRect::new(0.0, 0.0, 1.0, 1.0),
            map_camera: None,
            map_camera_error: None,
            map_context: context::ContextLoader::start(context.clone()),
            context_render_cache: ContextRenderCache::default(),
            context_render_error: None,
            map_interactions: map_interaction::Controller::default(),
            site_ui: site_ui::State::default(),
        }
    }
}

impl Console {
    /// The surface the field is painting, for the legend and identity chip.
    const fn surface(&self) -> Surface {
        Surface::Field(self.measure)
    }

    /// Replay position, or zero while the backend has not said.
    ///
    /// Zero is what the renderer draws before anything is known. It is not
    /// presented as a position: the transport strip reads the backend view
    /// directly and shows that there is none.
    fn clock_s(&self) -> f64 {
        self.backend.position_s().unwrap_or(0.0)
    }

    /// How long the loaded replay runs, in seconds.
    ///
    /// The raw session span plus its explicit modeled review readiness, within
    /// the existing drawable limit. Raw waveform bounds remain independent.
    fn replay_duration_s(&self) -> f64 {
        self.projected
            .session()
            .and_then(historical_replay_duration_seconds)
            .unwrap_or(REPLAY_WINDOW_S)
    }

    /// Builds the current inspection, preferring a held target over a hover.
    fn inspection(&self) -> Option<Inspection> {
        let focus = match (self.pinned.as_ref(), self.hovered) {
            (Some(cell), _) => scene::Focus {
                point: cell.point,
                hold: Hold::Pinned,
            },
            (None, Some(point)) => scene::Focus {
                point,
                hold: Hold::Hovering,
            },
            (None, None) => return None,
        };
        scene::inspect(
            &self.projected,
            self.map_camera.as_ref(),
            self.backend.position_s(),
            &focus,
            self.measure,
        )
    }

    /// Fits presentation state only when the geographic target or viewport
    /// changes. Reusing the same state avoids resetting later follow/interaction
    /// fields on every reactive frame.
    fn ensure_map_camera(&mut self, viewport: VizRect, dpi_scale: f32) {
        let bounds = match scene::map_bounds(&self.projected) {
            Ok(Some(bounds)) => bounds,
            other => {
                self.map_camera = None;
                self.map_camera_error = other.err();
                return;
            }
        };
        let result = match self.map_camera {
            None => MapCameraState::fit_bounds(bounds, viewport, dpi_scale),
            Some(camera) => {
                let target_matches = camera.fitted_bounds() == bounds;
                if camera.follow_mode() == FollowMode::AllProducts
                    && (!target_matches || !camera.viewport_matches(viewport, dpi_scale))
                {
                    camera.refitted_bounds_preserving_follow_state(bounds, viewport, dpi_scale)
                } else if !camera.viewport_matches(viewport, dpi_scale) {
                    camera.resized_preserving_target(viewport, dpi_scale)
                } else {
                    Ok(camera)
                }
                .and_then(|candidate| {
                    candidate.display_transform_for_bounds(bounds)?;
                    Ok(candidate)
                })
            }
        };
        match result {
            Ok(camera) => {
                self.map_camera = Some(camera);
                self.map_camera_error = None;
                self.sync_pinned_to_camera();
            }
            Err(error) => {
                self.map_camera = None;
                self.map_camera_error = Some(error);
            }
        }
    }

    /// Applies one client-local camera command and keeps a held cell anchored
    /// to its authoritative row/column after the display geometry changes.
    fn apply_map_command(&mut self, command: map_interaction::MapCommand) {
        let result = {
            let (projected, camera, interactions) = (
                &self.projected,
                &mut self.map_camera,
                &mut self.map_interactions,
            );
            scene::map_bounds(projected)
                .ok()
                .flatten()
                .zip(camera.as_mut())
                .map(|(bounds, camera)| interactions.apply(camera, bounds, command))
        };
        if result.is_some_and(|result| result.is_ok()) {
            self.sync_pinned_to_camera();
        }
    }

    fn sync_pinned_to_camera(&mut self) {
        let Some(cell) = self.pinned.as_mut() else {
            return;
        };
        let point = self
            .projected
            .inspection_grid(self.measure)
            .filter(|grid| **grid == cell.grid)
            .and_then(|grid| grid.cell_center(cell.row, cell.column).ok())
            .zip(scene::map_projection(
                &self.projected,
                self.map_camera.as_ref(),
            ))
            .map(|(center, projection)| projection.project_point(&center));
        if let Some(point) = point {
            cell.point = point;
        } else {
            self.pinned = None;
        }
    }

    fn camera_map_note(&self) -> (String, bool) {
        if let Some(error) = self.map_interactions.last_error() {
            return (format!("CAMERA INPUT REFUSED \u{b7} {error}"), true);
        }
        let Some(camera) = self.map_camera else {
            return (
                "VIEW \u{b7} waiting for geographic products".to_owned(),
                false,
            );
        };
        let follow = match camera.follow_mode() {
            FollowMode::None => "MANUAL \u{b7} FOLLOW OFF \u{b7} F FIT",
            FollowMode::AllProducts => "FOLLOW ALL \u{b7} F FIT",
            FollowMode::ActiveEvent => "FOLLOW EVENT",
            FollowMode::Station => "FOLLOW STATION",
            FollowMode::Site => "FOLLOW SITE",
        };
        let limited = if self.map_interactions.last_limited() {
            " \u{b7} LIMIT REACHED"
        } else {
            ""
        };
        (
            format!(
                "VIEW \u{b7} {:.2}\u{d7} FIT \u{b7} {follow}{limited}",
                camera.zoom_from_fit()
            ),
            self.map_interactions.last_limited(),
        )
    }

    /// Returns the exact cached context for this camera, or leaves science
    /// untouched with a typed presentation failure.
    fn rendered_context(
        &mut self,
        frame_width: u32,
        frame_height: u32,
    ) -> Option<std::sync::Arc<RenderedContext>> {
        if !self.layers.is_on(Layer::Context) {
            self.context_render_error = None;
            return None;
        }
        let loaded = self.map_context.ready()?;
        let projection = scene::map_projection(&self.projected, self.map_camera.as_ref())?;
        let reserved = scene::context_label_avoidance(
            &self.projected,
            self.map_camera.as_ref(),
            self.pinned.as_ref().map(|cell| cell.point),
        );
        match self.context_render_cache.render(
            loaded.decoded(),
            projection.context_extent(),
            frame_width,
            frame_height,
            &reserved,
            ContextRenderLimits::default(),
        ) {
            Ok(rendered) => {
                self.context_render_error = None;
                Some(rendered)
            }
            Err(error) => {
                self.context_render_error = Some(error);
                None
            }
        }
    }

    fn context_accessibility_text(&self, rendered: Option<&RenderedContext>) -> String {
        if !self.layers.is_on(Layer::Context) {
            return "Offline map context layer is off; scientific rendering is unchanged."
                .to_owned();
        }
        if let Some(error) = &self.context_render_error {
            return format!(
                "Offline map context rendering unavailable: {error}. Scientific rendering remains available."
            );
        }
        if let (Some(loaded), Some(rendered)) = (self.map_context.ready(), rendered) {
            let labels = context::label_accessibility_text(rendered.labels());
            return format!(
                "Offline map context ready from {} {}; package {}; attribution: {}; {}; {} decoded cache entry; display aid only; no network access.",
                loaded.identity().source_name,
                loaded.identity().data_version,
                loaded.identity().package_sha256,
                loaded.identity().attribution.trim_end_matches('.'),
                labels,
                loaded.receipt().cache_entries,
            );
        }
        self.map_context.state().text()
    }

    /// The link, as one phrase and a tone.
    ///
    /// The references carry a system-status pill in the bar, and the honest
    /// version of it here is the backend link: everything on screen is
    /// downstream of it, and a console showing a confident map over a dropped
    /// connection is showing the last thing it heard rather than the current
    /// state.
    fn link_summary(&self) -> (String, Tone) {
        let label = self.backend.connection.label();
        if self.backend.connection.is_current() {
            (label.to_owned(), Tone::Info)
        } else {
            (label.to_owned(), Tone::Warn)
        }
    }

    fn context_map_note(&self, rendered: Option<&RenderedContext>) -> (String, bool) {
        if !self.layers.is_on(Layer::Context) {
            return (
                "MAP CONTEXT OFF \u{b7} science remains visible".to_owned(),
                false,
            );
        }
        if self.context_render_error.is_some() {
            return (
                "MAP CONTEXT UNAVAILABLE \u{b7} science remains visible".to_owned(),
                true,
            );
        }
        if let (Some(loaded), Some(_)) = (self.map_context.ready(), rendered) {
            let version = loaded
                .identity()
                .data_version
                .split_once('@')
                .map_or(loaded.identity().data_version.as_str(), |(version, _)| {
                    version
                });
            return (
                format!(
                    "CONTEXT \u{b7} {} {} \u{b7} 1:110M \u{b7} DISPLAY AID",
                    loaded.identity().source_name,
                    version,
                ),
                false,
            );
        }
        match self.map_context.state() {
            context::ContextLoadState::Loading => (
                "MAP CONTEXT LOADING \u{b7} offline \u{b7} science unaffected".to_owned(),
                false,
            ),
            context::ContextLoadState::Unavailable(_) => (
                "MAP CONTEXT UNAVAILABLE \u{b7} science remains visible".to_owned(),
                true,
            ),
            context::ContextLoadState::Ready(_) => (
                "MAP CONTEXT WAITING FOR GEOGRAPHIC EXTENT \u{b7} science unaffected".to_owned(),
                false,
            ),
        }
    }

    /// Asks the backend to move, in whole nanoseconds.
    ///
    /// The console does not move the clock and then tell the backend. It asks,
    /// and draws what comes back -- which is why a rejected or dropped request
    /// leaves the view where it was rather than somewhere only this process
    /// believes in.
    fn step(&mut self, delta_s: f64) {
        let step_ns = nanos(delta_s.abs());
        if step_ns == 0 {
            return;
        }
        // Reaching for a step control is taking manual control, so the clock
        // stops first. The step itself does not pause: the animation below
        // advances by stepping every frame, and a step that paused would stop
        // the replay it was asked to advance.
        if self.backend.is_playing() {
            self.client
                .request_from(&self.backend, client::Request::Pause);
        }
        if delta_s >= 0.0 {
            self.client
                .request_from(&self.backend, client::Request::StepForward(step_ns));
        } else {
            // Backwards is a seek, because only the backend knows where the
            // position is: subtracting locally would be computing replay time.
            self.client.request_from(
                &self.backend,
                client::Request::SeekTo(nanos(self.clock_s() - delta_s.abs())),
            );
        }
    }

    /// Applies one action.
    ///
    /// Every branch is reachable from `BINDINGS`, and the exhaustive match is
    /// what keeps a new action from being added without a way to trigger it.
    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        if matches!(
            action,
            Action::PlayPause
                | Action::StepBackSmall
                | Action::StepForwardSmall
                | Action::StepBackLarge
                | Action::StepForwardLarge
                | Action::JumpStart
                | Action::JumpEnd
        ) && (!self.backend.connection.is_current()
            || self.backend.position_s().is_none()
            || published_replay_duration(&self.backend, self.projected.session()).is_none())
        {
            return;
        }
        match action {
            Action::PlayPause => {
                // Asked, not decided. The button reflects what the backend says
                // its clock is doing, so a request that is refused leaves the
                // control showing the truth rather than the intent.
                if self.backend.is_playing() {
                    self.client
                        .request_from(&self.backend, client::Request::Pause);
                } else {
                    self.client
                        .request_from(&self.backend, client::Request::Play);
                }
            }
            Action::StepBackSmall => self.step(-0.1),
            Action::StepForwardSmall => self.step(0.1),
            Action::StepBackLarge => self.step(-1.0),
            Action::StepForwardLarge => self.step(1.0),
            Action::JumpStart => {
                self.client
                    .request_from(&self.backend, client::Request::Reset);
            }
            // The end of the replay is the backend's to know. Asking for a
            // position past it is answered by clamping there, which is one
            // round trip instead of a duration this process would have to
            // learn and keep in step.
            Action::JumpEnd => {
                self.client.request_from(
                    &self.backend,
                    client::Request::SeekTo(nanos(SECONDS_PER_HOUR)),
                );
            }
            Action::MapPanNorth
            | Action::MapPanSouth
            | Action::MapPanWest
            | Action::MapPanEast
            | Action::MapZoomIn
            | Action::MapZoomOut
            | Action::MapFitAll => {
                if let Some(command) =
                    map_interaction::command_for_action(action, self.map_viewport)
                {
                    self.apply_map_command(command);
                }
            }
            Action::ToggleP => self.layers.toggle(Layer::PFront),
            Action::ToggleS => self.layers.toggle(Layer::SFront),
            Action::ToggleRupture => self.layers.toggle(Layer::Rupture),
            Action::ToggleBands => self.layers.toggle(Layer::Bands),
            Action::ToggleStations => self.layers.toggle(Layer::Stations),
            Action::CycleMeasure => {
                self.measure = match self.measure {
                    Measure::Pga => Measure::Pgv,
                    Measure::Pgv => Measure::Pga,
                };
            }
            Action::ToggleLegend => {
                self.inspector_visible = true;
                self.tab = match self.tab {
                    SideTab::Layers => SideTab::Legend,
                    SideTab::Inspect | SideTab::Legend | SideTab::Sites => SideTab::Layers,
                };
            }
            Action::ToggleInspector => self.inspector_visible = !self.inspector_visible,
            Action::ClearPin => {
                self.pinned = None;
                self.field_pinned = None;
                self.selected_motion = None;
                self.selected_station_observation = None;
            }
            Action::ToggleShortcuts => self.shortcuts_visible = !self.shortcuts_visible,
            Action::ToggleFullscreen => toggle_fullscreen(ctx),
        }
    }

    /// Translates key presses into actions using the table the overlay renders.
    fn handle_keys(&mut self, ctx: &egui::Context) {
        let pressed = pressed_actions(ctx, self.map_keyboard_focus);
        if !pressed.is_empty() {
            ctx.request_repaint();
        }
        for action in pressed {
            self.apply(ctx, action);
        }
    }
}

fn toggle_fullscreen(ctx: &egui::Context) {
    if let Some(fullscreen) = ctx.input(|input| input.viewport().fullscreen) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
    }
}

/// Actions available to the console after focused widgets handle their input.
fn pressed_actions(ctx: &egui::Context, canvas: Option<egui::Id>) -> Vec<Action> {
    let canvas_or_unfocused =
        ctx.memory(|memory| memory.focused().is_none_or(|id| Some(id) == canvas));
    ctx.input(|input| {
        BINDINGS
            .iter()
            .filter(|binding| {
                if !canvas_or_unfocused
                    && !matches!(
                        binding.action,
                        Action::ToggleShortcuts | Action::ToggleFullscreen
                    )
                {
                    return false;
                }
                let Some(parsed) = parse_binding(binding.keys) else {
                    return false;
                };
                let shift_matches = parsed
                    .shift
                    .is_none_or(|shift| input.modifiers.shift == shift);
                let pressed = if binding.action == Action::ToggleFullscreen {
                    input.events.iter().any(|event| {
                        matches!(event, egui::Event::Key {
                        key, pressed: true, repeat: false, ..
                    } if *key == parsed.key)
                    })
                } else {
                    input.key_pressed(parsed.key)
                };
                shift_matches
                    && input.modifiers.ctrl == parsed.control
                    && !input.modifiers.alt
                    && !input.modifiers.mac_cmd
                    && pressed
            })
            .map(|binding| binding.action)
            .collect()
    })
}

/// Parses a binding's printed keys into an egui key and its shift state.
///
/// Returning `None` for an unparsed binding leaves that key inert rather than
/// silently bound to something else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ParsedBinding {
    key: egui::Key,
    shift: Option<bool>,
    control: bool,
}

fn parse_binding(keys: &str) -> Option<ParsedBinding> {
    let (name, shift, control) = if let Some(rest) = keys.strip_prefix("Shift+") {
        (rest, Some(true), false)
    } else if let Some(rest) = keys.strip_prefix("Ctrl+") {
        (rest, Some(false), true)
    } else {
        // A logical plus key normally requires Shift on a physical US layout,
        // but other layouts do not. Match its logical value with either state.
        (keys, (keys != "+").then_some(false), false)
    };
    let key = match name {
        "Space" => egui::Key::Space,
        "\u{2191}" => egui::Key::ArrowUp,
        "\u{2193}" => egui::Key::ArrowDown,
        "\u{2190}" => egui::Key::ArrowLeft,
        "\u{2192}" => egui::Key::ArrowRight,
        "Home" => egui::Key::Home,
        "End" => egui::Key::End,
        "Esc" => egui::Key::Escape,
        "F1" => egui::Key::F1,
        "F11" => egui::Key::F11,
        "+" => egui::Key::Plus,
        "\u{2212}" => egui::Key::Minus,
        single => egui::Key::from_name(single)?,
    };
    Some(ParsedBinding {
        key,
        shift,
        control,
    })
}

impl eframe::App for Console {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.map_keyboard_focus = None;
        self.map_context.poll();

        // The backend's answer for this frame, taken once so every panel in it
        // draws the same state. Reading it twice could show a status strip and
        // a map that disagree by one delta.
        let backend = self.client.view();
        self.backend = match self.screenshot.as_mut() {
            Some(capture) => capture.backend_view(backend),
            None => backend,
        };
        let display_now = std::time::Instant::now();
        let replay_clock_stale = self.backend.replay_clock_stale_at(display_now);
        self.projection_cache
            .refresh(&self.backend, display_now, &mut self.projected);
        if let Some(delay) = self.projection_cache.repaint_after(display_now) {
            ctx.request_repaint_after(delay);
        }
        self.site_ui.reconcile(&self.projected, &self.backend);
        if self.projected.jma_bulletin().is_none() {
            self.selected_jma_station.clear();
        }

        let context_ready = scene::map_bounds(&self.projected).is_ok_and(|bounds| bounds.is_some())
            && self.map_context.ready().is_some();
        let live_report = self.backend.mode == Some(eew_protocol::BackendMode::LiveShadow);
        // Screenshot setup remains independent of whether a CPU report was requested.
        let report_representative_ready = (live_report && self.backend.connection.is_current()
            || self
                .backend
                .position_s()
                .is_some_and(|position| position + f64::EPSILON >= self.replay_duration_s()))
            && context_ready;
        let replay_end = self.replay_duration_s();
        let mut active_capture_ready = false;
        if let Some(report) = self.frame_report.as_mut() {
            report.prepare(&self.backend, |request| {
                self.client.request_from(&self.backend, request)
            });
            let ready = report.ready(&self.backend, replay_end) && context_ready;
            active_capture_ready = ready && !self.projected.arrival_fields().is_empty();
            if report.record(
                frame.info().cpu_usage,
                &self.backend,
                ready,
                ctx.viewport_rect().size(),
            ) {
                report.write(&mut std::io::stdout());
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint();
        }
        self.ensure_map_camera(self.map_viewport, ctx.pixels_per_point());
        let waveform_capture_ready = self.view == View::Waveforms
            && self.backend.connection.is_current()
            && self.projected.session().is_some_and(|session| {
                session["channels"].as_array().is_some_and(|channels| {
                    !channels.is_empty()
                        && channels.iter().all(|channel| {
                            channel
                                .as_str()
                                .is_some_and(|source| self.projected.viewport(source).is_some())
                        })
                })
            });
        let capture_ready =
            report_representative_ready || active_capture_ready || waveform_capture_ready;
        let mut ready_for_capture = false;
        if let Some(capture) = self.screenshot.as_mut() {
            ready_for_capture = capture.ready(
                capture_ready,
                self.map_context.ready().is_some(),
                &self.backend,
            );
            if capture.take_setup(ready_for_capture) {
                let capture_view = screenshot::argument("--screenshot-view");
                let map_sites = capture_view.as_deref() == Some("map-sites");
                if let Some(view) = capture_view.as_deref().and_then(View::for_capture) {
                    self.view = view;
                }
                if screenshot::argument("--screenshot-focus").as_deref() == Some("navigation") {
                    ctx.memory_mut(|memory| memory.request_focus(self.view.focus_id()));
                }
                if capture_view.as_deref() == Some("sites") || map_sites {
                    if map_sites {
                        self.tab = SideTab::Sites;
                    } else {
                        self.view = View::Sites;
                    }
                    if let Some(id) = screenshot::argument("--screenshot-site") {
                        self.site_ui.select_for_capture(
                            &self.projected,
                            &id,
                            &screenshot::argument("--screenshot-site-tab")
                                .unwrap_or_else(|| "overview".to_owned()),
                        );
                    }
                }
                self.selected_field = screenshot::argument("--screenshot-field");
                if self.selected_field.is_some() || map_sites {
                    self.inspector_visible = true;
                }
                if let (Some(id), Some(cell)) = (
                    &self.selected_field,
                    screenshot::argument("--screenshot-cell"),
                ) {
                    self.field_pinned = cell.split_once(',').and_then(|(row, column)| {
                        let field = field_ui::fields(&self.projected)
                            .into_iter()
                            .find(|f| f.id() == id)?;
                        field
                            .grid()
                            .cell_center(row.parse().ok()?, column.parse().ok()?)
                            .ok()
                    });
                }
            }
        }

        // The router sees the same coherent state everything else does. A feed
        // is stale when the console is not following the backend, or when the
        // backend says its own input is not current: an alert drawn over either
        // must not read as a live one.
        let feed_stale = replay_clock_stale
            || !self.backend.connection.is_current()
            || self
                .projected
                .feed()
                .is_some_and(|feed| !matches!(feed.link_state, eew_backend::LinkState::Connected));
        for action in self.alerts.observe(
            &self.backend.products,
            self.backend.service_instance_id.as_deref(),
            feed_stale,
        ) {
            match action {
                alerts::Action::Present(presentation) => {
                    // Replacement, not accumulation: five revisions of one
                    // decision are one event, and a stack of five is a user
                    // scrolling to find which is current.
                    self.presentations.retain(|held| held.id != presentation.id);
                    self.presentations.push(presentation);
                }
                alerts::Action::Withdraw { id, .. } => {
                    self.presentations.retain(|held| held.id != id);
                }
                // Audio is not delivered in this build. The gate is closed, so
                // the router never emits these; matching them here keeps the
                // decision explicit rather than a missing arm.
                alerts::Action::StartAudio { .. } | alerts::Action::StopAudio { .. } => {}
            }
        }

        if self.requests.service(&self.client, &self.backend) {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        if self.requests.opening_session() {
            egui::TopBottomPanel::top("opening_replay").show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Opening replayâ€¦ The current session remains visible.");
                });
            });
        }
        if let Some(failure) = self.requests.session_failure() {
            let shareable_capture = self
                .screenshot
                .as_ref()
                .is_some_and(screenshot::Capture::omits_private_sites);
            egui::TopBottomPanel::top("archive_open_failure").show(ctx, |ui| {
                ui.label(RichText::new("Archive open failed").color(paint(status::WARN)));
                if !shareable_capture {
                    ui.label(failure);
                }
            });
        }
        if let Some(failure) = self.requests.failure {
            egui::TopBottomPanel::top("request_delivery_failure").show(ctx, |ui| {
                ui.label(egui::RichText::new(failure).color(paint(status::WARN)));
            });
        }

        // The backend's monotonic replay motor advances science. Rendering
        // requests frames for presentation and sends deliberate controls only.
        // Animation needs frames, so a running clock asks for the next one.
        // Nothing else does: a delta arriving between frames wakes the console
        // from the connection worker, which is what makes a paused console cost
        // nothing. Repainting merely because a backend is connected burned
        // about four percent of a core doing nothing, which planning document
        // 14 section 11 forbids.
        if self.backend.may_animate_at(display_now) {
            ctx.request_repaint();
        }

        self.disclaimer(ctx);
        if self.view == View::Map {
            self.operator_bar(ctx, replay_clock_stale);
        } else {
            self.app_bar(ctx, replay_clock_stale);
        }
        if self.view != View::Map
            || (self.replay_controls_visible
                && self.backend.mode != Some(eew_protocol::BackendMode::LiveShadow))
        {
            self.transport(ctx, replay_clock_stale);
        }
        if self.view != View::Map {
            self.alert_details_visible = false;
            self.nav_rail(ctx);
        }
        if matches!(self.view, View::Map | View::Stations) {
            self.side_column(ctx);
        }
        let viewport_decision_rows = self.body(ctx, replay_clock_stale, display_now);
        let viewport_decision_rows =
            if self.system_visible || self.alert_details_visible || self.shortcuts_visible {
                None
            } else {
                viewport_decision_rows
            };
        self.system_window(ctx);
        if self.alert_details_visible {
            self.alert_details(ctx, replay_clock_stale);
        }
        if self.archive_open_visible {
            self.archive_open_dialog(ctx);
        }
        self.shortcut_overlay(ctx);
        // Text fields and controls resolve focus and consume input before the
        // canvas/global bindings run. A click-and-type frame must not leak a
        // space into replay control or a letter into a layer toggle.
        self.handle_keys(ctx);
        if let Some(capture) = self.screenshot.as_mut() {
            capture.update(
                ctx,
                ready_for_capture,
                &self.backend,
                viewport_decision_rows,
            );
        }
    }
}

#[cfg(test)]
mod binding_tests {
    use super::*;

    fn key_event(key: egui::Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    #[test]
    fn every_navigation_destination_activates_from_focus_without_replaying() {
        for destination in View::all() {
            let ctx = egui::Context::default();
            install_fonts(&ctx);
            let mut current = View::Map;
            let mut actions = Vec::new();
            for events in [vec![], vec![key_event(egui::Key::Space)]] {
                drop(ctx.run(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        ctx.memory_mut(|memory| memory.request_focus(destination.focus_id()));
                        egui::SidePanel::left("navigation-under-review").show(ctx, |ui| {
                            views::nav_rail(ui, &mut current);
                        });
                        actions = pressed_actions(ctx, None);
                    },
                ));
            }
            assert_eq!(current, destination);
            assert!(actions.is_empty(), "navigation also dispatched {actions:?}");
            assert_eq!(View::for_capture(destination.label()), Some(destination));
        }
    }

    #[test]
    fn typing_in_a_focused_site_label_does_not_trigger_replay_or_layer_shortcuts() {
        for (key, typed) in [
            (egui::Key::Space, " "),
            (egui::Key::I, "i"),
            (egui::Key::P, "p"),
        ] {
            let ctx = egui::Context::default();
            install_fonts(&ctx);
            let id = egui::Id::new("site-label-under-review");
            let mut label = String::from("North");
            let mut actions = Vec::new();
            for events in [
                vec![],
                vec![key_event(key), egui::Event::Text(typed.to_owned())],
            ] {
                drop(ctx.run(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            let response = ui.add(egui::TextEdit::singleline(&mut label).id(id));
                            response.request_focus();
                        });
                        actions = pressed_actions(ctx, None);
                    },
                ));
            }
            assert!(
                label.contains(typed),
                "the field must still receive {typed:?}"
            );
            assert!(
                actions.is_empty(),
                "typing {typed:?} dispatched {actions:?}"
            );
        }
    }

    #[test]
    fn focused_controls_own_space_while_canvas_shortcuts_remain_available() {
        let ctx = egui::Context::default();
        install_fonts(&ctx);
        let control = egui::Id::new("navigation-under-review");
        let canvas = egui::Id::new("map-under-review");
        for (focused, key, expected) in [
            (control, egui::Key::Space, vec![]),
            (control, egui::Key::F1, vec![Action::ToggleShortcuts]),
            (control, egui::Key::F11, vec![Action::ToggleFullscreen]),
            (canvas, egui::Key::Space, vec![Action::PlayPause]),
        ] {
            let mut actions = Vec::new();
            for events in [vec![], vec![key_event(key)]] {
                drop(ctx.run(
                    egui::RawInput {
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            let rect = ui.available_rect_before_wrap();
                            ui.interact(rect, focused, egui::Sense::click())
                                .request_focus();
                        });
                        actions = pressed_actions(ctx, Some(canvas));
                    },
                ));
            }
            assert_eq!(actions, expected);
        }
    }

    #[test]
    fn fullscreen_shortcut_uses_reported_window_state_and_ignores_held_key() {
        let ctx = egui::Context::default();
        let frame = |fullscreen, pressed, expected| {
            let mut input = egui::RawInput::default();
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .expect("root viewport")
                .fullscreen = fullscreen;
            input.events.push(egui::Event::Key {
                key: egui::Key::F11,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
            let output = ctx.run(input, |ctx| {
                for action in pressed_actions(ctx, None) {
                    assert_eq!(action, Action::ToggleFullscreen);
                    toggle_fullscreen(ctx);
                }
            });
            let mut commands = output.viewport_output[&egui::ViewportId::ROOT]
                .commands
                .iter()
                .filter_map(|cmd| match cmd {
                    egui::ViewportCommand::Fullscreen(state) => Some(*state),
                    _ => None,
                });
            assert_eq!(commands.next(), expected);
            assert_eq!(commands.next(), None);
        };
        frame(Some(false), true, Some(true));
        frame(Some(true), true, None);
        frame(Some(true), false, None);
        frame(Some(true), true, Some(false));
        frame(Some(false), false, None);
        frame(None, true, None);
    }

    #[test]
    fn post_event_replay_control_reaches_model_ready_time_without_rewriting_raw_span() {
        let mut session = serde_json::json!({"start_unix_nanos":1_000_000_000,"end_exclusive_unix_nanos":11_000_000_000_i64});
        assert_eq!(historical_replay_duration_seconds(&session), Some(10.0));
        session["post_event_review_development"] = serde_json::json!({"enabled":true,"available":true,"review_available_unix_nanos":13_000_000_000_i64});
        assert_eq!(historical_replay_duration_seconds(&session), Some(12.0));
        assert_eq!(
            session["end_exclusive_unix_nanos"].as_i64(),
            Some(11_000_000_000)
        );
        session["post_event_review_development"]["available"] = serde_json::json!(false);
        assert_eq!(historical_replay_duration_seconds(&session), Some(10.0));
        session["post_event_review_development"]["available"] = serde_json::json!(true);
        session["post_event_review_development"]["review_available_unix_nanos"] =
            serde_json::json!("unknown");
        assert_eq!(historical_replay_duration_seconds(&session), Some(10.0));
        session["post_event_review_development"]["review_available_unix_nanos"] =
            serde_json::json!(9_000_000_000_i64);
        assert_eq!(historical_replay_duration_seconds(&session), Some(10.0));
    }

    #[test]
    fn explicit_backend_pins_validate_without_silent_unsigned_fallback() {
        let parse = |args: &[&str]| backend_trust_arguments(args.iter().map(|s| (*s).to_owned()));
        assert!(parse(&[]).unwrap().is_none());
        let public = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
        assert_eq!(
            parse(&["--trusted-backend-key", public])
                .unwrap()
                .unwrap()
                .len(),
            1
        );
        for args in [
            vec!["--trusted-backend-key"],
            vec!["--trusted-backend-key", "bad"],
            vec![
                "--trusted-backend-key",
                public,
                "--trusted-backend-key",
                public,
            ],
        ] {
            assert!(parse(&args).is_err());
        }
    }

    #[test]
    fn every_visible_binding_is_dispatchable() {
        for binding in BINDINGS {
            assert!(
                parse_binding(binding.keys).is_some(),
                "visible binding {:?} cannot be parsed",
                binding.keys
            );
        }
    }

    #[test]
    fn timeline_and_camera_arrows_have_distinct_modifiers() {
        assert_eq!(
            parse_binding("\u{2190}"),
            Some(ParsedBinding {
                key: egui::Key::ArrowLeft,
                shift: Some(false),
                control: false,
            })
        );
        assert_eq!(
            parse_binding("Ctrl+\u{2190}"),
            Some(ParsedBinding {
                key: egui::Key::ArrowLeft,
                shift: Some(false),
                control: true,
            })
        );
        assert_eq!(
            parse_binding("+"),
            Some(ParsedBinding {
                key: egui::Key::Plus,
                shift: None,
                control: false,
            })
        );
    }
}

impl Console {
    /// Section 8.5: always visible, never dismissable.
    fn disclaimer(&self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("disclaimer")
            .min_height(chrome::DISCLAIMER_H)
            .frame(
                egui::Frame::NONE
                    .fill(paint(status::WARN_DIM))
                    .inner_margin(egui::Margin::symmetric(rhythm::PANEL_PADDING_INSET, 3)),
            )
            .show(ctx, |ui| {
                let text = if self.backend.mode == Some(eew_protocol::BackendMode::LiveShadow) {
                    "EXPERIMENTAL LIVE SHADOW · HOST CLOCK UNQUALIFIED · PROTECTIVE ACTION DISABLED"
                } else {
                    DISCLAIMER
                };
                ui.vertical_centered(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(text)
                                .size(theme::SMALL_PT)
                                .color(paint(status::WARN)),
                        )
                        .wrap()
                        .halign(egui::Align::Center),
                    );
                });
            });
    }

    fn app_bar(&mut self, ctx: &egui::Context, replay_clock_stale: bool) {
        egui::TopBottomPanel::top("app_bar")
            .exact_height(chrome::APP_BAR_H)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::symmetric(rhythm::PANEL_PADDING_INSET, 0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    // The console's identity over what it is currently doing,
                    // as the reference designs stack a product name over a
                    // subtitle. The subtitle is the mode rather than a tagline:
                    // a reader looking up should learn what they are being
                    // shown, and that it is a replay is the important part.
                    panels::app_bar_identity(ui, APP_NAME, operator::mode_label(self.backend.mode));
                    ui.add_space(rhythm::SECTION_GAP);
                    // The link, in the position the references give a system
                    // status pill. Driven by the backend's own connection
                    // state, so a stale or dropped link reads here first.
                    let (link_text, link_tone) = self.link_summary();
                    chip(ui, &link_text, link_tone);
                    if let Some(feed) = self.projected.feed() {
                        match feed.link_state {
                            eew_backend::LinkState::Lost => chip(ui, "Input lost", Tone::Fail),
                            eew_backend::LinkState::Reconnecting => {
                                chip(ui, "Input reconnecting", Tone::Warn)
                            }
                            _ => {}
                        }
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(glyphs::KEYS).clicked() {
                            self.shortcuts_visible = !self.shortcuts_visible;
                        }
                        if ui
                            .selectable_label(self.system_visible, "System status")
                            .clicked()
                        {
                            self.system_visible = !self.system_visible;
                        }
                        if matches!(self.view, View::Map | View::Stations)
                            && panels::side_column_toggle(ui, self.inspector_visible)
                        {
                            self.inspector_visible = !self.inspector_visible;
                        }
                        self.station_loss_status(ui);
                        if !self.presentations.is_empty()
                            && ui
                                .button(format!("Alerts ({})", self.presentations.len()))
                                .clicked()
                        {
                            self.system_visible = true;
                        }
                        if ui.available_width() < 275.0 {
                            return;
                        }
                        // Standing quantities, right to left in the order the
                        // references place them: the clock outermost, then the
                        // counts. Only numbers this console actually holds --
                        // an online/total station ratio would need a station
                        // registry that does not exist, and inventing the
                        // denominator is how a partial network comes to look
                        // complete.
                        let _replay_metric = panels::app_bar_metric(
                            ui,
                            if replay_clock_stale {
                                "last observed"
                            } else {
                                "clock"
                            },
                            &if self.backend.mode == Some(eew_protocol::BackendMode::LiveShadow) {
                                "unqualified".to_owned()
                            } else {
                                self.backend.position_s().map_or_else(
                                    || eew_viz::format::UNAVAILABLE.to_owned(),
                                    eew_viz::format::replay_clock,
                                )
                            },
                            replay_clock_stale.then_some(status::WARN),
                        );
                        ui.add_space(rhythm::CONTROL_GAP);
                        let _product_metric = panels::app_bar_metric(
                            ui,
                            "products",
                            &self.backend.products.len().to_string(),
                            None,
                        );
                        ui.add_space(rhythm::CONTROL_GAP);
                        let (label, count) = self
                            .projected
                            .jma_bulletin()
                            .filter(|_| self.view == View::Map)
                            .map_or(("observations", self.projected.observation_count()), |b| {
                                ("JMA reports", b.data.stations.len())
                            });
                        let _station_metric =
                            panels::app_bar_metric(ui, label, &count.to_string(), None);
                    });
                });
            });
    }

    fn station_loss_status(&self, ui: &mut egui::Ui) {
        if let Some(health) = self.projected.development_station_health()
            && (health.known_loss_events > 0
                || health.discarded_batches > 0
                || health.failure_category.is_some())
        {
            chip(
                ui,
                &format!(
                    "Loss {} / discarded {}{}",
                    health.known_loss_events,
                    health.discarded_batches,
                    if health.failure_category.is_some() {
                        " · failure"
                    } else {
                        ""
                    },
                ),
                Tone::Warn,
            );
        }
    }

    fn transport(&mut self, ctx: &egui::Context, replay_clock_stale: bool) {
        egui::TopBottomPanel::bottom("timeline")
            .exact_height(chrome::TIMELINE_H)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)),
            )
            .show(ctx, |ui| {
                let Some((event, scrub_s)) = replay_timeline(
                    ui,
                    &self.backend,
                    self.projected.session(),
                    self.view == View::Map && self.projected.jma_bulletin().is_some(),
                    replay_clock_stale,
                ) else {
                    return;
                };
                if let Some(action) = event.action {
                    self.apply(ctx, action);
                }
                if event.scrubbed {
                    // Scrubbing pauses first, so a drag does not race the frame
                    // loop's steps for the same position.
                    self.client
                        .request_from(&self.backend, client::Request::Pause);
                    self.client
                        .request_from(&self.backend, client::Request::SeekTo(nanos(scrub_s)));
                }
            });
    }

    fn nav_rail(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("nav_rail")
            .exact_width(NAV_RAIL_W)
            .resizable(false)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::CANVAS))
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                views::nav_rail(ui, &mut self.view);
            });
    }

    fn body(
        &mut self,
        ctx: &egui::Context,
        replay_clock_stale: bool,
        display_now: std::time::Instant,
    ) -> Option<Vec<serde_json::Value>> {
        let mut decision_rows = None;
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(paint(neutral::CANVAS)))
            .show(ctx, |ui| match self.view {
                View::Map => self.map_workspace(ui, replay_clock_stale),
                View::Events => self.padded_scroll(ui, "events", |console, ui| {
                    if let Some(field) = event_view::show(
                        ui,
                        &console.projected,
                        console.backend.mode.is_some()
                            && (replay_clock_stale || !console.backend.connection.is_current()),
                    ) {
                        console.view = View::Map;
                        console.tab = SideTab::Inspect;
                        console.inspector_visible = true;
                        console.selected_field = Some(field);
                        console.field_pinned = None;
                        console.pinned = None;
                    }
                }),
                View::Products => self.padded_scroll(ui, "products", |console, ui| {
                    if console
                        .screenshot
                        .as_ref()
                        .is_some_and(screenshot::Capture::decision_focus)
                    {
                        views::decision_details(
                            ui,
                            &console.projected,
                            Some(decision_rows.insert(Vec::new())),
                        );
                        return;
                    }
                    let clock_s = console.clock_s();
                    views::products(
                        ui,
                        &console.projected,
                        clock_s,
                        console.measure,
                        &console.layers,
                    );
                }),
                View::Stations => self.padded_scroll(ui, "stations", |console, ui| {
                    if let Some(monitor) = console.projected.regional_station_monitor()
                        && let Some(source) =
                            station_monitor::show(ui, &console.backend, monitor, display_now)
                    {
                        console.live_waveform.select(source);
                        console.view = View::Waveforms;
                    }
                    let clock_s = console.clock_s();
                    if let Some(selected) = views::stations(
                        ui,
                        &console.projected,
                        clock_s,
                        console.selected_motion.as_ref(),
                    ) {
                        console.tab = SideTab::Inspect;
                        console.selected_station_observation = None;
                        console.selected_motion = Some(selected);
                        console.inspector_visible = true;
                        console.pinned = None;
                    }
                }),
                View::Waveforms => {
                    if self.backend.mode == Some(eew_protocol::BackendMode::LiveShadow) {
                        waveform_view::live::show(self, ui, display_now);
                    } else {
                        self.waveforms(ui, replay_clock_stale);
                    }
                }
                View::Sites => self.padded_scroll(ui, "sites", |console, ui| {
                    if console.capture_omits_private_sites() {
                        theme::note(ui, "Monitored sites are hidden in this capture.");
                        return;
                    }
                    if let Some(outbound) = site_ui::workspace(
                        ui,
                        &mut console.site_ui,
                        &console.projected,
                        &console.backend,
                        client::now_timestamp(),
                    ) {
                        console.site_ui.dispatch(outbound, &console.client);
                    }
                }),
                View::Provenance => self.padded_scroll(ui, "provenance", |console, ui| {
                    views::provenance(ui, &console.projected);
                }),
            });
        decision_rows
    }

    fn capture_omits_private_sites(&self) -> bool {
        self.screenshot
            .as_ref()
            .is_some_and(screenshot::Capture::omits_private_sites)
    }

    fn padded_scroll(
        &mut self,
        ui: &mut egui::Ui,
        id: &str,
        contents: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        egui::Frame::NONE
            .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET + 4))
            .show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(id.to_owned())
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.heading(self.view.label());
                        ui.add_space(8.0);
                        contents(self, ui);
                    });
            });
    }

    /// The waveform surface: one lane per channel the session offers.
    ///
    /// Viewports are requested for the channels the *backend* named, not for
    /// whatever the console happens to have drawn before. A console that
    /// requested channels of its own choosing would be asking about material
    /// that may not exist in the open session.
    fn waveforms(&mut self, ui: &mut egui::Ui, replay_clock_stale: bool) {
        let channels = self.projected.session_channels();

        if channels.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.30);
                ui.heading("Waveforms");
                ui.add_space(8.0);
                ui.label(if self.projected.session().is_some() {
                    "The open session contains no waveform channels."
                } else {
                    "Open a historical session to view recorded traces."
                });
                if self.projected.session().is_none() {
                    ui.add_space(8.0);
                    ui.monospace("eew-console --session <descriptor.json>");
                }
            });
            return;
        }

        // One request per channel per window, and only when the window changed.
        // Asking every frame would turn a resize into a request storm.
        self.request_viewports(&channels, ui.available_width(), ui.ctx());

        let traces: Vec<waveform_view::Trace<'_>> = channels
            .iter()
            .filter_map(|source| {
                self.projected
                    .viewport(source)
                    .map(|viewport| waveform_view::Trace {
                        canonical_source: source.as_str(),
                        viewport,
                    })
            })
            .collect();

        if traces.is_empty() {
            ui.label(
                RichText::new("Waiting for the first viewport from the backend.")
                    .color(paint(neutral::TEXT_SECONDARY)),
            );
            return;
        }

        let markers =
            waveform_view::project_markers(self.projected.detections(), self.projected.picks());
        let cursor = waveform_view::replay_cursor(&self.backend, replay_clock_stale);
        let footer = self.projected.session().map(|session| {
            let evidence = session
                .get("evidence_class")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unstated");
            let identity = session
                .get("session_id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("unnamed");
            let refused = session
                .get("records_refused")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let mut strip = format!(
                "SESSION {identity} \u{b7} {} \u{b7} raw counts as admitted",
                evidence.replace('_', " ")
            );
            if refused > 0 {
                // Said here rather than only in the status rail: a reader
                // looking at a thin trace needs to know the thinness was
                // reported, not discovered by them.
                strip.push_str(&format!(" \u{b7} {refused} record(s) refused"));
            }
            strip
        });
        waveform_view::show(
            ui,
            &traces,
            &markers,
            waveform_view::TimeScope::Replay(cursor),
            &mut self.selected_channel,
            &mut self.reveal_waveform_channel,
            footer.as_deref(),
        );
    }

    /// Admit each channel independently and retain unqueued display intent.
    fn request_viewports(&mut self, channels: &[String], width: f32, ctx: &egui::Context) {
        if self.requests.viewports(
            &self.client,
            &self.backend,
            channels,
            self.waveform_window(),
            nanos_points(width),
            |source| self.projected.viewport(source).is_some(),
        ) {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    /// The span the waveform view is showing.
    ///
    /// The whole session for now. Panning and zooming are the next thing this
    /// grows, and they change only this function: the request already carries
    /// an explicit range rather than an implicit "everything".
    fn waveform_window(&self) -> (i64, i64) {
        self.projected
            .session()
            .and_then(|session| {
                let start = session.get("start_unix_nanos")?.as_i64()?;
                let end = session.get("end_exclusive_unix_nanos")?.as_i64()?;
                Some((start, end))
            })
            .unwrap_or((0, 1))
    }

    fn map(&mut self, ui: &mut egui::Ui, replay_clock_stale: bool) {
        let available = ui.available_rect_before_wrap();
        let inset = rhythm::PANEL_PADDING;
        let map_controls_rect = egui::Rect::from_min_size(
            egui::pos2(available.left() + inset, available.top() + inset),
            egui::vec2(panels::MAP_CONTROLS_W, panels::MAP_CONTROLS_H),
        );
        self.map_viewport = VizRect::new(
            available.min.x,
            available.min.y,
            available.width(),
            available.height(),
        );
        self.ensure_map_camera(self.map_viewport, ui.ctx().pixels_per_point());

        let response = ui
            .allocate_rect(available, egui::Sense::click_and_drag())
            .on_hover_cursor(if self.site_ui.map_pick_armed() {
                egui::CursorIcon::Crosshair
            } else {
                egui::CursorIcon::Grab
            });
        self.map_keyboard_focus = Some(response.id);

        let scientific_layers = scene::build_layers(
            &self.projected,
            self.map_camera.as_ref(),
            self.map_viewport,
            self.backend.position_s(),
            scene::SceneOptions {
                cell_edges: self.cell_edges,
                measure: self.measure,
                layers: &self.layers,
                pinned: self.pinned.as_ref().map(|cell| (cell.row, cell.column)),
                selected_site_id: self
                    .site_ui
                    .selected_site_id()
                    .map(eew_protocol::OpaqueId::as_str),
                selected_motion_id: self
                    .selected_motion
                    .as_ref()
                    .map(eew_protocol::OpaqueId::as_str),
            },
        );
        let rendered_context = self.rendered_context(
            scene::pixels(available.right().ceil()),
            scene::pixels(available.bottom().ceil()),
        );
        let camera_text = scene::camera_status_text_with_context(
            &self.projected,
            self.map_camera.as_ref(),
            self.map_camera_error,
            rendered_context.is_some(),
        );
        let (camera_note, camera_limited) = self.camera_map_note();
        let catalogue_note = self.projected.catalogue_map_origin().map_or_else(String::new, |(authority,point)|
            format!("Reviewed catalogue epicentre from {authority}, {:.3} degrees latitude, {:.3} degrees longitude.",point.latitude_deg(),point.longitude_deg()));
        let accessible_map = format!(
            "{camera_text} {camera_note}. {catalogue_note} {} {} {} {}",
            self.context_accessibility_text(rendered_context.as_deref()),
            site_ui::map_accessibility_text(&self.projected, self.site_ui.selected_site_id(),),
            motion_ui::accessibility_text(&self.projected, self.selected_motion.as_ref()),
            field_ui::accessibility_text(
                &self.projected,
                self.selected_field.as_deref(),
                self.field_pinned.as_ref()
            )
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Label, true, accessible_map.clone())
        });
        if let Some(context) = rendered_context.as_deref() {
            paint::paint_context_base(ui.painter(), context.scene());
        }
        let projection = scene::map_projection(&self.projected, self.map_camera.as_ref());
        let map_painter = ui.painter_at(available);
        let regional =
            projection.filter(|p| rendered_context.is_some() && atlas::visible(*p, available));
        if let Some(projection) = regional
            && let Ok(atlas) = self
                .atlas
                .get_or_insert_with(|| atlas::Atlas::load(ui.ctx()))
        {
            atlas.relief(&map_painter, projection);
        }
        paint::paint_surface(&map_painter, scientific_layers.surface());
        if let Some(context) = rendered_context.as_deref() {
            paint::paint_context_detail(ui.painter(), context.scene());
            if let (Some(projection), Some(Ok(atlas))) = (regional, self.atlas.as_ref()) {
                atlas.roads(&map_painter, projection);
            }
        }
        if self.layers.is_on(Layer::Stations)
            && let Some((review, proj)) = self.projected.jma_bulletin().zip(projection)
        {
            review.paint(&map_painter, proj, Some(self.selected_jma_station.as_str()));
        }
        paint::paint_scene(ui.painter(), scientific_layers.marks());
        let reference_label = self
            .projected
            .catalogue_map_origin()
            .zip(projection)
            .and_then(|((authority, point), proj)| {
                paint::catalogue_origin(&map_painter, proj.project_point(point), authority)
            });
        if self.layers.is_on(Layer::Stations)
            && let (Some(id), Some(proj)) =
                (self.selected_station_observation.as_deref(), projection)
            && let Some(station) = self
                .projected
                .stations()
                .iter()
                .find(|s| s.observation_id == id)
        {
            let anchor = proj.project_point(&station.location);
            map_painter.circle_stroke(
                egui::pos2(anchor.x, anchor.y),
                12.0,
                egui::Stroke::new(2.0_f32, paint(neutral::ACCENT)),
            );
        }
        if let (Some(id), Some(point)) = (&self.selected_field, &self.field_pinned) {
            let mut held = eew_viz::raster::Scene::new(
                scientific_layers.marks().width(),
                scientific_layers.marks().height(),
                neutral::CANVAS,
            );
            field_ui::push_held_cell(
                &mut held,
                &self.projected,
                id,
                point,
                self.map_camera.as_ref(),
            );
            paint::paint_scene(ui.painter(), &held);
        }

        // An empty canvas and a canvas with nothing on it look identical, and
        // they mean opposite things: one is a backend that has published no
        // geography yet, the other is a map drawn over a region where nothing
        // is happening. The map says which.
        if self.map_camera.is_none() || self.map_camera_error.is_some() {
            ui.painter().text(
                available.center(),
                egui::Align2::CENTER_CENTER,
                self.map_camera_error.map_or_else(
                    || match self.backend.connection {
                        client::Connection::Compatible
                            if !self.projected.station_motion().is_empty() =>
                        {
                            "No admitted motion positions for this map. Inspect observations in Stations."
                                .to_owned()
                        }
                        client::Connection::Compatible => {
                            "No geographic product has been published yet.".to_owned()
                        }
                        client::Connection::Connecting => "Connecting to the backend".to_owned(),
                        _ => "No backend state to draw.".to_owned(),
                    },
                    |error| error.to_string(),
                ),
                FontId::new(theme::BODY_PT, FontFamily::Proportional),
                paint(neutral::TEXT_SECONDARY),
            );
        }

        // Map chrome sits above the scene: identity top-right, watermark and
        // hidden-layer notice bottom-left.
        let chrome_rect = egui::Rect::from_min_max(
            egui::pos2(available.left() + inset, available.top() + inset),
            egui::pos2(available.right() - inset, available.bottom() - inset),
        );
        // Graticule and scale labels first: they belong to the frame, and a
        // chip drawn over them should win.
        let scale_rect = scene::scale_bar(&self.projected, self.map_camera.as_ref())
            .map(|bar| panels::scale_label(&map_painter, &bar));
        let zoom_from_fit = self.map_camera.map(MapCameraState::zoom_from_fit);
        let map_controls = ui
            .scope_builder(egui::UiBuilder::new().max_rect(map_controls_rect), |ui| {
                panels::map_controls(ui, zoom_from_fit)
            });

        let key_rect = ui
            .scope_builder(egui::UiBuilder::new().max_rect(chrome_rect), |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                    // No product, no chip. An identity chip with nothing behind it
                    // would name a measure and a model the console was never sent.
                    if let Some((kind, _, _, qualification)) =
                        self.projected.map_field_info(self.measure)
                    {
                        let key = legend::legend(self.surface(), kind, &self.layers);
                        let caption = if self.projected.direct_nowcast(self.measure).is_some() {
                            "Experimental · uncertainty unknown"
                        } else if self.projected.source_prediction(self.measure).is_some() {
                            "Experimental source model"
                        } else {
                            qualification
                        };
                        panels::map_field_key(ui, kind.label(), caption, &key)
                    } else {
                        egui::Rect::NOTHING
                    }
                })
                .inner
            })
            .inner;
        if let Some(action) = map_controls.inner
            && let Some(command) = map_interaction::command_for_action(action, self.map_viewport)
        {
            self.apply_map_command(command);
        }
        let mut notice_chrome = chrome_rect;
        if let Some(scale) = scale_rect {
            notice_chrome.max.x = (scale.left() - rhythm::CONTROL_GAP).max(chrome_rect.left());
        }
        let (alert_rect, details) = operator::map_card(
            ui,
            notice_chrome,
            &self.backend,
            &self.projected,
            &self.presentations,
            replay_clock_stale,
            self.screenshot
                .as_ref()
                .is_some_and(screenshot::Capture::omits_private_sites),
        );
        if details {
            self.alert_details_visible = true;
            self.system_visible = false;
        }
        notice_chrome.max.y = (alert_rect.top() - rhythm::CONTROL_GAP).max(notice_chrome.top());
        let map_notices = panels::map_notices(
            ui,
            notice_chrome,
            map_controls.response.rect.bottom().max(key_rect.bottom()),
            |ui| {
                panels::map_footnote(ui, &self.layers);
                let withheld = self.projected.display_withheld_count();
                if withheld > 0 {
                    panels::context_map_status(
                        ui,
                        &format!(
                            "LIVE DISPLAY Â· {withheld} original product(s) withheld Â· inspect Products for clock/lease/parent reasons"
                        ),
                        true,
                    );
                }
                let (unplaced_detections, unplaced_picks) =
                    self.projected.unplaced_station_products();
                panels::unplaced_products_status(ui, unplaced_detections, unplaced_picks);
                let (context_note, unavailable) =
                    self.context_map_note(rendered_context.as_deref());
                let context_note = match (regional, self.atlas.as_ref()) {
                    (Some(_), Some(Ok(_))) => format!("{context_note} · Regional relief and roads"),
                    (Some(_), Some(Err(_))) => {
                        format!("{context_note} · Regional detail unavailable")
                    }
                    _ => context_note,
                };
                panels::context_map_status(ui, &context_note, unavailable);
                panels::camera_map_status(ui, &camera_note, camera_limited);
            },
        );

        // Labels avoid the scientific marks and measured map furniture. They
        // have no hit boxes and never affect either field sampling or picking.
        if let Some(proj) = projection {
            let mut occupied = scene::context_label_avoidance(
                &self.projected,
                self.map_camera.as_ref(),
                self.pinned.as_ref().map(|cell| cell.point),
            )
            .into_iter()
            .map(|r| egui::Rect::from_min_size(egui::pos2(r.x, r.y), egui::vec2(r.width, r.height)))
            .collect::<Vec<_>>();
            occupied.extend([
                map_controls.response.rect,
                key_rect,
                map_notices.inner_rect,
                alert_rect,
            ]);
            occupied.extend(scale_rect);
            occupied.extend(reference_label);
            if self.layers.is_on(Layer::Graticule) {
                let data_rect = proj.content();
                let rect = egui::Rect::from_min_size(
                    egui::pos2(data_rect.x, data_rect.y),
                    egui::vec2(data_rect.width, data_rect.height),
                )
                .intersect(available);
                panels::graticule_labels(&map_painter, &proj, rect, &occupied);
            }
            if let Some(context) = &rendered_context {
                paint::paint_visible_context_labels(&map_painter, context.labels(), &occupied);
                occupied.extend(context.labels().iter().map(|l| {
                    egui::Rect::from_center_size(
                        egui::pos2(l.anchor.x, l.anchor.y),
                        egui::vec2(l.bounds.width, l.bounds.height),
                    )
                }));
            }
            atlas::labels(
                &map_painter,
                proj,
                &self.projected,
                self.layers.is_on(Layer::Stations),
                regional.and_then(|_| self.atlas.as_ref()?.as_ref().ok()),
                rendered_context.as_ref().map_or(&[], |c| c.labels()),
                occupied,
            );
        }
        self.hovered = response
            .hover_pos()
            .filter(|position| {
                !map_controls.response.rect.contains(*position)
                    && !key_rect.contains(*position)
                    && !map_notices.inner_rect.contains(*position)
                    && !alert_rect.contains(*position)
            })
            .map(|position| Point::new(position.x, position.y));
        let pointer_over_chrome = response.hover_pos().is_some_and(|position| {
            map_controls.response.rect.contains(position)
                || key_rect.contains(position)
                || map_notices.inner_rect.contains(position)
                || alert_rect.contains(position)
        });
        if !pointer_over_chrome && response.dragged_by(egui::PointerButton::Primary) {
            let delta = response.drag_delta();
            self.apply_map_command(map_interaction::MapCommand::Pan {
                delta_x: delta.x,
                delta_y: delta.y,
            });
        }
        if response.hovered()
            && !pointer_over_chrome
            && let Some(anchor) = self.hovered
        {
            let wheel_y = ui.ctx().input(|input| input.smooth_scroll_delta.y);
            if let Some(command) = map_interaction::command_for_wheel(wheel_y, anchor) {
                self.apply_map_command(command);
                ui.ctx()
                    .input_mut(|input| input.smooth_scroll_delta.y = 0.0);
            }
        }
        if !pointer_over_chrome && response.double_clicked() {
            response.request_focus();
            self.apply_map_command(map_interaction::MapCommand::FitAll);
        } else if !pointer_over_chrome
            && response.clicked()
            && let Some(point) = self.hovered
        {
            response.request_focus();
            let projection = scene::map_projection(&self.projected, self.map_camera.as_ref());
            let captured = projection.is_some_and(|projection| {
                let content = projection.content();
                let inside = point.x >= content.x
                    && point.x <= content.right()
                    && point.y >= content.y
                    && point.y <= content.bottom();
                if !inside || !self.site_ui.map_pick_armed() {
                    return false;
                }
                let (latitude, longitude) = projection.unproject(point);
                self.site_ui
                    .accept_map_pick(latitude, longitude, client::now_timestamp())
            });
            self.selected_station_observation = None;
            self.selected_jma_station.clear();
            if captured {
                self.selected_motion = None;
                self.field_pinned = None;
                self.tab = SideTab::Sites;
                self.inspector_visible = true;
                self.pinned = None;
            } else if let Some(site_id) =
                scene::site_at(&self.projected, self.map_camera.as_ref(), point)
            {
                self.selected_motion = None;
                self.field_pinned = None;
                self.site_ui.select_from_map(
                    site_id,
                    self.backend.connection.is_current(),
                    &self.client,
                );
                self.tab = SideTab::Sites;
                self.inspector_visible = true;
                self.pinned = None;
            } else if !self.site_ui.map_pick_armed()
                && self.layers.is_on(Layer::Stations)
                && let Some((review, proj)) = self.projected.jma_bulletin().zip(projection)
                && let Some(station) = review.station_at(proj, point)
            {
                self.selected_jma_station.clone_from(&station.code);
                self.selected_motion = None;
                self.field_pinned = None;
                self.pinned = None;
                self.selected_field = None;
                self.inspector_visible = true;
                self.tab = SideTab::Inspect;
            } else if !self.site_ui.map_pick_armed()
                && self.layers.is_on(Layer::Stations)
                && let Some(id) = scene::motion_at(&self.projected, self.map_camera.as_ref(), point)
            {
                self.tab = SideTab::Inspect;
                self.selected_motion = Some(id);
                self.field_pinned = None;
                self.inspector_visible = true;
                self.pinned = None;
            } else if !self.site_ui.map_pick_armed()
                && self.layers.is_on(Layer::Stations)
                && let Some(proj) = projection
                && let Some((_, observation)) = self
                    .projected
                    .stations()
                    .iter()
                    .filter_map(|station| {
                        let anchor = proj.project_point(&station.location);
                        let distance = (point.x - anchor.x).hypot(point.y - anchor.y);
                        (distance <= 10.0).then_some((distance, station))
                    })
                    .min_by(|(a, _), (b, _)| a.total_cmp(b))
            {
                self.selected_station_observation = Some(observation.observation_id.clone());
                self.selected_motion = None;
                self.field_pinned = None;
                self.pinned = None;
                self.tab = SideTab::Inspect;
                self.inspector_visible = true;
            } else if !self.site_ui.map_pick_armed() && self.selected_field.is_some() {
                self.selected_motion = None;
                self.pinned = None;
                self.tab = SideTab::Inspect;
                self.field_pinned = projection.and_then(|p| field_ui::geographic_focus(&p, point));
                self.inspector_visible = true;
            } else if !self.site_ui.map_pick_armed() {
                self.selected_motion = None;
                // A click off the grid clears the pin rather than holding a
                // cell the reader did not choose. Armed site capture is kept
                // until an eligible click or explicit cancellation.
                self.pinned = projection
                    .zip(self.projected.inspection_grid(self.measure))
                    .and_then(|(projection, grid)| {
                        projection
                            .cell_at(grid, point)
                            .map(|(row, column)| HeldCell {
                                row,
                                column,
                                grid: grid.clone(),
                                point,
                            })
                    });
                if self.pinned.is_some() {
                    self.tab = SideTab::Inspect;
                    self.inspector_visible = true;
                }
            }
        }
    }

    fn shortcut_overlay(&mut self, ctx: &egui::Context) {
        if !self.shortcuts_visible {
            return;
        }
        let mut open = true;
        egui::Window::new("Keyboard")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_3))
                    .stroke(Stroke::new(rhythm::HAIRLINE, paint(neutral::BORDER_STRONG)))
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET + 4)),
            )
            .show(ctx, |ui| {
                ui.set_max_width(420.0);
                panels::shortcuts(ui);
            });
        self.shortcuts_visible = open;
    }
}
