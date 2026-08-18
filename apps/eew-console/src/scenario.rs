//! The bundled deterministic scenario.
//!
//! This is a fixture, not a live product stream. It is built from the same
//! `eew-products` types the scientific core will emit, so the map draws real
//! product structures rather than display-only stand-ins, and nothing in the
//! console has to invent a scientific value.
//!
//! It runs entirely offline: no network, no private provider data.

use eew_products::{
    arrival::{
        ArrivalField, ArrivalFieldRequest, Phase, VelocityModel, finite_fault_arrival_field,
    },
    geometry::GeoPoint,
    grid::Grid,
    ground_motion::{Causality, CellQuality, GroundMotionGrid, ProductKind, StationObservation},
    rupture::{FaultPatch, RectangularFault},
};
use eew_viz::{
    inspect::{Hold, Inspection, Subject, probe},
    layers::{Layer, LayerSet},
    layout::Rect,
    map::{
        FieldOptions, Projection, STATION_STALE_AT_S, ScaleBar, push_arrival_band,
        push_arrival_front, push_graticule, push_ground_motion_grid, push_pin, push_rupture,
        push_scale_bar, push_stations,
    },
    ramp::Measure,
    raster::{Point, Scene},
    tokens::neutral,
};

/// Converts a viewport dimension into a whole pixel count.
///
/// Clamped to a window-sized range, so a degenerate or absurd layout produces
/// a small frame rather than an unspecified conversion.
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

/// Length of the bundled replay in seconds.
pub const DURATION_S: f64 = 40.0;

/// Grid resolution along each axis.
const CELLS: u32 = 30;

/// Half-extent of the displayed region, in degrees.
///
/// Widened from the original 0.55 after looking at the rendered map: over a
/// 120 km box a single M 6.6 keeps every cell in the top third of the fixed
/// display domain, so the field painted as one flat orange sheet. The domain is
/// fixed by specification and auto-scaling is prohibited, so the fix belongs to
/// the scenario: show enough ground for the attenuation to be visible.
const HALF_EXTENT_DEG: f64 = 1.5;

/// Centre of the displayed region.
const CENTRE_LAT_DEG: f64 = 35.80;
/// Centre of the displayed region.
const CENTRE_LON_DEG: f64 = -117.60;

/// Human-readable identity of the bundled scenario.
pub const NAME: &str = "Bundled finite-fault demo";

/// Where the pointer is looking, and whether that look is held.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Focus {
    /// Position in map coordinates.
    pub point: Point,
    /// Transient or held.
    pub hold: Hold,
}

/// The materialized scenario.
pub struct Bundled {
    grid: Grid,
    patches: Vec<FaultPatch>,
    p_field: ArrivalField,
    s_field: ArrivalField,
    motion: GroundMotionGrid,
    stations: Vec<StationObservation>,
    hypocenter: Option<GeoPoint>,
}

impl Bundled {
    /// Builds the scenario. Deterministic: no clock, no randomness.
    ///
    /// Construction cannot fail for these fixed inputs, but the product
    /// constructors are fallible by design, so any failure collapses to an
    /// empty scenario rather than a panic in a UI thread.
    pub fn build() -> Self {
        Self::try_build().unwrap_or_else(Self::empty)
    }

    fn try_build() -> Option<Self> {
        let grid = Grid::new(
            "bundled-demo-30x30",
            CENTRE_LAT_DEG - HALF_EXTENT_DEG,
            CENTRE_LAT_DEG + HALF_EXTENT_DEG,
            CENTRE_LON_DEG - HALF_EXTENT_DEG,
            CENTRE_LON_DEG + HALF_EXTENT_DEG,
            CELLS,
            CELLS,
        )
        .ok()?;

        let fault = RectangularFault::new(
            GeoPoint::new(35.77, -117.60, 8.0).ok()?,
            320.0,
            85.0,
            40.0,
            12.0,
            0.30,
            0.55,
            2.8,
        )
        .ok()?;
        let patches = fault.discretize(20, 6).ok()?;
        let model = VelocityModel::new("constant_regional_reference_v1", 6.1, 3.55, 0.06).ok()?;

        let field = |phase: Phase| {
            finite_fault_arrival_field(
                ArrivalFieldRequest {
                    product_id: format!("arrival-{}", phase.label()),
                    source_revision_id: "bundled:3".to_owned(),
                    phase,
                    origin_time_s: 0.0,
                    model: &model,
                    grid: &grid,
                    evidence_class: "synthetic_reference".to_owned(),
                },
                &patches,
            )
            .ok()
        };
        let p_field = field(Phase::P)?;
        let s_field = field(Phase::S)?;

        let hypocenter = fault.hypocenter().ok()?;
        let motion = motion_grid(&grid, &hypocenter)?;
        let stations = stations(&grid)?;

        Some(Self {
            grid,
            patches,
            p_field,
            s_field,
            motion,
            stations,
            hypocenter: Some(hypocenter),
        })
    }

    fn empty() -> Self {
        // Unreachable for the fixed inputs above; present so a construction
        // failure degrades to a blank map instead of terminating the console.
        let grid = Grid::new("empty", 0.0, 1.0, 0.0, 1.0, 1, 1)
            .unwrap_or_else(|_| unreachable!("a unit grid is always valid"));
        Self {
            grid: grid.clone(),
            patches: Vec::new(),
            p_field: blank_field(&grid, Phase::P),
            s_field: blank_field(&grid, Phase::S),
            motion: blank_motion(&grid),
            stations: Vec::new(),
            hypocenter: None,
        }
    }

    /// The grid every product in this scenario is defined on.
    pub const fn grid(&self) -> &Grid {
        &self.grid
    }

    /// The fault discretization.
    pub fn patches(&self) -> &[FaultPatch] {
        &self.patches
    }

    /// Station observations.
    pub fn stations(&self) -> &[StationObservation] {
        &self.stations
    }

    /// The dominant ground-motion product.
    pub const fn motion(&self) -> &GroundMotionGrid {
        &self.motion
    }

    /// The hypocentre, when the scenario has a source.
    pub const fn hypocenter(&self) -> Option<&GeoPoint> {
        self.hypocenter.as_ref()
    }

    /// The kind the map paints.
    pub const fn dominant(&self) -> ProductKind {
        self.motion.product_kind
    }

    /// Every ground-motion product this scenario actually produced.
    ///
    /// One, at present. The list exists so the comparison table reads the
    /// scenario rather than a constant, and gains rows the moment the pipeline
    /// produces a second kind.
    pub fn motions(&self) -> Vec<&GroundMotionGrid> {
        vec![&self.motion]
    }

    /// Both arrival fields, in display order.
    pub fn arrival_fields(&self) -> Vec<&ArrivalField> {
        vec![&self.p_field, &self.s_field]
    }

    /// The projection used for a viewport.
    pub fn projection(&self, viewport: Rect) -> Projection {
        Projection::for_grid(&self.grid, viewport)
    }

    /// Inspects a point on the map, or reports that it is off the grid.
    pub fn inspect(&self, viewport: Rect, clock_s: f64, focus: Focus) -> Option<Inspection> {
        let arrivals = self.arrival_fields();
        let motions = self.motions();
        let subject = Subject {
            grid: &self.grid,
            arrivals: &arrivals,
            motions: &motions,
            dominant: self.dominant(),
            stations: &self.stations,
            hypocenter: self.hypocenter.as_ref(),
            patches: &self.patches,
            clock_s,
            scenario: NAME,
        };
        probe(
            &subject,
            &self.projection(viewport),
            focus.point,
            focus.hold,
        )
    }

    /// Builds the scene for one replay instant.
    ///
    /// Layer order is the specification's: graticule, field, then uncertainty
    /// bands, then rupture, then fronts, then stations. Observed values sit
    /// above every modelled surface.
    pub fn scene(
        &self,
        viewport: Rect,
        clock_s: f64,
        measure: Measure,
        layers: &LayerSet,
        pinned: Option<(u32, u32)>,
    ) -> Scene {
        let mut scene = Scene::new(
            pixels(viewport.width),
            pixels(viewport.height),
            neutral::CANVAS,
        );
        let projection = Projection::for_grid(&self.grid, viewport);

        if layers.is_on(Layer::Field) {
            push_ground_motion_grid(
                &mut scene,
                &projection,
                &self.motion,
                measure,
                &FieldOptions {
                    // The overlays are the field's own qualifications, so they
                    // are switched with the same control that asked for the
                    // field rather than living somewhere else.
                    show_extrapolation: layers.is_on(Layer::Extrapolation),
                    show_age: layers.is_on(Layer::Age),
                    ..FieldOptions::default()
                },
            );
        }
        // The graticule draws over the field, not under it. Under an opaque
        // field it was invisible, which made a reference frame that referenced
        // nothing; over it, the lines are plainly furniture and no reader will
        // mistake a hairline for a cell value.
        if layers.is_on(Layer::Graticule) {
            push_graticule(&mut scene, &projection, &self.grid);
        }
        if layers.is_on(Layer::Bands) {
            for field in [&self.s_field, &self.p_field] {
                push_arrival_band(&mut scene, &projection, field, clock_s);
            }
        }
        if layers.is_on(Layer::Rupture) {
            push_rupture(&mut scene, &projection, &self.patches, clock_s);
        }
        for (layer, field) in [
            (Layer::PFront, &self.p_field),
            (Layer::SFront, &self.s_field),
        ] {
            if layers.is_on(layer) {
                push_arrival_front(&mut scene, &projection, field, clock_s);
            }
        }
        if layers.is_on(Layer::Stations) {
            push_stations(&mut scene, &projection, &self.stations, Some(measure));
        }
        // The pin is drawn last and unconditionally: it marks what the reader
        // chose, and hiding it behind a layer toggle would let the inspector
        // report a cell with nothing on the map pointing at it.
        if let Some((row, column)) = pinned {
            push_pin(&mut scene, &projection, &self.grid, row, column);
        }
        if layers.is_on(Layer::Graticule) {
            // Last, and in a corner: the bar states the map's scale and must
            // never be the thing a data mark happens to cover.
            push_scale_bar(&mut scene, &projection, &self.grid);
        }
        scene
    }

    /// The scale bar the map draws, so the caller can label it.
    pub fn scale_bar(&self, viewport: Rect) -> Option<ScaleBar> {
        let mut discard = Scene::new(1, 1, neutral::CANVAS);
        push_scale_bar(&mut discard, &self.projection(viewport), &self.grid)
    }
}

fn blank_field(grid: &Grid, phase: Phase) -> ArrivalField {
    let count = grid.cell_count();
    ArrivalField {
        schema_version: ArrivalField::SCHEMA.to_owned(),
        product_id: "empty".to_owned(),
        source_revision_id: "empty".to_owned(),
        phase,
        source_representation: "unknown_tentative".to_owned(),
        velocity_model_id: "empty".to_owned(),
        grid: grid.clone(),
        earliest_s: vec![f64::MAX; count],
        nominal_s: vec![f64::MAX; count],
        latest_s: vec![f64::MAX; count],
        controlling_patch_id: vec![None; count],
        extrapolated: vec![true; count],
        evidence_class: "none".to_owned(),
    }
}

fn blank_motion(grid: &Grid) -> GroundMotionGrid {
    let count = grid.cell_count();
    GroundMotionGrid {
        schema_version: GroundMotionGrid::SCHEMA.to_owned(),
        product_id: "empty".to_owned(),
        product_kind: ProductKind::DirectObservedNowcast,
        measure: "PGA".to_owned(),
        units: "cm/s^2".to_owned(),
        source_revision_id: None,
        grid: grid.clone(),
        values: vec![0.0; count],
        sigma_ln: vec![0.0; count],
        support_count: vec![0; count],
        nearest_observation_km: vec![None; count],
        data_age_s: vec![0.0; count],
        extrapolated: vec![true; count],
        // Every cell absent: a blank map states that it has nothing, rather
        // than painting zeros that would read as a measured quiet.
        quality: vec![CellQuality::Missing; count],
        model_id: "empty".to_owned(),
        qualification: "development_unqualified".to_owned(),
        expiry_time_s: None,
    }
}

/// Distance within which the synthetic network is treated as supporting a cell.
///
/// Scaled with the displayed region: on a wider map a fixed 68 km would put
/// every visible cell beyond support, and an entirely hatched field states
/// nothing that a caption could not.
const SUPPORTED_WITHIN_KM: f64 = 110.0;
/// Distance beyond which contributing data is treated as stale.
const STALE_BEYOND_KM: f64 = 135.0;
/// Distance beyond which no cell reports a value at all.
const MISSING_BEYOND_KM: f64 = 165.0;

/// Bearing of the synthetic network's coverage gap, degrees from north.
const GAP_BEARING_DEG: f64 = 118.0;
/// Half-width of that gap, in degrees of bearing.
const GAP_HALF_WIDTH_DEG: f64 = 13.0;

/// The thresholds must be ordered, or a cell could be missing while still
/// counted as supported.
const _: () = {
    assert!(SUPPORTED_WITHIN_KM < STALE_BEYOND_KM);
    assert!(STALE_BEYOND_KM < MISSING_BEYOND_KM);
};

/// A source-prediction field from the project-authored synthetic relation.
///
/// The relation is deliberately synthetic and carries no regional validity,
/// which is why the product is labelled development-unqualified.
fn motion_grid(grid: &Grid, hypocenter: &GeoPoint) -> Option<GroundMotionGrid> {
    let count = grid.cell_count();
    let mut values = Vec::with_capacity(count);
    let mut ages = Vec::with_capacity(count);
    let mut extrapolated = Vec::with_capacity(count);
    let mut quality = Vec::with_capacity(count);
    let mut support = Vec::with_capacity(count);

    for site in &grid.cell_centers().ok()? {
        let distance = eew_products::geometry::great_circle_km(hypocenter, site);
        // ln(PGA) = a + b*M - c*ln(d + h) - d*dist, matching the offline
        // reference package's synthetic relation.
        let ln_pga = 2.20 + 1.10 * 6.6 - 1.30 * (distance + 8.0).ln() - 0.0035 * distance;
        values.push(ln_pga.exp());

        // A far corner is left unmeasured, and a band beyond it goes stale, so
        // the honesty encodings are visible in the bundled scenario rather
        // than only in tests.
        // Thresholds sit near the edge of the region so the qualified cells
        // form a legible margin rather than swallowing the field.
        // A coherent wedge with no coverage, rather than every fifth cell.
        // The modular version drew a regular lattice of unpainted squares that
        // read as a rendering fault; a real gap in a network is a region.
        let bearing = eew_viz::inspect::initial_bearing_deg(hypocenter, site);
        let in_gap = (bearing - GAP_BEARING_DEG).abs() <= GAP_HALF_WIDTH_DEG;
        quality.push(
            if distance > MISSING_BEYOND_KM || (in_gap && distance > SUPPORTED_WITHIN_KM) {
                CellQuality::Missing
            } else {
                CellQuality::Ok
            },
        );
        extrapolated.push(distance > SUPPORTED_WITHIN_KM);
        ages.push(if distance > STALE_BEYOND_KM {
            14.0
        } else {
            1.5
        });
        support.push(u32::from(distance <= SUPPORTED_WITHIN_KM));
    }

    Some(GroundMotionGrid {
        schema_version: GroundMotionGrid::SCHEMA.to_owned(),
        product_id: "bundled-source-prediction".to_owned(),
        product_kind: ProductKind::SourcePrediction,
        measure: "PGA".to_owned(),
        units: "cm/s^2".to_owned(),
        source_revision_id: Some("bundled:3".to_owned()),
        grid: grid.clone(),
        sigma_ln: vec![0.65; count],
        support_count: support,
        nearest_observation_km: vec![None; count],
        data_age_s: ages,
        extrapolated,
        quality,
        values,
        model_id: "synthetic_reference_attenuation_v1".to_owned(),
        qualification: "development_unqualified".to_owned(),
        expiry_time_s: None,
    })
}

/// One synthetic station.
struct Site {
    /// Station code.
    name: &'static str,
    /// Latitude in degrees.
    latitude: f64,
    /// Longitude in degrees.
    longitude: f64,
    /// Multiplier applied to the modelled value, standing in for site response.
    factor: f64,
    /// Age of the observation in seconds.
    age_s: f64,
    /// Whether the record clipped.
    clipped: bool,
}

/// Eight synthetic stations, including the fault states the renderer draws.
///
/// The first six match the reference vector's layout. The last two exist because
/// the station health encodings of `planning/14` §6.3 were implemented and then
/// never exercised: the renderer knew how to draw a clipped marker and a silent
/// one, and the bundled scenario contained neither, so campaign §21's "observe
/// packet/station faults" could not be checked by looking. A drawn state that no
/// fixture reaches is a state nobody has seen.
fn stations(grid: &Grid) -> Option<Vec<StationObservation>> {
    const SITES: [Site; 8] = [
        Site {
            name: "SYN01",
            latitude: 35.90,
            longitude: -117.75,
            factor: 1.45,
            age_s: 1.2,
            clipped: false,
        },
        Site {
            name: "SYN02",
            latitude: 35.70,
            longitude: -117.40,
            factor: 0.72,
            age_s: 1.8,
            clipped: false,
        },
        Site {
            name: "SYN03",
            latitude: 35.55,
            longitude: -117.85,
            factor: 1.10,
            age_s: 2.4,
            clipped: false,
        },
        Site {
            name: "SYN04",
            latitude: 36.05,
            longitude: -117.35,
            factor: 0.88,
            age_s: 3.1,
            clipped: false,
        },
        Site {
            name: "SYN05",
            latitude: 35.35,
            longitude: -117.55,
            factor: 1.62,
            age_s: 1.5,
            clipped: false,
        },
        Site {
            name: "SYN06",
            latitude: 36.20,
            longitude: -117.95,
            factor: 0.65,
            age_s: 9.6,
            clipped: false,
        },
        // Close in and saturated: its peak is a floor, not a measurement.
        Site {
            name: "SYN07",
            latitude: 35.72,
            longitude: -117.52,
            factor: 2.40,
            age_s: 0.9,
            clipped: true,
        },
        // Silent for most of a minute. Its ring goes hollow and it offers no
        // value to read off the scale.
        Site {
            name: "SYN08",
            latitude: 34.95,
            longitude: -118.40,
            factor: 1.05,
            age_s: 42.0,
            clipped: false,
        },
    ];
    let hypocenter = GeoPoint::new(CENTRE_LAT_DEG - 0.03, CENTRE_LON_DEG, 8.0).ok()?;
    let _ = grid;

    let mut observations = Vec::with_capacity(SITES.len());
    for site in SITES {
        let location = GeoPoint::new(site.latitude, site.longitude, 0.0).ok()?;
        let distance = eew_products::geometry::great_circle_km(&hypocenter, &location);
        let ln_pga = 2.20 + 1.10 * 6.6 - 1.30 * (distance + 8.0).ln() - 0.0035 * distance;
        observations.push(StationObservation {
            observation_id: format!("obs-{}", site.name),
            station_id: site.name.to_owned(),
            location,
            measure: "PGA".to_owned(),
            units: "cm/s^2".to_owned(),
            component: "geometric_mean_horizontal".to_owned(),
            value: ln_pga.exp() * site.factor,
            sigma_ln: 0.35,
            causality: Causality::Causal,
            data_age_s: site.age_s,
            clipped: site.clipped,
            // The provider's own word. `clipped` is a separate flag because a
            // clipped record is wrong about its peak however fresh it is.
            quality: if site.age_s < STATION_STALE_AT_S {
                "ok"
            } else {
                "stale"
            }
            .to_owned(),
        });
    }
    Some(observations)
}
