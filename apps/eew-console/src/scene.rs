//! Drawing what the backend published.
//!
//! The rendering half of what used to be `scenario.rs`. The other half — every
//! product constructor — moved to the backend, and this kept the drawing code
//! unchanged. That is the shape of the cutover: the console did not need new
//! drawing to stop being a producer, it needed to stop having the inputs.
//!
//! Every function here takes a [`Projected`] and a replay position, both of
//! which came from the backend. None of them computes a scientific value.

use eew_products::{arrival::Phase, geometry::GeoPoint, grid::Grid};
use eew_viz::{
    camera::{
        CameraError, DisplayProjectionProfile, DisplayTransform, FollowMode, GeographicBounds,
        MapCameraState, REGIONAL_LATITUDE_LIMIT_DEG,
    },
    chrome::{ScaleBar, push_bounds_graticule, push_scale_bar},
    contours::{push_arrival_band, push_arrival_front},
    fields::{
        FieldOptions, push_direct_motion_nowcast, push_ground_motion_grid, push_source_prediction,
    },
    inspect::{Hold, Inspection, Subject, probe},
    layers::{Layer, LayerSet},
    layout::Rect,
    marks::{
        SITE_SELECTED_RADIUS_PX, push_pin, push_rupture, push_site_marker, push_source_point,
        push_stations,
    },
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
    pub cell_edges: bool,
    pub measure: Measure,
    pub layers: &'a LayerSet,
    pub pinned: Option<(&'a Grid, u32, u32)>,
    pub show_sites: bool,
    pub selected_site_id: Option<&'a str>,
    pub selected_motion_id: Option<&'a str>,
}

/// Scientific geometry split around the cartographic-detail paint pass.
///
/// `surface` contains the graticule and scalar field. `marks` contains every
/// higher-priority scientific or selection mark. Keeping the split explicit
/// lets the native client restore muted coastlines and place labels over the
/// field without ever putting them over rupture, fronts, stations, or pins.
pub struct ScientificLayers {
    surface: Scene,
    marks: Scene,
}

impl ScientificLayers {
    /// Graticule and scalar field, below cartographic linework.
    #[must_use]
    pub const fn surface(&self) -> &Scene {
        &self.surface
    }

    /// Rupture, arrival, station, site, selection, and scale geometry.
    #[must_use]
    pub const fn marks(&self) -> &Scene {
        &self.marks
    }

    #[cfg(test)]
    fn into_scene(mut self) -> Scene {
        for command in self.marks.commands() {
            self.surface.push(command.clone());
        }
        self.surface
    }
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
#[cfg(test)]
pub fn fitted_camera(
    projected: &Projected,
    viewport: Rect,
    dpi_scale: f32,
) -> Result<Option<MapCameraState>, CameraError> {
    map_bounds(projected)?
        .map(|bounds| MapCameraState::fit_bounds(bounds, viewport, dpi_scale))
        .transpose()
}

/// The existing native field extent, or a padded presentation extent of
/// original motion positions. Padding is only camera whitespace, never a
/// product grid, support radius or measured position uncertainty.
pub(crate) fn map_bounds(projected: &Projected) -> Result<Option<GeographicBounds>, CameraError> {
    let native = native_bounds(projected)?;
    let Some(review) = projected.jma_bulletin() else {
        return Ok(native);
    };
    let (mut south, mut north, mut west, mut east) = review.bounds;
    if let Some((_, point)) = projected.catalogue_map_origin() {
        south = south.min(point.latitude_deg());
        north = north.max(point.latitude_deg());
        west = west.min(point.longitude_deg());
        east = east.max(point.longitude_deg());
    }
    let dy = ((north - south) * 0.04).max(0.05);
    let dx = ((east - west) * 0.04).max(0.05);
    // Leave the southernmost reported sites above the map notices in the fitted view.
    let notice_padding = ((north - south) * 0.14).max(dy);
    south = (south - notice_padding).max(-REGIONAL_LATITUDE_LIMIT_DEG);
    north = (north + dy).min(REGIONAL_LATITUDE_LIMIT_DEG);
    west = (west - dx).max(-180.0);
    east = (east + dx).min(180.0);
    if let Some(existing) = native {
        south = south.min(existing.south_deg());
        north = north.max(existing.north_deg());
        east = east.max(existing.east_deg());
        west = west.min(existing.west_deg());
    }
    GeographicBounds::new(south, north, west, east).map(Some)
}

fn native_bounds(projected: &Projected) -> Result<Option<GeographicBounds>, CameraError> {
    if projected.map_source.is_some()
        && let Some(field) = projected
            .map_prediction(Measure::Pga)
            .or_else(|| projected.map_prediction(Measure::Pgv))
    {
        return GeographicBounds::from_grid(&field.config.grid).map(Some);
    }
    let mut grids = projected.map_grids();
    let field = grids.next().map(GeographicBounds::from_grid).transpose()?;
    let mut points = projected
        .stations()
        .iter()
        .map(|s| s.location)
        .chain(
            projected
                .station_motion()
                .iter()
                .filter_map(|s| s.payload.location),
        )
        .chain(
            projected
                .channel_geography
                .iter()
                .filter_map(crate::station_array::Epoch::position),
        )
        .chain(
            projected
                .live_station_healths()
                .flat_map(|h| h.channels.iter())
                .filter_map(|ch| {
                    GeoPoint::new(ch.latitude_degrees, ch.longitude_degrees, 0.0).ok()
                }),
        )
        .chain(
            projected
                .source_revisions()
                .iter()
                .filter_map(|s| s.geometry.hypocenter().copied()),
        )
        .chain(projected.hypocenter().copied())
        .chain(projected.patches().iter().map(|p| p.center))
        .chain(
            projected
                .source_estimates()
                .iter()
                .filter_map(|s| s.geometry.hypocenter().copied()),
        );
    let (mut south, mut north, mut west, mut east) = if let Some(bounds) = field {
        (
            bounds.south_deg(),
            bounds.north_deg(),
            bounds.west_deg(),
            bounds.east_deg(),
        )
    } else if let Some(first) = points.next() {
        (
            first.latitude_deg(),
            first.latitude_deg(),
            first.longitude_deg(),
            first.longitude_deg(),
        )
    } else if projected.jma_bulletin().is_none()
        && let Some((_, origin)) = projected.catalogue_map_origin()
    {
        // This is geographic orientation for one isolated catalogue point.
        // No scientific cell, support radius or inferred source is created.
        let lat = origin.latitude_deg();
        let lon = origin.longitude_deg();
        if lat.abs() > REGIONAL_LATITUDE_LIMIT_DEG {
            return Err(CameraError::HighLatitudeUnsupported);
        }
        let half_span = 8.0;
        return GeographicBounds::new(
            (lat - half_span).max(-REGIONAL_LATITUDE_LIMIT_DEG),
            (lat + half_span).min(REGIONAL_LATITUDE_LIMIT_DEG),
            (lon - half_span).max(-180.0),
            (lon + half_span).min(180.0),
        )
        .map(Some);
    } else {
        return Ok(None);
    };
    for grid in grids {
        let bounds = GeographicBounds::from_grid(grid)?;
        south = south.min(bounds.south_deg());
        north = north.max(bounds.north_deg());
        west = west.min(bounds.west_deg());
        east = east.max(bounds.east_deg());
    }
    if field.is_some() {
        return GeographicBounds::new(south, north, west, east).map(Some);
    }
    for point in points {
        south = south.min(point.latitude_deg());
        north = north.max(point.latitude_deg());
        west = west.min(point.longitude_deg());
        east = east.max(point.longitude_deg());
    }
    if south < -REGIONAL_LATITUDE_LIMIT_DEG || north > REGIONAL_LATITUDE_LIMIT_DEG {
        return Err(CameraError::HighLatitudeUnsupported);
    }
    let longitude_span = east - west;
    if longitude_span > 180.0 {
        return Err(CameraError::AntimeridianUnsupported);
    }
    // A single point or collinear group still needs a non-degenerate camera.
    // Respect the existing regional/domain limits without moving any point.
    let latitude_padding = ((north - south) * 0.10).max(0.12);
    let longitude_padding = (longitude_span * 0.10)
        .max(0.12)
        .min((180.0 - longitude_span) / 2.0);
    GeographicBounds::new(
        (south - latitude_padding).max(-REGIONAL_LATITUDE_LIMIT_DEG),
        (north + latitude_padding).min(REGIONAL_LATITUDE_LIMIT_DEG),
        (west - longitude_padding).max(-180.0),
        (east + longitude_padding).min(180.0),
    )
    .map(Some)
}

/// Display transform for the retained client-local camera.
#[must_use]
pub fn map_projection(
    projected: &Projected,
    camera: Option<&MapCameraState>,
) -> Option<DisplayTransform> {
    let bounds = map_bounds(projected).ok()??;
    camera?.display_transform_for_bounds(bounds).ok()
}

/// Geography remains navigable even when the last scientific lease expires.
pub(super) fn geographic_projection(
    projected: &Projected,
    camera: Option<&MapCameraState>,
) -> Option<DisplayTransform> {
    let camera = camera?;
    let bounds = map_bounds(projected)
        .ok()?
        .unwrap_or_else(|| camera.fitted_bounds());
    camera.display_transform_for_bounds(bounds).ok()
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
    if map_bounds(projected).is_ok_and(|bounds| bounds.is_none()) {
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
    let basis = if projected.grid().is_some() {
        "extent of original fields"
    } else {
        "padded original motion positions; no field or spatial support inferred"
    };
    format!(
        "Scientific map. {profile} display; {basis}; center latitude {:.4} degrees, longitude {:.4} degrees; {:.4} kilometres per logical pixel; {:.2} times fitted zoom; DPI scale {:.2}; {follow}; {interaction}; {context}; camera state is presentation only.",
        camera.center_latitude_deg(),
        camera.center_longitude_deg(),
        camera.kilometres_per_logical_pixel(),
        camera.zoom_from_fit(),
        camera.dpi_scale()
    )
}

/// Inspects a point on the map, or reports that there is nothing to inspect.
#[must_use]
#[expect(
    clippy::cast_precision_loss,
    reason = "UTC durations converted only for client display"
)]
pub fn inspect(
    projected: &Projected,
    camera: Option<&MapCameraState>,
    clock_s: Option<f64>,
    focus: &Focus,
    measure: Measure,
) -> Option<Inspection> {
    let grid = projected.inspection_grid(measure)?;
    let projection = map_projection(projected, camera)?;
    let arrivals: Vec<_> = projected.map_arrival_fields().collect();
    let motions = projected.motions();
    let subject = Subject {
        grid,
        arrivals: &arrivals,
        motions: &motions,
        dominant: projected.dominant()?,
        stations: projected.stations(),
        hypocenter: if projected.dominant()
            == Some(eew_products::ground_motion::ProductKind::SourcePrediction)
        {
            projected
                .map_prediction(measure)
                .and_then(|f| f.source.geometry.hypocenter())
                .or_else(|| projected.hypocenter())
        } else {
            projected.hypocenter()
        },
        patches: projected.patches(),
        clock_s,
        scenario: if projected.is_live_shadow() {
            "Development live shadow"
        } else {
            REPLAY_LABEL
        },
    };
    let mut inspection = probe(&subject, &projection, focus.point, focus.hold)?;
    let clock_s = clock_s.unwrap_or(f64::NAN);
    if projected.map_prefers_direct()
        && let Some(frame) = projected.direct_nowcast(measure)
    {
        use eew_viz::inspect::{Availability, CellValue, PresentRow, ProvenanceEntry};
        let cell = frame.cells.get(inspection.target.index)?;
        let elapsed = clock_s
            - (i128::from(frame.available_at_unix_nanos)
                - i128::from(frame.session_start_unix_nanos)) as f64
                / 1e9;
        let expiry_s = (i128::from(frame.expiry_unix_nanos)
            - i128::from(frame.session_start_unix_nanos)) as f64
            / 1e9;
        let value = if frame.live_timing.is_none() && !(elapsed >= 0.0 && clock_s < expiry_s) {
            None
        } else {
            cell.value_si
        };
        if let Some(row) = inspection
            .products
            .iter_mut()
            .find(|r| r.kind == eew_products::ground_motion::ProductKind::DirectObservedNowcast)
        {
            row.availability = Availability::Present(Box::new(PresentRow {
                product_id: frame.product_id.clone(),
                measure: frame.measure.label().to_owned(),
                units: frame.measure.units().to_owned(),
                value: value.map_or(
                    CellValue::Withheld {
                        quality: eew_products::ground_motion::CellQuality::Missing,
                    },
                    |value| CellValue::ReportedUnknownUncertainty { value },
                ),
                support_count: u32::try_from(cell.contributing_inputs.len()).ok()?,
                age_s: if frame.live_timing.is_some() {
                    f64::NAN
                } else {
                    cell.oldest_data_age_nanos
                        .map_or(f64::NAN, |age| age as f64 / 1e9 + elapsed.max(0.0))
                },
                extrapolated: cell.extrapolated,
                dominant: true,
                qualification: frame.qualification.clone(),
                review_only: false,
            }));
        }
        inspection.qualification = frame.qualification.clone();
        for (name, value) in [
            ("Direct envelope revision", frame.revision.to_string()),
            ("Direct envelope model", frame.model_id.clone()),
            (
                "Direct envelope configuration SHA-256",
                frame.configuration_sha256.clone(),
            ),
            (
                "Direct envelope support",
                format!(
                    "{} station contributors; oldest data age; correlated windows; unknown total uncertainty",
                    cell.contributing_inputs.len()
                ),
            ),
        ] {
            inspection.provenance.push(ProvenanceEntry {
                name: name.to_owned(),
                value,
                full: None,
            });
        }
    }
    if let Some(field) = projected.map_prediction(measure) {
        use eew_viz::inspect::{Availability, CellValue, PresentRow, ProvenanceEntry};
        if !projected.map_prefers_direct() {
            inspection.qualification = field.qualification.clone();
        }
        let compatible = eew_viz::inspect::same_geometry(grid, &field.config.grid);
        if let Some(row) = inspection
            .products
            .iter_mut()
            .find(|r| r.kind == eew_products::ground_motion::ProductKind::SourcePrediction)
        {
            row.availability = if compatible {
                let cell = field.cells.get(inspection.target.index)?;
                let live = projected.is_live_shadow() && field.source.live_timing.is_some();
                let current = live
                    || (clock_s >= field.source.generated_time_s
                        && field.source.expiry_time_s.is_some_and(|t| clock_s < t));
                let value = cell
                    .prediction
                    .as_ref()
                    .filter(|_| current)
                    .map(|p| p.median_si);
                Availability::Present(Box::new(PresentRow {
                    product_id: field.product_id.clone(),
                    measure: format!("{:?}", field.measure),
                    units: field.units.clone(),
                    value: value.map_or(
                        CellValue::Withheld {
                            quality: eew_products::ground_motion::CellQuality::Missing,
                        },
                        |value| CellValue::ReportedUnknownUncertainty { value },
                    ),
                    support_count: 0,
                    age_s: if live {
                        f64::NAN
                    } else {
                        (clock_s - field.source.generated_time_s).max(0.0)
                    },
                    extrapolated: true,
                    dominant: !projected.map_prefers_direct(),
                    qualification: format!(
                        "{}; unavailable {:?}",
                        field.qualification, cell.unavailable_reason
                    ),
                    review_only: false,
                }))
            } else {
                Availability::DifferentGrid
            };
        }
        inspection.provenance.push(ProvenanceEntry {
            name: "Source prediction reference basis".to_owned(),
            value: format!(
                "{}; native source {}:{}; {:?}; Vs30 {} m/s ({})",
                field.config.model_id,
                field.source.product_id,
                field.source.revision,
                field.config.distance_basis,
                field.config.reference_site.vs30_mps,
                field.config.reference_site.label
            ),
            full: Some(field.qualification.clone()),
        });
    }
    Some(inspection)
}

/// Builds the scene for one replay instant.
///
/// Layer order is the specification's: context and graticule, translucent
/// field, uncertainty bands, rupture, fronts, then stations. Observed values
/// sit above every modelled surface.
#[must_use]
#[cfg(test)]
pub fn build(
    projected: &Projected,
    camera: Option<&MapCameraState>,
    viewport: Rect,
    clock_s: f64,
    options: SceneOptions<'_>,
) -> Scene {
    build_layers(projected, camera, viewport, Some(clock_s), options).into_scene()
}

/// Builds the two scientific paint groups around cartographic detail.
///
/// This is presentation-only partitioning of one unchanged command order. The
/// combined test scene remains equivalent for deterministic raster tests
/// and non-context surfaces.
#[must_use]
pub fn build_layers(
    projected: &Projected,
    camera: Option<&MapCameraState>,
    viewport: Rect,
    clock_s: Option<f64>,
    options: SceneOptions<'_>,
) -> ScientificLayers {
    let mut surface = Scene::new(
        pixels(viewport.width),
        pixels(viewport.height),
        neutral::CANVAS,
    );
    let mut marks = Scene::new(
        pixels(viewport.width),
        pixels(viewport.height),
        neutral::CANVAS,
    );
    // Only original published geography can establish a presentation extent.
    let Some(projection) = map_projection(projected, camera) else {
        return ScientificLayers { surface, marks };
    };

    // The graticule sits below the translucent field. This keeps the reference
    // frame visible without letting its dark lattice compete with rupture and
    // station geometry. Labels and the scale bar remain map chrome above the
    // scientific layers.
    if options.layers.is_on(Layer::Graticule) {
        push_bounds_graticule(&mut surface, &projection, projection.geographic_bounds());
    }
    if options.layers.is_on(Layer::Field) {
        let fields = FieldOptions {
            fill_alpha: eew_viz::fields::MAP_FIELD_ALPHA,
            show_cell_boundaries: options.cell_edges,
            show_extrapolation: options.layers.is_on(Layer::Extrapolation),
            show_age: options.layers.is_on(Layer::Age),
            ..FieldOptions::default()
        };
        if projected.map_prefers_direct()
            && let Some(frame) = projected.direct_nowcast(options.measure)
            && (clock_s.is_some() || frame.live_timing.is_some())
        {
            push_direct_motion_nowcast(
                &mut surface,
                &projection,
                frame,
                clock_s.unwrap_or(0.0),
                &fields,
            );
        } else if !projected.map_prefers_direct()
            && let Some(field) = projected.map_prediction(options.measure)
        {
            if projected.is_live_shadow() {
                eew_viz::fields::push_live_source_prediction(
                    &mut surface,
                    &projection,
                    field,
                    &fields,
                );
            } else if let Some(clock_s) = clock_s {
                push_source_prediction(&mut surface, &projection, field, clock_s, &fields);
            }
        } else if projected.map_source.is_none()
            && projected.direct_nowcasts().is_empty()
            && let Some(motion) = projected.legacy_motion_for(options.measure)
        {
            push_ground_motion_grid(&mut surface, &projection, motion, options.measure, &fields);
        }
    }
    if let Some(clock_s) = clock_s {
        let arrivals: Vec<_> = projected.map_arrival_fields().collect();
        if options.layers.is_on(Layer::Bands) {
            // S before P, so the nearer front draws over the farther band.
            for phase in [Phase::S, Phase::P] {
                for field in arrivals
                    .iter()
                    .copied()
                    .filter(|field| field.phase == phase)
                {
                    push_arrival_band(&mut marks, &projection, field, clock_s);
                }
            }
        }
        if options.layers.is_on(Layer::Rupture) {
            push_rupture(&mut marks, &projection, projected.patches(), clock_s);
        }
        for (layer, phase) in [(Layer::PFront, Phase::P), (Layer::SFront, Phase::S)] {
            if options.layers.is_on(layer) {
                for field in arrivals
                    .iter()
                    .copied()
                    .filter(|field| field.phase == phase)
                {
                    push_arrival_front(&mut marks, &projection, field, clock_s);
                }
            }
        }
    }
    if options.layers.is_on(Layer::Source) {
        for source in projected.source_estimates() {
            if let Some(point) = source.geometry.hypocenter() {
                push_source_point(&mut marks, &projection, point);
            }
        }
    }
    if options.layers.is_on(Layer::Stations) {
        push_stations(
            &mut marks,
            &projection,
            projected.stations(),
            Some(options.measure),
        );
        let selected =
            |motion: &&crate::projection::StationProduct<
                eew_products::ground_motion_v2::StationMotionObservation,
            >| { options.selected_motion_id == Some(motion.product_id.as_str()) };
        for motion in projected
            .station_motion()
            .iter()
            .filter(|m| !selected(m))
            .chain(projected.station_motion().iter().filter(selected))
        {
            crate::motion_ui::push_marker(
                &mut marks,
                &projection,
                motion,
                options.selected_motion_id == Some(motion.product_id.as_str()),
            );
        }
    }
    if options.show_sites {
        for site in projected.sites() {
            push_site_marker(
                &mut marks,
                &projection,
                site.payload.latitude_degrees,
                site.payload.longitude_degrees,
                site.payload.active,
                options.selected_site_id == Some(site.payload.site_id.as_str()),
            );
        }
    }
    // The pin is drawn last and unconditionally: it marks what the reader
    // chose, and hiding it behind a layer toggle would let the inspector report
    // a cell with nothing on the map pointing at it.
    if let Some((grid, row, column)) = options.pinned {
        push_pin(&mut marks, &projection, grid, row, column);
    }
    {
        // Last, and in a corner: the bar states the map's scale and must never
        // be the thing a data mark happens to cover.
        push_scale_bar(&mut marks, &projection.context_extent());
    }
    ScientificLayers { surface, marks }
}

/// Paints one named product on its own grid for comparison cards.
pub fn build_product_preview(
    projected: &Projected,
    kind: eew_products::ground_motion::ProductKind,
    viewport: Rect,
    dpi_scale: f32,
    clock_s: f64,
    measure: Measure,
    layers: &LayerSet,
) -> Result<Scene, CameraError> {
    use eew_products::ground_motion::ProductKind;
    let direct = (kind == ProductKind::DirectObservedNowcast)
        .then(|| projected.direct_nowcast(measure))
        .flatten();
    let source = (kind == ProductKind::SourcePrediction)
        .then(|| projected.source_prediction(measure))
        .flatten();
    let grid = projected
        .motions()
        .into_iter()
        .find(|g| g.product_kind == kind);
    let native_grid = direct
        .map(|f| &f.config.grid)
        .or_else(|| source.map(|f| &f.config.grid))
        .or_else(|| grid.map(|g| &g.grid));
    native_grid
        .map(|native_grid| {
            let camera =
                eew_viz::camera::MapCameraState::fit_grid(native_grid, viewport, dpi_scale)?;
            let transform = camera.display_transform(native_grid)?;
            let mut picture = eew_viz::raster::Scene::new(
                crate::scene::pixels(viewport.width),
                crate::scene::pixels(viewport.height),
                neutral::CANVAS,
            );
            let options = eew_viz::fields::FieldOptions {
                show_extrapolation: layers.is_on(eew_viz::layers::Layer::Extrapolation),
                show_age: layers.is_on(eew_viz::layers::Layer::Age),
                ..Default::default()
            };
            if !layers.is_on(Layer::Field) {
                return Ok(picture);
            }
            if let Some(frame) = direct {
                eew_viz::fields::push_direct_motion_nowcast(
                    &mut picture,
                    &transform,
                    frame,
                    clock_s,
                    &options,
                );
            } else if let Some(field) = source {
                if projected.is_live_shadow() {
                    eew_viz::fields::push_live_source_prediction(
                        &mut picture,
                        &transform,
                        field,
                        &options,
                    );
                } else {
                    eew_viz::fields::push_source_prediction(
                        &mut picture,
                        &transform,
                        field,
                        clock_s,
                        &options,
                    );
                }
            } else if let Some(grid) = grid {
                eew_viz::fields::push_ground_motion_grid(
                    &mut picture,
                    &transform,
                    grid,
                    measure,
                    &options,
                );
            }
            Ok::<_, eew_viz::camera::CameraError>(picture)
        })
        .unwrap_or_else(|| Ok(eew_viz::raster::Scene::new(1, 1, neutral::CANVAS)))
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
    push_scale_bar(
        &mut discard,
        &map_projection(projected, camera)?.context_extent(),
    )
}

/// Hit-test the exact original motion observation, using its admitted location
/// and the same camera transform as its marker. Ties retain stable product IDs.
pub(crate) fn motion_at(
    projected: &Projected,
    camera: Option<&MapCameraState>,
    point: Point,
) -> Option<eew_protocol::OpaqueId> {
    let projection = map_projection(projected, camera)?;
    let content = projection.content();
    if point.x < content.x
        || point.x > content.right()
        || point.y < content.y
        || point.y > content.bottom()
    {
        return None;
    }
    projected
        .station_motion()
        .iter()
        .filter_map(|item| {
            let marker = projection.project_point(&item.payload.location?);
            if marker.x < content.x
                || marker.x > content.right()
                || marker.y < content.y
                || marker.y > content.bottom()
            {
                return None;
            }
            let dx = marker.x - point.x;
            let dy = marker.y - point.y;
            let distance = dx.mul_add(dx, dy * dy);
            (distance <= 100.0).then_some((distance, item.product_id.clone()))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, id)| id)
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
    for motion in projected.station_motion() {
        if let Some(location) = motion.payload.location {
            reserve(projection.project_point(&location), 15.0);
        }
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
    for source in projected.source_estimates() {
        if let Some(hypocenter) = source.geometry.hypocenter() {
            reserve(projection.project_point(hypocenter), 12.0);
        }
    }
    if let Some(point) = pinned {
        reserve(point, 12.0);
    }
    rectangles
}

#[cfg(test)]
mod tests {
    use super::{
        CameraError, SceneOptions, build, build_layers, camera_status_text_with_context,
        fitted_camera, map_projection, pixels, scale_bar, site_at,
    };
    use crate::projection::{Projected, bundled_for_tests, bundled_with_site_for_tests};
    use eew_viz::{
        fields::MAP_FIELD_ALPHA, layers::LayerSet, layout::Rect, ramp::Measure, raster::Command,
        tokens::neutral,
    };

    #[test]
    fn the_initial_station_only_demo_has_markers_without_a_grid() {
        let projected =
            Projected::from_envelopes(&crate::projection::bundled_envelopes_for_tests(0));
        assert!(projected.grid().is_none());
        assert!(!projected.stations().is_empty());
        let viewport = Rect::new(72.0, 100.0, 900.0, 600.0);
        let camera = fitted_camera(&projected, viewport, 1.0)
            .unwrap()
            .expect("station extent");
        let scene = build_layers(
            &projected,
            Some(&camera),
            viewport,
            Some(0.0),
            SceneOptions {
                cell_edges: true,
                measure: Measure::Pga,
                layers: &LayerSet::default(),
                pinned: None,
                show_sites: true,
                selected_site_id: None,
                selected_motion_id: None,
            },
        );
        assert!(
            !scene
                .surface()
                .commands()
                .iter()
                .any(|c| matches!(c, Command::FieldCell { .. }))
        );
        assert!(
            scene
                .marks()
                .commands()
                .iter()
                .any(|c| matches!(c, Command::Disc { .. }))
        );
    }

    #[test]
    fn missing_replay_clock_cannot_draw_time_dependent_fronts_bands_or_rupture() {
        use eew_viz::layers::Layer;
        let projected = bundled_for_tests();
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let camera = fitted_camera(&projected, viewport, 1.0).unwrap().unwrap();
        let enabled = LayerSet::default();
        let options = SceneOptions {
            cell_edges: true,
            measure: Measure::Pga,
            layers: &enabled,
            pinned: None,
            show_sites: true,
            selected_site_id: None,
            selected_motion_id: None,
        };
        let live = build_layers(&projected, Some(&camera), viewport, None, options).into_scene();
        let mut disabled = enabled;
        for layer in [Layer::PFront, Layer::SFront, Layer::Bands, Layer::Rupture] {
            disabled.set(layer, false);
        }
        let reference = build_layers(
            &projected,
            Some(&camera),
            viewport,
            None,
            SceneOptions {
                layers: &disabled,
                ..options
            },
        )
        .into_scene();
        assert_eq!(live, reference);
        assert_ne!(
            live,
            build_layers(&projected, Some(&camera), viewport, Some(7.5), options).into_scene()
        );
    }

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
                cell_edges: true,
                measure: Measure::Pga,
                layers: &LayerSet::default(),
                pinned: None,
                show_sites: true,
                selected_site_id: None,
                selected_motion_id: None,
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
                cell_edges: true,
                measure: Measure::Pga,
                layers: &LayerSet::default(),
                pinned: None,
                show_sites: true,
                selected_site_id: None,
                selected_motion_id: None,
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
                    Command::FieldCell { alpha, .. } if *alpha == MAP_FIELD_ALPHA
                )
            })
            .expect("a scalar-field cell");

        assert!(
            first_graticule < first_field,
            "field cells must veil the graticule instead of the grid competing above them"
        );
    }

    #[test]
    fn split_paint_groups_preserve_order_and_keep_priority_marks_above_context() {
        let projected = bundled_for_tests();
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let camera = fitted_camera(&projected, viewport, 1.0)
            .expect("supported camera")
            .expect("bundled geography");
        let layers = LayerSet::default();
        let options = SceneOptions {
            cell_edges: true,
            measure: Measure::Pga,
            layers: &layers,
            pinned: None,
            show_sites: true,
            selected_site_id: None,
            selected_motion_id: None,
        };
        let split = build_layers(&projected, Some(&camera), viewport, Some(40.0), options);

        assert!(split.surface().commands().iter().any(|command| {
            matches!(command, Command::FieldCell { alpha, .. } if *alpha == MAP_FIELD_ALPHA)
        }));
        assert!(!split.marks().commands().iter().any(|command| {
            matches!(command, Command::FieldCell { alpha, .. } if *alpha == MAP_FIELD_ALPHA)
        }));
        assert!(
            split
                .marks()
                .commands()
                .iter()
                .any(|command| matches!(command, Command::Disc { .. })),
            "stations must stay in the priority-mark pass"
        );

        let recombined: Vec<Command> = split
            .surface()
            .commands()
            .iter()
            .chain(split.marks().commands())
            .cloned()
            .collect();
        let legacy = build(&projected, Some(&camera), viewport, 40.0, options);
        assert_eq!(
            legacy.commands(),
            recombined,
            "partitioning must not change the scientific command order"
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

    #[test]
    fn concurrent_arrival_geometry_follows_the_displayed_source() {
        use eew_products::{
            arrival::{ArrivalFieldRequest, Phase, VelocityModel, point_source_arrival_field},
            geometry::GeoPoint,
            grid::Grid,
            source::{SourceGeometry, SourceRevision},
        };
        let bundled = crate::projection::bundled_envelopes_for_tests(40_000_000_000);
        let producer_template = bundled.first().expect("template");
        let source_template = bundled
            .iter()
            .find(|envelope| envelope.payload_schema_version == SourceRevision::SCHEMA)
            .expect("source template");
        let grid = Grid::new("authored", 34.0, 36.0, -119.0, -117.0, 24, 24).expect("grid");
        let model = VelocityModel::new("authored", 6.0, 3.5, 0.1).expect("model");
        let mut envelopes = Vec::new();
        for (i, lat) in [34.6, 35.4].into_iter().enumerate() {
            let point = GeoPoint::new(lat, -118.0, 10.0).expect("source position");
            let mut source: SourceRevision =
                serde_json::from_value(source_template.payload.clone()).expect("source");
            source.product_id = format!("source.{i}");
            source.geometry = SourceGeometry::PointSource { hypocenter: point };
            let mut envelope = source_template.clone();
            envelope.product_id =
                eew_protocol::OpaqueId::new("test", &source.product_id).expect("source ID");
            envelope.payload = serde_json::to_value(source).expect("source payload");
            envelopes.push(envelope);
            for phase in [Phase::P, Phase::S] {
                let field = point_source_arrival_field(
                    ArrivalFieldRequest {
                        product_id: format!("arrival.{i}.{}", phase.label()),
                        source_revision_id: format!("source.{i}:1"),
                        phase,
                        origin_time_s: 0.0,
                        model: &model,
                        grid: &grid,
                        evidence_class: "synthetic_fault_injection".to_owned(),
                    },
                    &point,
                )
                .expect("arrival");
                let mut envelope = producer_template.clone();
                envelope.product_id =
                    eew_protocol::OpaqueId::new("test", &field.product_id).expect("id");
                envelope.product_kind = eew_protocol::ProductKind::ArrivalField;
                envelope.payload_schema_version = "eew.product.arrival-field/1".to_owned();
                envelope.payload = serde_json::to_value(field).expect("payload");
                envelope.lifecycle = eew_protocol::Lifecycle::Active;
                envelopes.push(envelope);
            }
        }
        let mut projected = Projected::from_envelopes(&envelopes);
        let viewport = Rect::new(0.0, 0.0, 800.0, 600.0);
        let camera = fitted_camera(&projected, viewport, 1.0)
            .expect("camera")
            .expect("arrival grid");
        let projection = map_projection(&projected, Some(&camera)).expect("projection");
        let mut layers = LayerSet::default();
        for layer in [
            eew_viz::layers::Layer::Graticule,
            eew_viz::layers::Layer::Stations,
            eew_viz::layers::Layer::Rupture,
            eew_viz::layers::Layer::Field,
        ] {
            if layers.is_on(layer) {
                layers.toggle(layer);
            }
        }
        let mut expected = eew_viz::raster::Scene::new(800, 600, neutral::CANVAS);
        for phase in [Phase::S, Phase::P] {
            for field in projected
                .arrival_fields()
                .into_iter()
                .filter(|field| field.phase == phase)
            {
                eew_viz::contours::push_arrival_band(&mut expected, &projection, field, 10.0);
            }
        }
        for phase in [Phase::P, Phase::S] {
            for field in projected
                .arrival_fields()
                .into_iter()
                .filter(|field| field.phase == phase)
            {
                eew_viz::contours::push_arrival_front(&mut expected, &projection, field, 10.0);
            }
        }
        assert!(!expected.commands().is_empty());
        eew_viz::chrome::push_scale_bar(&mut expected, &projection.context_extent());
        let render = |projected: &Projected| {
            build(
                projected,
                Some(&camera),
                viewport,
                10.0,
                SceneOptions {
                    cell_edges: true,
                    measure: Measure::Pga,
                    layers: &layers,
                    pinned: None,
                    show_sites: true,
                    selected_site_id: None,
                    selected_motion_id: None,
                },
            )
        };
        let scene = render(&projected);
        assert!(
            scene.commands() == expected.commands(),
            "a concurrent phase surface was omitted"
        );

        projected.map_source = Some("source.1".to_owned());
        let selected_envelopes = envelopes
            .into_iter()
            .filter(|envelope| {
                envelope.product_id.as_str() == "source.1"
                    || envelope.payload["source_revision_id"] == "source.1:1"
            })
            .collect::<Vec<_>>();
        let selected = Projected::from_envelopes(&selected_envelopes);
        assert!(
            render(&projected).commands() == render(&selected).commands(),
            "a different source's arrival band or front was drawn over the selected source"
        );
        projected.map_source = Some("source.unavailable".to_owned());
        assert_eq!(projected.map_arrival_fields().count(), 0);
    }
}
