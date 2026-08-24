//! Drawing what the backend published.
//!
//! The rendering half of what used to be `scenario.rs`. The other half — every
//! product constructor — moved to the backend, and this kept the drawing code
//! unchanged. That is the shape of the cutover: the console did not need new
//! drawing to stop being a producer, it needed to stop having the inputs.
//!
//! Every function here takes a [`Projected`] and a replay position, both of
//! which came from the backend. None of them computes a scientific value.

use eew_products::arrival::Phase;
use eew_viz::{
    camera::{CameraError, DisplayProjectionProfile, DisplayTransform, FollowMode, MapCameraState},
    chrome::{ScaleBar, push_graticule, push_scale_bar},
    contours::{push_arrival_band, push_arrival_front},
    fields::{FieldOptions, push_ground_motion_grid},
    inspect::{Hold, Inspection, Subject, probe},
    layers::{Layer, LayerSet},
    layout::Rect,
    marks::{SITE_SELECTED_RADIUS_PX, push_pin, push_rupture, push_site_marker, push_stations},
    ramp::Measure,
    raster::{Point, Scene},
    tokens::neutral,
};

use crate::projection::Projected;

/// The bundled demo's name, as the inspector labels it.
///
/// The console no longer builds the scenario, so this is what it calls whatever
/// the backend is replaying until the backend names it in a product of its own.
pub const REPLAY_LABEL: &str = "Backend replay";

/// Where the pointer is looking, and whether that look is held.
pub struct Focus {
    pub point: Point,
    pub hold: Hold,
}

/// Presentation-only choices for one scientific scene build.
#[derive(Clone, Copy)]
pub struct SceneOptions<'a> {
    pub measure: Measure,
    pub layers: &'a LayerSet,
    pub pinned: Option<(u32, u32)>,
    pub selected_site_id: Option<&'a str>,
}

/// Converts a viewport dimension into a whole pixel count.
///
/// Clamped to a window-sized range, so a degenerate or absurd layout produces a
/// small frame rather than an unspecified conversion.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to [1, 16384] before conversion"
)]
pub(crate) fn pixels(value: f32) -> u32 {
    if value.is_nan() {
        return 1;
    }
    value.clamp(1.0, 16_384.0) as u32
}

/// Fits the current product extent into a client-local camera.
pub fn fitted_camera(
    projected: &Projected,
    viewport: Rect,
    dpi_scale: f32,
) -> Result<Option<MapCameraState>, CameraError> {
    projected
        .grid()
        .map(|grid| MapCameraState::fit_grid(grid, viewport, dpi_scale))
        .transpose()
}

/// Display transform for the retained client-local camera.
#[must_use]
pub fn map_projection(
    projected: &Projected,
    camera: Option<&MapCameraState>,
) -> Option<DisplayTransform> {
    projected
        .grid()
        .zip(camera)
        .and_then(|(grid, camera)| camera.display_transform(grid).ok())
}

/// Textual equivalent of the client-local camera state.
///
/// The map canvas is pixels. This label makes its display profile, target,
/// scale, no-basemap state, and any typed refusal reachable without looking at
/// those pixels. Scientific cell/source/station details remain in the inspector.
/// Textual camera equivalent with the current cartographic-context state.
#[must_use]
pub fn camera_status_text_with_context(
    projected: &Projected,
    camera: Option<&MapCameraState>,
    error: Option<CameraError>,
    context_active: bool,
) -> String {
    if let Some(error) = error {
        return format!("Scientific map unavailable. {error}. No basemap was requested.");
    }
    if projected.grid().is_none() {
        return "Scientific map. No geographic product has been published; no basemap was requested."
            .to_owned();
    }
    let Some(camera) = camera.copied() else {
        return "Scientific map unavailable. The client-local camera is not initialized."
            .to_owned();
    };
    let profile = match camera.profile() {
        DisplayProjectionProfile::RegionalFitted => "regional fitted EPSG:4326",
    };
    let context = if context_active {
        "offline cartographic context active"
    } else {
        "no basemap"
    };
    let follow = match camera.follow_mode() {
        FollowMode::None => "manual view; automatic follow suspended",
        FollowMode::ActiveEvent => "following active event",
        FollowMode::Station => "following selected station",
        FollowMode::Site => "following selected monitored site",
        FollowMode::AllProducts => "following all displayed products",
    };
    let interaction = camera.last_user_interaction().map_or_else(
        || "no manual camera interaction".to_owned(),
        |sequence| format!("last camera interaction sequence {}", sequence.get()),
    );
    format!(
        "Scientific map. {profile} display; center latitude {:.4} degrees, longitude {:.4} degrees; {:.4} kilometres per logical pixel; {:.2} times fitted zoom; DPI scale {:.2}; {follow}; {interaction}; {context}; camera state is presentation only.",
        camera.center_latitude_deg(),
        camera.center_longitude_deg(),
        camera.kilometres_per_logical_pixel(),
        camera.zoom_from_fit(),
        camera.dpi_scale()
    )
}

/// Inspects a point on the map, or reports that there is nothing to inspect.
#[must_use]
pub fn inspect(
    projected: &Projected,
    camera: Option<&MapCameraState>,
    clock_s: f64,
    focus: &Focus,
) -> Option<Inspection> {
    let grid = projected.grid()?;
    let projection = map_projection(projected, camera)?;
    let arrivals = projected.arrival_fields();
    let motions = projected.motions();
    let subject = Subject {
        grid,
        arrivals: &arrivals,
        motions: &motions,
        dominant: projected.dominant()?,
        stations: projected.stations(),
        hypocenter: projected.hypocenter(),
        patches: projected.patches(),
        clock_s,
        scenario: REPLAY_LABEL,
    };
    probe(&subject, &projection, focus.point, focus.hold)
}

/// Builds the scene for one replay instant.
///
/// Layer order is the specification's: context and graticule, translucent
/// field, uncertainty bands, rupture, fronts, then stations. Observed values
/// sit above every modelled surface.
#[must_use]
pub fn build(
    projected: &Projected,
    camera: Option<&MapCameraState>,
    viewport: Rect,
    clock_s: f64,
    options: SceneOptions<'_>,
) -> Scene {
    let mut scene = Scene::new(
        pixels(viewport.width),
        pixels(viewport.height),
        neutral::CANVAS,
    );
    // Nothing geographic has arrived. An empty canvas is the honest answer:
    // the console has been told nothing, and drawing a placeholder map would
    // be showing an extent nobody published.
    let Some(grid) = projected.grid() else {
        return scene;
    };
    let Some(projection) = map_projection(projected, camera) else {
        return scene;
    };

    // The graticule sits below the translucent field. This keeps the reference
    // frame visible without letting its dark lattice compete with rupture and
    // station geometry. Labels and the scale bar remain map chrome above the
    // scientific layers.
    if options.layers.is_on(Layer::Graticule) {
        push_graticule(&mut scene, &projection, grid);
    }
    if options.layers.is_on(Layer::Field)
        && let Some(motion) = projected.dominant_motion()
    {
        push_ground_motion_grid(
            &mut scene,
            &projection,
            motion,
            options.measure,
            &FieldOptions {
                // The overlays are the field's own qualifications, so they are
                // switched with the same control that asked for the field
                // rather than living somewhere else.
                show_extrapolation: options.layers.is_on(Layer::Extrapolation),
                show_age: options.layers.is_on(Layer::Age),
                ..FieldOptions::default()
            },
        );
    }
    let arrivals = projected.arrival_fields();
    let field_for = |phase: Phase| arrivals.iter().copied().find(|field| field.phase == phase);
    if options.layers.is_on(Layer::Bands) {
        // S before P, so the nearer front draws over the farther band.
        for phase in [Phase::S, Phase::P] {
            if let Some(field) = field_for(phase) {
                push_arrival_band(&mut scene, &projection, field, clock_s);
            }
        }
    }
    if options.layers.is_on(Layer::Rupture) {
        push_rupture(&mut scene, &projection, projected.patches(), clock_s);
    }
    for (layer, phase) in [(Layer::PFront, Phase::P), (Layer::SFront, Phase::S)] {
        if options.layers.is_on(layer)
            && let Some(field) = field_for(phase)
        {
            push_arrival_front(&mut scene, &projection, field, clock_s);
        }
    }
    if options.layers.is_on(Layer::Stations) {
        push_stations(
            &mut scene,
            &projection,
            projected.stations(),
            Some(options.measure),
        );
    }
    for site in projected.sites() {
        push_site_marker(
            &mut scene,
            &projection,
            site.payload.latitude_degrees,
            site.payload.longitude_degrees,
            site.payload.active,
            options.selected_site_id == Some(site.payload.site_id.as_str()),
        );
    }
    // The pin is drawn last and unconditionally: it marks what the reader
    // chose, and hiding it behind a layer toggle would let the inspector report
    // a cell with nothing on the map pointing at it.
    if let Some((row, column)) = options.pinned {
        push_pin(&mut scene, &projection, grid, row, column);
    }
    if options.layers.is_on(Layer::Graticule) {
        // Last, and in a corner: the bar states the map's scale and must never
        // be the thing a data mark happens to cover.
        push_scale_bar(&mut scene, &projection);
    }
    scene
}

/// Builds a fitted scene for secondary surfaces and deterministic tests.
///
/// The main map retains its camera in [`crate::Console`]. Product thumbnails
/// have no independent interaction state, so explicitly fitting their own
/// viewport is the correct presentation contract.
pub fn build_fitted(
    projected: &Projected,
    viewport: Rect,
    dpi_scale: f32,
    clock_s: f64,
    options: SceneOptions<'_>,
) -> Result<Scene, CameraError> {
    let camera = fitted_camera(projected, viewport, dpi_scale)?;
    Ok(build(
        projected,
        camera.as_ref(),
        viewport,
        clock_s,
        options,
    ))
}

/// Backend-owned site marker under a logical screen point.
///
/// Hit testing uses only declared coordinates and the same display transform as
/// rendering. It selects an identity; it does not inspect or sample a field.
#[must_use]
pub fn site_at(
    projected: &Projected,
    camera: Option<&MapCameraState>,
    point: Point,
) -> Option<eew_protocol::OpaqueId> {
    let projection = map_projection(projected, camera)?;
    let radius = SITE_SELECTED_RADIUS_PX + 3.0;
    let radius_squared = radius * radius;
    let content = projection.content();
    projected
        .sites()
        .iter()
        .filter_map(|site| {
            let marker = projection.project(
                site.payload.latitude_degrees,
                site.payload.longitude_degrees,
            );
            if marker.x < content.x
                || marker.x > content.right()
                || marker.y < content.y
                || marker.y > content.bottom()
            {
                return None;
            }
            let dx = marker.x - point.x;
            let dy = marker.y - point.y;
            let distance_squared = dx.mul_add(dx, dy * dy);
            (distance_squared <= radius_squared)
                .then_some((distance_squared, site.payload.site_id.clone()))
        })
        .min_by(|left, right| {
            left.0
                .total_cmp(&right.0)
                .then_with(|| left.1.cmp(&right.1))
        })
        .map(|(_, site_id)| site_id)
}

/// The scale bar the map draws, so the caller can label it.
#[must_use]
pub fn scale_bar(projected: &Projected, camera: Option<&MapCameraState>) -> Option<ScaleBar> {
    let mut discard = Scene::new(1, 1, neutral::CANVAS);
    push_scale_bar(&mut discard, &map_projection(projected, camera)?)
}

/// Scientific and selection geometry that deterministic context labels yield to.
///
/// These rectangles are presentation-only. They are derived from geometry the
/// backend already published and never feed back into a product or journal.
#[must_use]
pub fn context_label_avoidance(
    projected: &Projected,
    camera: Option<&MapCameraState>,
    pinned: Option<Point>,
) -> Vec<Rect> {
    let Some(projection) = map_projection(projected, camera) else {
        return Vec::new();
    };
    let content = projection.content();
    let mut rectangles = Vec::new();
    let mut reserve = |point: Point, half: f32| {
        let rectangle = Rect::new(point.x - half, point.y - half, half * 2.0, half * 2.0);
        if rectangle.overlaps(&content) {
            rectangles.push(rectangle);
        }
    };
    for station in projected.stations() {
        reserve(projection.project_point(&station.location), 15.0);
    }
    for site in projected.sites() {
        reserve(
            projection.project(
                site.payload.latitude_degrees,
                site.payload.longitude_degrees,
            ),
            SITE_SELECTED_RADIUS_PX + 4.0,
        );
    }
    for patch in projected.patches() {
        reserve(projection.project_point(&patch.center), 6.0);
    }
    if let Some(hypocenter) = projected.hypocenter() {
        reserve(projection.project_point(hypocenter), 12.0);
    }
    if let Some(point) = pinned {
        reserve(point, 12.0);
    }
    rectangles
}

#[cfg(test)]
mod tests {
    use super::{
        CameraError, SceneOptions, build, camera_status_text_with_context, fitted_camera,
        map_projection, pixels, scale_bar, site_at,
    };
    use crate::projection::{Projected, bundled_for_tests, bundled_with_site_for_tests};
    use eew_viz::{
        fields::FIELD_ALPHA, layers::LayerSet, layout::Rect, ramp::Measure, raster::Command,
        tokens::neutral,
    };

    #[test]
    fn site_hit_testing_returns_only_the_backend_owned_marker_identity() {
        let projected = bundled_with_site_for_tests();
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let camera = fitted_camera(&projected, viewport, 1.0)
            .expect("supported")
            .expect("geographic products");
        let projection = map_projection(&projected, Some(&camera)).expect("display transform");
        let marker = projection.project(35.25, -117.75);
        let selected = site_at(&projected, Some(&camera), marker).expect("site marker hit");
        assert_eq!(selected.as_str(), "site.local.1");
        assert!(
            site_at(
                &projected,
                Some(&camera),
                eew_viz::raster::Point::new(marker.x + 20.0, marker.y + 20.0),
            )
            .is_none()
        );
    }

    #[test]
    fn a_console_with_nothing_published_draws_an_empty_canvas() {
        let projected = Projected::default();
        let viewport = Rect::new(0.0, 0.0, 320.0, 240.0);
        let camera =
            fitted_camera(&projected, viewport, 1.0).expect("an empty projection is valid");
        let scene = build(
            &projected,
            camera.as_ref(),
            viewport,
            0.0,
            SceneOptions {
                measure: Measure::Pga,
                layers: &LayerSet::default(),
                pinned: None,
                selected_site_id: None,
            },
        );
        // Sized, and empty. A placeholder map would be an extent nobody
        // published, drawn as though somebody had.
        assert_eq!(scene.width(), 320);
        assert_eq!(scene.height(), 240);
        assert!(map_projection(&projected, camera.as_ref()).is_none());
        assert!(scale_bar(&projected, camera.as_ref()).is_none());
    }

    #[test]
    fn a_degenerate_viewport_produces_a_small_frame_rather_than_a_bad_conversion() {
        assert_eq!(pixels(f32::NAN), 1);
        assert_eq!(pixels(-40.0), 1);
        assert_eq!(pixels(0.4), 1);
        assert_eq!(pixels(1_000_000.0), 16_384);
        assert_eq!(pixels(640.0), 640);
    }

    #[test]
    fn graticule_is_subdued_beneath_the_translucent_field() {
        let projected = bundled_for_tests();
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let camera = fitted_camera(&projected, viewport, 1.0)
            .expect("supported camera")
            .expect("bundled geography");
        let scene = build(
            &projected,
            Some(&camera),
            viewport,
            40.0,
            SceneOptions {
                measure: Measure::Pga,
                layers: &LayerSet::default(),
                pinned: None,
                selected_site_id: None,
            },
        );
        let first_graticule = scene
            .commands()
            .iter()
            .position(|command| {
                matches!(
                    command,
                    Command::Polyline {
                        colour,
                        width,
                        dash: None,
                        ..
                    } if *colour == neutral::HAIRLINE && *width == 1.0
                )
            })
            .expect("a graticule line");
        let first_field = scene
            .commands()
            .iter()
            .position(|command| {
                matches!(
                    command,
                    Command::FilledRect { alpha, .. } if *alpha == FIELD_ALPHA
                )
            })
            .expect("a scalar-field cell");

        assert!(
            first_graticule < first_field,
            "field cells must veil the graticule instead of the grid competing above them"
        );
    }

    #[test]
    fn camera_state_and_refusal_have_textual_equivalents() {
        let projected = bundled_for_tests();
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let camera = fitted_camera(&projected, viewport, 1.25)
            .expect("supported camera")
            .expect("bundled geography");
        let ready = camera_status_text_with_context(&projected, Some(&camera), None, false);
        for expected in [
            "regional fitted EPSG:4326",
            "center latitude",
            "kilometres per logical pixel",
            "1.00 times fitted zoom",
            "DPI scale 1.25",
            "following all displayed products",
            "no manual camera interaction",
            "no basemap",
            "presentation only",
        ] {
            assert!(
                ready.contains(expected),
                "missing {expected:?} in {ready:?}"
            );
        }

        let refused = camera_status_text_with_context(
            &projected,
            None,
            Some(CameraError::AntimeridianUnsupported),
            false,
        );
        assert!(refused.contains("antimeridian"));
        assert!(refused.contains("No basemap was requested"));

        let with_context = camera_status_text_with_context(&projected, Some(&camera), None, true);
        assert!(with_context.contains("offline cartographic context active"));
        assert!(!with_context.contains("no basemap"));
    }
}
