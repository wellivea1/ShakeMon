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
mod client;
mod context;
mod field_ui;
mod frame_report;
mod glyphs;
mod map_interaction;
mod motion_ui;
mod paint;
mod panels;
mod projection;
mod requests;
mod scene;
mod screenshot;
mod site_fields;
mod site_ui;
mod theme;
mod views;
mod waveform_view;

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
                "EEW Console \u{2014} experimental replay"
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
                Box::new(Console::new(&cc.egui_ctx, backend_endpoint()?))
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
const NAV_RAIL_W: f32 = 62.0;

/// The console's name, as the application bar states it.
///
/// Deliberately not a version string. A version in the bar invites a reader to
/// treat the number as a release identity, and this is experimental software
/// whose build identity is already carried on every product it draws.
const APP_NAME: &str = "EEW Console";

/// Default height of the layer and legend tabs above the inspector.
///
/// Draggable, because neither list fits one fixed height: the layer control is
/// ten rows and the full legend is longer still, and which of the two the
/// reader needs open depends on what they are doing.
const TAB_PANE_H: f32 = 320.0;
/// Smallest useful height for that pane.
const TAB_PANE_MIN_H: f32 = 120.0;

/// Width kept clear at the map's top right for the product identity chip.
const IDENTITY_CHIP_RESERVE: f32 = 380.0;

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
    let mut arguments = arguments;
    let mut keys = Vec::new();
    while let Some(argument) = arguments.next() {
        if argument == "--trusted-backend-key" {
            let value = arguments
                .next()
                .ok_or("--trusted-backend-key requires lowercase public-key hex")?;
            let key = eew_protocol::signed::TrustedBackendKey::from_hex(&value)
                .map_err(|e| e.to_string())?;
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
    /// Exact original window identity; expiry does not leave its values visible.
    selected_motion: Option<eew_protocol::OpaqueId>,
    /// Original field identity and a held geographic point, independent of the
    /// painted surface's native row/column and camera pixels.
    selected_field: Option<String>,
    field_pinned: Option<eew_products::geometry::GeoPoint>,
    field_map_controls: bool,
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
    pinned: Option<(u32, u32, Point)>,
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
    fn new(context: &egui::Context, endpoint: String) -> Self {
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
            screenshot: screenshot::Capture::from_arguments(),
            alerts: alerts::Router::new(alerts::Preferences::default()),
            presentations: Vec::new(),
            requests: requests::UiRequests::new(session_argument()),
            selected_channel: None,
            selected_motion: None,
            selected_field: None,
            field_pinned: None,
            field_map_controls: false,
            view: if screenshot::argument("--screenshot-view").as_deref() == Some("waveforms") {
                View::Waveforms
            } else {
                View::Map
            },
            tab: SideTab::Layers,
            // Start with supporting detail collapsed so the scientific map
            // owns the first frame. The labelled edge tab and keyboard binding
            // keep layers, legend, sites, and inspection one action away.
            inspector_visible: false,
            shortcuts_visible: false,
            layers: LayerSet::default(),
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
        let focus = match (self.pinned, self.hovered) {
            (Some((_, _, point)), _) => scene::Focus {
                point,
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
        let Some((row, column, _)) = self.pinned else {
            return;
        };
        self.pinned = self
            .projected
            .grid()
            .zip(scene::map_projection(
                &self.projected,
                self.map_camera.as_ref(),
            ))
            .and_then(|(grid, projection)| {
                grid.cell_center(row, column)
                    .ok()
                    .map(|center| (row, column, projection.project_point(&center)))
            });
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
            self.pinned.map(|(_, _, point)| point),
        );
        match self.context_render_cache.render(
            loaded.decoded(),
            projection,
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
            self.client.request(client::Request::Pause);
        }
        if delta_s >= 0.0 {
            self.client.request(client::Request::StepForward(step_ns));
        } else {
            // Backwards is a seek, because only the backend knows where the
            // position is: subtracting locally would be computing replay time.
            self.client.request(client::Request::SeekTo(nanos(
                self.clock_s() - delta_s.abs(),
            )));
        }
    }

    /// Applies one action.
    ///
    /// Every branch is reachable from `BINDINGS`, and the exhaustive match is
    /// what keeps a new action from being added without a way to trigger it.
    fn apply(&mut self, action: Action) {
        if self.backend.mode == Some(eew_protocol::BackendMode::LiveShadow)
            && matches!(
                action,
                Action::PlayPause
                    | Action::StepBackSmall
                    | Action::StepForwardSmall
                    | Action::StepBackLarge
                    | Action::StepForwardLarge
                    | Action::JumpStart
                    | Action::JumpEnd
            )
        {
            return;
        }
        match action {
            Action::PlayPause => {
                // Asked, not decided. The button reflects what the backend says
                // its clock is doing, so a request that is refused leaves the
                // control showing the truth rather than the intent.
                if self.backend.is_playing() {
                    self.client.request(client::Request::Pause);
                } else {
                    self.client.request(client::Request::Play);
                }
            }
            Action::StepBackSmall => self.step(-0.1),
            Action::StepForwardSmall => self.step(0.1),
            Action::StepBackLarge => self.step(-1.0),
            Action::StepForwardLarge => self.step(1.0),
            Action::JumpStart => {
                self.client.request(client::Request::Reset);
            }
            // The end of the replay is the backend's to know. Asking for a
            // position past it is answered by clamping there, which is one
            // round trip instead of a duration this process would have to
            // learn and keep in step.
            Action::JumpEnd => {
                self.client
                    .request(client::Request::SeekTo(nanos(SECONDS_PER_HOUR)));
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
                self.tab = match self.tab {
                    SideTab::Layers => SideTab::Legend,
                    SideTab::Legend | SideTab::Sites => SideTab::Layers,
                };
            }
            Action::ToggleInspector => self.inspector_visible = !self.inspector_visible,
            Action::ClearPin => self.pinned = None,
            Action::ToggleShortcuts => self.shortcuts_visible = !self.shortcuts_visible,
        }
    }

    /// Translates key presses into actions using the table the overlay renders.
    fn handle_keys(&mut self, ctx: &egui::Context) {
        let pressed = pressed_actions(ctx, self.map_keyboard_focus);
        if !pressed.is_empty() {
            ctx.request_repaint();
        }
        for action in pressed {
            self.apply(action);
        }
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
                if !canvas_or_unfocused && binding.action != Action::ToggleShortcuts {
                    return false;
                }
                let Some(binding) = parse_binding(binding.keys) else {
                    return false;
                };
                let shift_matches = binding
                    .shift
                    .is_none_or(|shift| input.modifiers.shift == shift);
                shift_matches
                    && input.modifiers.ctrl == binding.control
                    && !input.modifiers.alt
                    && !input.modifiers.mac_cmd
                    && input.key_pressed(binding.key)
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
        self.backend = self.client.view();
        let display_now = std::time::Instant::now();
        self.projection_cache
            .refresh(&self.backend, display_now, &mut self.projected);
        if let Some(delay) = self.projection_cache.repaint_after(display_now) {
            ctx.request_repaint_after(delay);
        }
        self.site_ui.reconcile(&self.projected, &self.backend);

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
            report.prepare(&self.backend, |request| self.client.request(request));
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
        if let Some(capture) = self.screenshot.as_mut() {
            let capture_ready = capture.ready(
                capture_ready,
                self.map_context.ready().is_some(),
                &self.backend,
            );
            if capture.take_setup(capture_ready) {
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
                self.inspector_visible = self.selected_field.is_some() || map_sites;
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
            capture.update(ctx, capture_ready, &self.backend);
        }

        // The router sees the same coherent state everything else does. A feed
        // is stale when the console is not following the backend, or when the
        // backend says its own input is not current: an alert drawn over either
        // must not read as a live one.
        let feed_stale = !self.backend.connection.is_current()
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
                    ui.label("Opening replay… The current session remains visible.");
                });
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
        if self.backend.is_playing()
            && self.backend.connection.is_current()
            && self.backend.may_animate()
        {
            ctx.request_repaint();
        }

        self.disclaimer(ctx);
        self.app_bar(ctx);
        self.transport(ctx);
        self.nav_rail(ctx);
        self.status_rail(ctx);
        if self.view != View::Sites {
            self.side_column(ctx);
        }
        self.body(ctx);
        self.shortcut_overlay(ctx);
        // Text fields and controls resolve focus and consume input before the
        // canvas/global bindings run. A click-and-type frame must not leak a
        // space into replay control or a letter into a layer toggle.
        self.handle_keys(ctx);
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
            .exact_height(chrome::DISCLAIMER_H)
            .frame(
                egui::Frame::NONE
                    .fill(paint(status::WARN_DIM))
                    .inner_margin(egui::Margin::symmetric(rhythm::PANEL_PADDING_INSET, 0)),
            )
            .show(ctx, |ui| {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new(DISCLAIMER)
                            .size(theme::SMALL_PT)
                            .color(paint(status::WARN)),
                    );
                });
            });
    }

    fn app_bar(&mut self, ctx: &egui::Context) {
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
                    panels::app_bar_identity(
                        ui,
                        APP_NAME,
                        match self.backend.mode {
                            Some(eew_protocol::BackendMode::LiveShadow) => {
                                "Development live shadow"
                            }
                            Some(eew_protocol::BackendMode::ArchiveReplay) => "Historical replay",
                            Some(eew_protocol::BackendMode::OfflineDemo) => "Authored demo",
                            _ => "Waiting for backend mode",
                        },
                    );
                    ui.add_space(rhythm::SECTION_GAP);
                    // The link, in the position the references give a system
                    // status pill. Driven by the backend's own connection
                    // state, so a stale or dropped link reads here first.
                    let (link_text, link_tone) = self.link_summary();
                    chip(ui, &link_text, link_tone);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(glyphs::KEYS).clicked() {
                            self.shortcuts_visible = !self.shortcuts_visible;
                        }
                        ui.add_space(rhythm::CONTROL_GAP);
                        // A live-mode badge would be fail-coloured and cannot
                        // exist until live mode does.
                        chip(ui, "no warning capability", Tone::Fail);
                        ui.add_space(rhythm::SECTION_GAP);

                        // Standing quantities, right to left in the order the
                        // references place them: the clock outermost, then the
                        // counts. Only numbers this console actually holds --
                        // an online/total station ratio would need a station
                        // registry that does not exist, and inventing the
                        // denominator is how a partial network comes to look
                        // complete.
                        let _replay_metric = panels::app_bar_metric(
                            ui,
                            "clock",
                            &if self.backend.mode == Some(eew_protocol::BackendMode::LiveShadow) {
                                "unqualified".to_owned()
                            } else {
                                self.backend.position_s().map_or_else(
                                    || eew_viz::format::UNAVAILABLE.to_owned(),
                                    eew_viz::format::replay_clock,
                                )
                            },
                            None,
                        );
                        ui.add_space(rhythm::CONTROL_GAP);
                        let _product_metric = panels::app_bar_metric(
                            ui,
                            "products",
                            &self.backend.products.len().to_string(),
                            None,
                        );
                        ui.add_space(rhythm::CONTROL_GAP);
                        let _station_metric = panels::app_bar_metric(
                            ui,
                            "observations",
                            &self.projected.observation_count().to_string(),
                            None,
                        );
                    });
                });
            });
    }

    fn transport(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("timeline")
            .exact_height(chrome::TIMELINE_H)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)),
            )
            .show(ctx, |ui| {
                // The scrub position is a copy. What the user drags is a
                // request; where the playhead actually sits is whatever the
                // backend last reported, so a refused or lost seek shows the
                // truth rather than the intent.
                // The caption states what is actually loaded. Leaving the
                // bundled demo's description under a real session would
                // describe a synthetic relation to someone looking at their own
                // archived records.
                if self.backend.mode == Some(eew_protocol::BackendMode::LiveShadow) {
                    ui.label("Development live shadow · finite capture · host clocks unqualified · no warning delivery");
                    return;
                }
                let caption = self.projected.session().map_or_else(
                    || TRANSPORT_CAPTION.to_owned(),
                    |session| {
                        format!(
                            "Historical session {} \u{b7} {} \u{b7} raw counts as admitted",
                            session
                                .get("session_id")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("unnamed"),
                            session
                                .get("evidence_class")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("unstated")
                                .replace('_', " ")
                        )
                    },
                );
                let duration_s = self.replay_duration_s();
                let mut scrub_s = self.clock_s();
                let event = panels::transport(
                    ui,
                    panels::Transport {
                        clock_s: &mut scrub_s,
                        playing: self.backend.is_playing(),
                        duration_s,
                        caption: &caption,
                    },
                );
                if let Some(action) = event.action {
                    self.apply(action);
                }
                if event.scrubbed {
                    // Scrubbing pauses first, so a drag does not race the frame
                    // loop's steps for the same position.
                    self.client.request(client::Request::Pause);
                    self.client.request(client::Request::SeekTo(nanos(scrub_s)));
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

    fn status_rail(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("status_rail")
            .default_width(chrome::RAIL_W)
            .min_width(chrome::RAIL_MIN_W)
            .resizable(true)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("status_rail_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        panels::external_reference(ui, &self.projected);
                        panels::status_rail(ui, &self.backend, &self.projected);
                        if let Some(id) = panels::alerts(ui, &mut self.alerts, &self.presentations)
                        {
                            // Local acknowledgement. It silences and marks; it
                            // does not cancel, because a user having seen a
                            // warning has not made it stop being true.
                            let _silenced = self.alerts.acknowledge(&id);
                        }
                    });
            });
    }

    fn side_column(&mut self, ctx: &egui::Context) {
        if !self.inspector_visible {
            egui::SidePanel::right("inspector_collapsed")
                .exact_width(chrome::INSPECTOR_COLLAPSED_W)
                .resizable(false)
                .frame(
                    egui::Frame::NONE
                        .fill(paint(neutral::SURFACE_1))
                        .inner_margin(egui::Margin::symmetric(5, 8)),
                )
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        if panels::side_column_toggle(ui, false) {
                            self.inspector_visible = true;
                        }
                    });
                });
            return;
        }
        egui::SidePanel::right("inspector")
            .default_width(chrome::INSPECTOR_W)
            .min_width(chrome::INSPECTOR_MIN_W)
            .resizable(true)
            .frame(
                egui::Frame::NONE
                    .fill(paint(neutral::SURFACE_1))
                    .inner_margin(egui::Margin::ZERO),
            )
            .show(ctx, |ui| {
                if self.view == View::Stations {
                    egui::TopBottomPanel::top("station_inspector_heading")
                        .frame(egui::Frame::NONE.inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)))
                        .show_inside(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("Observation inspector");
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if panels::side_column_toggle(ui, true) {
                                        self.inspector_visible = false;
                                    }
                                });
                            });
                        });
                } else {
                    // Tabs above, inspector below. The inspector stays visible
                    // while the reader changes layers: hiding it behind a tab
                    // would make hovering the map show nothing.
                    let has_selection = self.selected_field.is_some() || self.selected_motion.is_some();
                    let compact_controls = has_selection && !self.field_map_controls;
                    let motion_controls_height = ui.available_height() / 3.0;
                    egui::TopBottomPanel::top(if compact_controls { "side_tabs_compact" } else { "side_tabs" })
                        .default_height(if compact_controls { 52.0 } else { TAB_PANE_H })
                        .min_height(if compact_controls { 52.0 } else if self.selected_motion.is_some() { TAB_PANE_MIN_H.min(motion_controls_height) } else { TAB_PANE_MIN_H })
                        .max_height(if compact_controls {
                            52.0
                        } else if self.selected_motion.is_some() {
                            // Supporting controls cannot consume the selected
                            // observation inspector at the minimum height.
                            motion_controls_height
                        } else {
                            f32::INFINITY
                        })
                        .resizable(!compact_controls)
                        .frame(
                            egui::Frame::NONE
                                .fill(paint(neutral::SURFACE_1))
                                .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)),
                        )
                        .show_inside(ui, |ui| {
                            ui.horizontal(|ui| {
                                for (tab, caption) in [
                                    (SideTab::Layers, "Layers"),
                                    (SideTab::Legend, "Legend"),
                                    (SideTab::Sites, "Sites"),
                                ] {
                                    let selected = self.tab == tab;
                                    let caption = if compact_controls { format!("{caption} +") } else { caption.to_owned() };
                                    if ui.selectable_label(selected, caption).on_hover_text("Show or collapse supporting map controls").clicked() {
                                        self.field_map_controls = !selected || !self.field_map_controls;
                                        self.tab = tab;
                                        if tab == SideTab::Sites {
                                            self.selected_motion = None;
                                        }
                                    }
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if panels::side_column_toggle(ui, true) {
                                            self.inspector_visible = false;
                                        }
                                    },
                                );
                            });
                            if compact_controls { return; }
                            if has_selection && ui.small_button("Collapse map controls").clicked() {
                                self.field_map_controls = false;
                            }
                            theme::rule(ui);
                            egui::ScrollArea::vertical()
                                .id_salt("side_tab_scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| match self.tab {
                                    SideTab::Layers => {
                                        panels::layers(ui, &mut self.layers, self.projected.dominant());
                                        panels::context_status(
                                            ui,
                                            &self.context_accessibility_text(None),
                                            matches!(
                                                self.map_context.state(),
                                                context::ContextLoadState::Unavailable(_)
                                            ) || self.context_render_error.is_some(),
                                        );
                                    }
                                    SideTab::Legend => {
                                        // The legend describes what is drawn. With
                                        // no product published there is nothing to
                                        // describe, and an invented dominant kind
                                        // would put a key on an empty map.
                                        match self.projected.dominant() {
                                            Some(dominant) => {
                                                let legend = legend::legend(
                                                    self.surface(),
                                                    dominant,
                                                    &self.layers,
                                                );
                                                panels::legend(ui, &legend);
                                            }
                                            None => {
                                                ui.label("No scalar-field legend is available.");
                                            }
                                        }
                                        if !self.projected.station_motion().is_empty() {
                                            theme::note(ui, "Motion observations: neutral circular markers use original receiver positions. Hollow means both measures unavailable; a notch means detected clipping. Selection adds an outer ring. Inspect the original window for units, uncertainty and clock limits.");
                                        }
                                    }
                                    SideTab::Sites => {
                                        if ui.button("Open Sites workspace").clicked() {
                                            self.view = View::Sites;
                                        }
                                        if let Some(outbound) = site_ui::panel(
                                            ui,
                                            &mut self.site_ui,
                                            &self.projected,
                                            &self.backend,
                                            client::now_timestamp(),
                                        ) {
                                            self.site_ui.dispatch(outbound, &self.client);
                                        }
                                    }
                                });
                        });
                }

                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::NONE
                            .fill(paint(neutral::SURFACE_1))
                            .inner_margin(egui::Margin::same(rhythm::PANEL_PADDING_INSET)),
                    )
                    .show_inside(ui, |ui| {
                        if self.selected_motion.is_some() && ui.button("Clear motion selection").clicked() {
                            self.selected_motion = None;
                        }
                        if let Some(channel) = motion_ui::inspector(ui, &self.projected, self.selected_motion.as_ref()) {
                            self.selected_channel = Some(channel);
                            self.view = View::Waveforms;
                        }
                        if self.selected_motion.is_some() {
                            return;
                        }
                        if self.view == View::Stations {
                            theme::note(ui, "Select an original motion observation from Stations to inspect its values and inputs.");
                            return;
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("inspector_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.label("Inspect original field");
                                if field_ui::picker(ui, &self.projected, &mut self.selected_field) {
                                    self.selected_motion = None;
                                    self.pinned = None;
                                    self.field_pinned = None;
                                    self.field_map_controls = false;
                                }
                                if let Some(selected) = &self.selected_field {
                                    field_ui::cell_picker(ui, &self.projected, selected, &mut self.field_pinned);
                                    if self.field_pinned.is_some() && ui.button("Release native cell").clicked() {
                                        self.field_pinned = None;
                                    }
                                    let point=self.field_pinned.or_else(|| {
                                        self.hovered.zip(scene::map_projection(&self.projected,self.map_camera.as_ref()))
                                            .and_then(|(point,projection)| field_ui::geographic_focus(&projection,point))
                                    });
                                    field_ui::inspector(ui,&self.projected,selected,point.as_ref(),self.backend.position_s(),self.field_pinned.is_some());
                                } else {
                                    let inspection = self.inspection();
                                    panels::inspector(ui, inspection.as_ref(), self.measure);
                                }
                            });
                    });
            });
    }

    fn body(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(paint(neutral::CANVAS)))
            .show(ctx, |ui| match self.view {
                View::Map => self.map(ui),
                View::Products => self.padded_scroll(ui, "products", |console, ui| {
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
                    let clock_s = console.clock_s();
                    if let Some(selected) = motion_ui::selector(
                        ui,
                        &console.projected,
                        console.selected_motion.as_ref(),
                    ) {
                        if console.selected_motion.as_ref() != Some(&selected) {
                            console.field_map_controls = false;
                        }
                        console.selected_motion = Some(selected);
                        console.inspector_visible = true;
                        console.pinned = None;
                    }
                    views::stations(ui, &console.projected, clock_s);
                }),
                View::Waveforms => self.waveforms(ui),
                View::Sites => self.padded_scroll(ui, "sites", |console, ui| {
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
                    .show(ui, |ui| contents(self, ui));
            });
    }

    /// The waveform surface: one lane per channel the session offers.
    ///
    /// Viewports are requested for the channels the *backend* named, not for
    /// whatever the console happens to have drawn before. A console that
    /// requested channels of its own choosing would be asking about material
    /// that may not exist in the open session.
    fn waveforms(&mut self, ui: &mut egui::Ui) {
        let channels = self.projected.session_channels();

        if channels.is_empty() {
            ui.label(
                RichText::new(match self.projected.session() {
                    // A session is open and offers nothing: that is a fact
                    // about the session, not about this view.
                    Some(_) => "The open session names no channels.",
                    None => concat!(
                        "No historical session is open. ",
                        "Start the backend with a session descriptor to draw real traces."
                    ),
                })
                .color(paint(neutral::TEXT_SECONDARY)),
            );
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
        let cursor = self.backend.clock.and_then(|clock| {
            clock
                .replay_position_ns
                .and_then(|position| i64::try_from(position).ok())
                .map(|position| {
                    traces.first().map_or(position, |trace| {
                        trace
                            .viewport
                            .requested_start_unix_nanos
                            .saturating_add(position)
                    })
                })
        });
        let marker_status = waveform_view::marker_status_text(&markers, &traces, cursor);
        ui.label(
            RichText::new(format!("WAVEFORM MARKERS \u{2014} {marker_status}"))
                .size(theme::SMALL_PT)
                .color(paint(if markers.notices().is_empty() {
                    neutral::TEXT_SECONDARY
                } else {
                    status::WARN
                })),
        );
        ui.add_space(rhythm::LABEL_GAP);

        let available = ui.available_rect_before_wrap();

        let plot = VizRect::new(
            available.min.x,
            available.min.y,
            available.width(),
            waveform_view::required_height(traces.len()).max(available.height()),
        );
        // Reserve the canvas, then give each lane its own named interaction.
        // Painter-only lanes otherwise emit no AccessKit nodes, and one canvas
        // node cannot tell a keyboard or screen-reader user which channel its
        // marker belongs to.
        let focused_lane = waveform_view::interact_lanes(
            ui,
            available,
            &traces,
            &markers,
            cursor,
            &mut self.selected_channel,
        );

        let scene = waveform_view::build(
            &traces,
            &markers,
            plot,
            cursor,
            self.selected_channel.as_deref(),
        );
        paint::paint_scene(ui.painter(), &scene);
        if let Some(rect) = focused_lane {
            ui.painter().rect_stroke(
                rect.shrink(1.0),
                0.0,
                egui::Stroke::new(2.0_f32, paint(neutral::ACCENT)),
                egui::StrokeKind::Inside,
            );
        }

        // A provenance strip along the bottom, as the reference consoles put
        // projection, sources, and version along theirs. Every surface in this
        // console states the basis of its numbers; for a waveform that is the
        // session it came from and the class of evidence that session is.
        if let Some(session) = self.projected.session() {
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
            ui.painter_at(available).text(
                egui::pos2(available.min.x + 8.0, available.max.y - 6.0),
                egui::Align2::LEFT_BOTTOM,
                strip,
                FontId::new(theme::SMALL_PT, FontFamily::Proportional),
                paint(neutral::TEXT_SECONDARY),
            );
        }

        // Labels in the reserved inset: channel, units, and what the trace
        // actually is. A trace without its units is a shape, not a measurement.
        let painter = ui.painter_at(available);
        for (index, trace) in traces.iter().enumerate() {
            let top = available.min.y + waveform_view::lane_top(index);
            let selected = self.selected_channel.as_deref() == Some(trace.canonical_source);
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
            if !trace.viewport.gaps.is_empty() {
                painter.text(
                    egui::pos2(available.min.x + 8.0, top + 36.0),
                    egui::Align2::LEFT_TOP,
                    format!("{} gap(s)", trace.viewport.gaps.len()),
                    FontId::new(theme::SMALL_PT, FontFamily::Proportional),
                    paint(status::WARN),
                );
            }
            let visible = markers.visible_for(trace, cursor);
            let detections = visible
                .iter()
                .filter(|marker| matches!(marker.kind, waveform_view::MarkerKind::Detection { .. }))
                .count();
            let picks = visible.len().saturating_sub(detections);
            painter.text(
                egui::pos2(available.min.x + 8.0, top + 52.0),
                egui::Align2::LEFT_TOP,
                format!("{detections} crossing \u{b7} {picks} pick onset"),
                FontId::new(theme::SMALL_PT, FontFamily::Proportional),
                paint(if visible.is_empty() {
                    neutral::TEXT_TERTIARY
                } else {
                    status::INFO
                }),
            );
        }
    }

    /// Admit each channel independently and retain unqueued display intent.
    fn request_viewports(&mut self, channels: &[String], width: f32, ctx: &egui::Context) {
        if self.requests.viewports(
            &self.client,
            &self.backend,
            channels,
            self.waveform_window(),
            nanos_points(width),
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

    fn map(&mut self, ui: &mut egui::Ui) {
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
        self.hovered = response
            .hover_pos()
            .filter(|position| !map_controls_rect.contains(*position))
            .map(|position| Point::new(position.x, position.y));
        let pointer_over_controls = response
            .hover_pos()
            .is_some_and(|position| map_controls_rect.contains(position));
        if !pointer_over_controls && response.dragged_by(egui::PointerButton::Primary) {
            let delta = response.drag_delta();
            self.apply_map_command(map_interaction::MapCommand::Pan {
                delta_x: delta.x,
                delta_y: delta.y,
            });
        }
        if response.hovered()
            && !pointer_over_controls
            && let Some(anchor) = self.hovered
        {
            let wheel_y = ui.ctx().input(|input| input.smooth_scroll_delta.y);
            if let Some(command) = map_interaction::command_for_wheel(wheel_y, anchor) {
                self.apply_map_command(command);
                ui.ctx()
                    .input_mut(|input| input.smooth_scroll_delta.y = 0.0);
            }
        }
        if !pointer_over_controls && response.double_clicked() {
            response.request_focus();
            self.apply_map_command(map_interaction::MapCommand::FitAll);
        } else if !pointer_over_controls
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
                && let Some(id) = scene::motion_at(&self.projected, self.map_camera.as_ref(), point)
            {
                if self.selected_motion.as_ref() != Some(&id) {
                    self.field_map_controls = false;
                }
                self.selected_motion = Some(id);
                self.field_pinned = None;
                self.inspector_visible = true;
                self.pinned = None;
            } else if !self.site_ui.map_pick_armed() && self.selected_field.is_some() {
                self.selected_motion = None;
                self.pinned = None;
                self.field_pinned = projection.and_then(|p| field_ui::geographic_focus(&p, point));
                self.inspector_visible = true;
            } else if !self.site_ui.map_pick_armed() {
                self.selected_motion = None;
                // A click off the grid clears the pin rather than holding a
                // cell the reader did not choose. Armed site capture is kept
                // until an eligible click or explicit cancellation.
                self.pinned = projection
                    .zip(self.projected.grid())
                    .and_then(|(projection, grid)| projection.cell_at(grid, point))
                    .map(|(row, column)| (row, column, point));
                if self.pinned.is_some() {
                    self.inspector_visible = true;
                }
            }
        }

        let scientific_layers = scene::build_layers(
            &self.projected,
            self.map_camera.as_ref(),
            self.map_viewport,
            self.backend.position_s(),
            scene::SceneOptions {
                measure: self.measure,
                layers: &self.layers,
                pinned: self.pinned.map(|(row, column, _)| (row, column)),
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
            scientific_layers.surface().width(),
            scientific_layers.surface().height(),
        );
        let camera_text = scene::camera_status_text_with_context(
            &self.projected,
            self.map_camera.as_ref(),
            self.map_camera_error,
            rendered_context.is_some(),
        );
        let (camera_note, camera_limited) = self.camera_map_note();
        let accessible_map = format!(
            "{camera_text} {camera_note}. {} {} {} {}",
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
        paint::paint_scene(ui.painter(), scientific_layers.surface());
        if let Some(context) = rendered_context.as_deref() {
            paint::paint_context_detail(ui.painter(), context.scene());
            paint::paint_context_labels(ui.painter(), context.labels());
        }
        paint::paint_scene(ui.painter(), scientific_layers.marks());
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
        if self.layers.is_on(Layer::Graticule)
            && let Some(projection) =
                scene::map_projection(&self.projected, self.map_camera.as_ref())
        {
            let painter = ui.painter_at(available);
            // Labels sit against the fitted content, not the panel edge. The
            // projection letterboxes to keep one scale on both axes, so the
            // viewport's edge is not where the data stops.
            let content = projection.content();
            let data_rect = egui::Rect::from_min_size(
                egui::pos2(content.x, content.y),
                egui::vec2(content.width, content.height),
            );
            panels::graticule_labels(&painter, &projection, data_rect, IDENTITY_CHIP_RESERVE);
            if let Some(bar) = scene::scale_bar(&self.projected, self.map_camera.as_ref()) {
                panels::scale_label(&painter, &bar);
            }
        }

        let zoom_from_fit = self.map_camera.map(MapCameraState::zoom_from_fit);
        let map_control_action = ui
            .scope_builder(egui::UiBuilder::new().max_rect(map_controls_rect), |ui| {
                panels::map_controls(ui, zoom_from_fit)
            })
            .inner;

        ui.scope_builder(egui::UiBuilder::new().max_rect(chrome_rect), |ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                // No product, no chip. An identity chip with nothing behind it
                // would name a measure and a model the console was never sent.
                if self.projected.direct_nowcast(self.measure).is_some() {
                    ui.allocate_ui_with_layout(
                        egui::vec2(panels::MAP_SURFACE_KEY_W, panels::MAP_SURFACE_KEY_H),
                        egui::Layout::top_down(egui::Align::RIGHT),
                        |ui| {
                            let map_legend = legend::legend(
                                self.surface(),
                                eew_products::ground_motion::ProductKind::DirectObservedNowcast,
                                &self.layers,
                            );
                            panels::direct_motion_map_key(ui, &map_legend);
                        },
                    );
                } else if self.projected.direct_nowcasts().is_empty()
                    && let Some(motion) = self.projected.dominant_motion()
                {
                    ui.allocate_ui_with_layout(
                        egui::vec2(panels::MAP_SURFACE_KEY_W, panels::MAP_SURFACE_KEY_H),
                        egui::Layout::top_down(egui::Align::RIGHT),
                        |ui| {
                            let map_legend =
                                legend::legend(self.surface(), motion.product_kind, &self.layers);
                            panels::map_product_key(ui, motion, &map_legend);
                        },
                    );
                }
            });
        });
        if let Some(action) = map_control_action
            && let Some(command) = map_interaction::command_for_action(action, self.map_viewport)
        {
            self.apply_map_command(command);
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(chrome_rect), |ui| {
            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                panels::watermark(ui);
                panels::camera_map_status(ui, &camera_note, camera_limited);
                let (context_note, unavailable) =
                    self.context_map_note(rendered_context.as_deref());
                panels::context_map_status(ui, &context_note, unavailable);
                let (unplaced_detections, unplaced_picks) =
                    self.projected.unplaced_station_products();
                panels::unplaced_products_status(ui, unplaced_detections, unplaced_picks);
                let withheld = self.projected.display_withheld_count();
                if withheld > 0 {
                    panels::context_map_status(ui, &format!("LIVE DISPLAY · {withheld} original product(s) withheld · inspect Products for clock/lease/parent reasons"), true);
                }
                panels::map_footnote(ui, &self.layers);
            });
        });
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
