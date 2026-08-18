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
    layout::Rect,
    map::{
        FieldOptions, Projection, push_arrival_band, push_arrival_front, push_ground_motion_grid,
        push_rupture, push_stations,
    },
    ramp::Measure,
    raster::Scene,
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
const CELLS: u32 = 24;

/// Human-readable identity of the bundled scenario.
pub const NAME: &str = "Bundled finite-fault demo";

/// The materialized scenario.
pub struct Bundled {
    grid: Grid,
    patches: Vec<FaultPatch>,
    p_field: ArrivalField,
    s_field: ArrivalField,
    motion: GroundMotionGrid,
    stations: Vec<StationObservation>,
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
            "bundled-demo-24x24",
            35.20,
            36.30,
            -118.20,
            -117.10,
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
        }
    }

    /// Builds the scene for one replay instant.
    ///
    /// Layer order is the specification's: field, then uncertainty bands, then
    /// rupture, then fronts, then stations. Observed values sit above every
    /// modelled surface.
    pub fn scene(&self, viewport: Rect, clock_s: f64, measure: Measure) -> Scene {
        let mut scene = Scene::new(
            pixels(viewport.width),
            pixels(viewport.height),
            neutral::CANVAS,
        );
        let projection = Projection::for_grid(&self.grid, viewport);

        push_ground_motion_grid(
            &mut scene,
            &projection,
            &self.motion,
            measure,
            &FieldOptions::default(),
        );
        for field in [&self.s_field, &self.p_field] {
            push_arrival_band(&mut scene, &projection, field, clock_s);
        }
        push_rupture(&mut scene, &projection, &self.patches, clock_s);
        for field in [&self.p_field, &self.s_field] {
            push_arrival_front(&mut scene, &projection, field, clock_s);
        }
        push_stations(&mut scene, &projection, &self.stations, Some(measure));
        scene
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

    for (index, site) in grid.cell_centers().ok()?.iter().enumerate() {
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
        let far = distance > 88.0;
        quality.push(if far && index % 5 == 0 {
            CellQuality::Missing
        } else {
            CellQuality::Ok
        });
        extrapolated.push(distance > 68.0);
        ages.push(if distance > 80.0 { 14.0 } else { 1.5 });
        support.push(u32::from(distance <= 68.0));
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

/// Six stations across two providers, matching the reference vector layout.
fn stations(grid: &Grid) -> Option<Vec<StationObservation>> {
    const SITES: [(&str, f64, f64, f64, f64); 6] = [
        ("SYN01", 35.90, -117.75, 1.45, 1.2),
        ("SYN02", 35.70, -117.40, 0.72, 1.8),
        ("SYN03", 35.55, -117.85, 1.10, 2.4),
        ("SYN04", 36.05, -117.35, 0.88, 3.1),
        ("SYN05", 35.35, -117.55, 1.62, 1.5),
        ("SYN06", 36.20, -117.95, 0.65, 9.6),
    ];
    let hypocenter = GeoPoint::new(35.77, -117.60, 8.0).ok()?;
    let _ = grid;

    let mut observations = Vec::with_capacity(SITES.len());
    for (name, latitude, longitude, factor, age) in SITES {
        let location = GeoPoint::new(latitude, longitude, 0.0).ok()?;
        let distance = eew_products::geometry::great_circle_km(&hypocenter, &location);
        let ln_pga = 2.20 + 1.10 * 6.6 - 1.30 * (distance + 8.0).ln() - 0.0035 * distance;
        observations.push(StationObservation {
            observation_id: format!("obs-{name}"),
            station_id: name.to_owned(),
            location,
            measure: "PGA".to_owned(),
            units: "cm/s^2".to_owned(),
            component: "geometric_mean_horizontal".to_owned(),
            value: ln_pga.exp() * factor,
            sigma_ln: 0.35,
            causality: Causality::Causal,
            data_age_s: age,
            clipped: false,
            quality: if age < 5.0 { "ok" } else { "stale" }.to_owned(),
        });
    }
    Some(observations)
}
