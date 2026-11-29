//! The bundled demo's synthetic stations and ground-motion field.
//!
//! The current fixture evaluates attenuation at the closest point on its
//! declared rupture. The earlier editions retain their epicentral distance
//! and authored coverage fault for replay compatibility.
//!
//! Nothing here is measured. Every value is a fixed synthetic relation, and the
//! products that carry them say so.

use eew_products::{
    geometry::GeoPoint,
    grid::Grid,
    ground_motion::{Causality, CellQuality, GroundMotionGrid, ProductKind, StationObservation},
    rupture::RectangularFault,
};

use crate::BackendError;

/// Archived editions' authored support and age categories.
const SUPPORTED_WITHIN_KM: f64 = 110.0;
/// Beyond this distance the demo reports an old observation.
const STALE_BEYOND_KM: f64 = 135.0;
/// Centre bearing of the archived coverage-gap example.
const GAP_BEARING_DEG: f64 = 118.0;
/// Half-width of that gap.
const GAP_HALF_WIDTH_DEG: f64 = 13.0;

/// When an observation stops being reported as current.
///
/// A property of the observation rather than of its marker: a station silent
/// for this long is stale whether or not anything is drawing it.
const STATION_STALE_AT_S: f64 = 8.0;

const CENTRE_LAT_DEG: f64 = 35.80;
const CENTRE_LON_DEG: f64 = -117.60;

/// The synthetic magnitude the demo's relation is evaluated at.
const DEMO_MAGNITUDE: f64 = 6.6;

/// One synthetic station.
struct Site {
    name: &'static str,
    latitude: f64,
    longitude: f64,
    /// Multiplier standing in for site response.
    factor: f64,
    age_s: f64,
    clipped: bool,
}

/// Eight synthetic stations, including the fault states a renderer must draw.
///
/// The last two exist because the console knew how to draw a clipped marker
/// and a silent one and no fixture reached either. A drawn state that no
/// fixture reaches is a state nobody has seen.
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
    // Silent for most of a minute.
    Site {
        name: "SYN08",
        latitude: 34.95,
        longitude: -118.40,
        factor: 1.05,
        age_s: 42.0,
        clipped: false,
    },
];

/// The demo's peak-acceleration relation, in cm/s².
///
/// `ln(PGA) = a + b·M − c·ln(d + h) − e·d`, the offline reference package's
/// synthetic relation. It is not calibrated and is not a ground-motion model.
fn synthetic_pga(distance_km: f64) -> f64 {
    2.20_f64
        .mul_add(1.0, 1.10 * DEMO_MAGNITUDE)
        .mul_add(1.0, -1.30 * (distance_km + 8.0).ln() - 0.0035 * distance_km)
        .exp()
}

/// Initial great-circle bearing from `from` to `to`, in degrees.
///
/// Spherical trigonometry, computed here rather than borrowed from the
/// renderer: which direction one point lies from another is a fact about the
/// points.
fn initial_bearing_deg(from: &GeoPoint, to: &GeoPoint) -> f64 {
    let from_lat = from.latitude_deg().to_radians();
    let to_lat = to.latitude_deg().to_radians();
    let delta_lon = (to.longitude_deg() - from.longitude_deg()).to_radians();
    let y = delta_lon.sin() * to_lat.cos();
    let x = from_lat.cos().mul_add(
        to_lat.sin(),
        -(from_lat.sin() * to_lat.cos() * delta_lon.cos()),
    );
    y.atan2(x).to_degrees().rem_euclid(360.0)
}

/// The demo's station observations.
///
/// # Errors
///
/// Returns [`BackendError::ScenarioUnavailable`] when a fixed coordinate is
/// refused, which would mean a contract changed under the fixture.
pub fn build(_grid: &Grid) -> Result<Vec<StationObservation>, BackendError> {
    let hypocenter = GeoPoint::new(CENTRE_LAT_DEG - 0.03, CENTRE_LON_DEG, 8.0)
        .map_err(|_| BackendError::ScenarioUnavailable { part: "hypocenter" })?;
    observations(|site| eew_products::geometry::great_circle_km(&hypocenter, site))
}

pub(crate) fn finite_fault_stations(
    fault: &RectangularFault,
) -> Result<Vec<StationObservation>, BackendError> {
    observations(|site| fault.distance_to_surface_km(site))
}

fn observations(
    distance: impl Fn(&GeoPoint) -> f64,
) -> Result<Vec<StationObservation>, BackendError> {
    let mut observations = Vec::with_capacity(SITES.len());
    for site in &SITES {
        let location = GeoPoint::new(site.latitude, site.longitude, 0.0).map_err(|_| {
            BackendError::ScenarioUnavailable {
                part: "station site",
            }
        })?;
        observations.push(StationObservation {
            observation_id: format!("obs-{}", site.name),
            station_id: site.name.to_owned(),
            location,
            measure: "PGA".to_owned(),
            units: "cm/s^2".to_owned(),
            component: "geometric_mean_horizontal".to_owned(),
            value: synthetic_pga(distance(&location)) * site.factor,
            sigma_ln: 0.35,
            causality: Causality::Causal,
            data_age_s: site.age_s,
            clipped: site.clipped,
            // The provider's own word. `clipped` stays a separate flag because
            // a clipped record is wrong about its peak however fresh it is.
            quality: if site.age_s < STATION_STALE_AT_S {
                "ok"
            } else {
                "stale"
            }
            .to_owned(),
        });
    }
    Ok(observations)
}

/// The archived editions' epicentral field, including their coverage fault.
///
/// # Errors
///
/// Returns [`BackendError::ScenarioUnavailable`] when the grid will not yield
/// its cell centres.
pub fn motion(
    grid: &Grid,
    hypocenter: &GeoPoint,
    coverage_radius_km: f64,
) -> Result<GroundMotionGrid, BackendError> {
    let mut field = source_grid(grid, "synthetic_reference_attenuation_v1");
    for (i, site) in centers(grid)?.iter().enumerate() {
        let distance = eew_products::geometry::great_circle_km(hypocenter, site);
        field.values.push(synthetic_pga(distance));

        // Preserve the original missing-data and staleness fault cases for
        // clients explicitly replaying either of the archived editions.
        let bearing = initial_bearing_deg(hypocenter, site);
        let in_gap = (bearing - GAP_BEARING_DEG).abs() <= GAP_HALF_WIDTH_DEG;
        field.quality.push(
            if distance > coverage_radius_km || (in_gap && distance > SUPPORTED_WITHIN_KM) {
                CellQuality::Missing
            } else {
                CellQuality::Ok
            },
        );
        field.extrapolated[i] = distance > SUPPORTED_WITHIN_KM;
        field.data_age_s[i] = if distance > STALE_BEYOND_KM {
            14.0
        } else {
            1.5
        };
        field.support_count[i] = u32::from(distance <= SUPPORTED_WITHIN_KM);
    }
    Ok(field)
}

/// Whole-event source prediction. Its validity limit is measured from the
/// fault surface. Station values, receipt ages and gaps belong to their own
/// products and do not carve sectors out of this field.
pub(crate) fn finite_fault_motion(
    grid: &Grid,
    fault: &RectangularFault,
    max_rupture_distance_km: f64,
) -> Result<GroundMotionGrid, BackendError> {
    let mut field = source_grid(grid, "synthetic_finite_fault_rrup_v1");
    for receiver in centers(grid)? {
        let distance = fault.distance_to_surface_km(&receiver);
        field.values.push(synthetic_pga(distance));
        field.quality.push(if distance <= max_rupture_distance_km {
            CellQuality::Ok
        } else {
            CellQuality::Unsupported
        });
    }
    Ok(field)
}

fn centers(grid: &Grid) -> Result<Vec<GeoPoint>, BackendError> {
    grid.cell_centers()
        .map_err(|_| BackendError::ScenarioUnavailable {
            part: "cell centres",
        })
}

fn source_grid(grid: &Grid, model: &str) -> GroundMotionGrid {
    let count = grid.cell_count();
    GroundMotionGrid {
        schema_version: GroundMotionGrid::SCHEMA.to_owned(),
        product_id: "bundled-source-prediction".to_owned(),
        product_kind: ProductKind::SourcePrediction,
        measure: "PGA".to_owned(),
        units: "cm/s^2".to_owned(),
        source_revision_id: Some("event.demo.source:1".to_owned()),
        grid: grid.clone(),
        sigma_ln: vec![0.65; count],
        support_count: vec![0; count],
        nearest_observation_km: vec![None; count],
        data_age_s: vec![0.0; count],
        extrapolated: vec![false; count],
        quality: Vec::with_capacity(count),
        values: Vec::with_capacity(count),
        model_id: model.to_owned(),
        qualification: "development_unqualified".to_owned(),
        expiry_time_s: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{SITES, STATION_STALE_AT_S, build, initial_bearing_deg};
    use eew_products::{geometry::GeoPoint, grid::Grid};

    fn grid() -> Grid {
        Grid::new("test", 34.0, 37.0, -119.0, -116.0, 10, 10).expect("valid grid")
    }

    #[test]
    fn a_bearing_points_the_way_the_compass_does() {
        let origin = GeoPoint::new(35.0, -117.0, 0.0).expect("valid");
        let north = GeoPoint::new(36.0, -117.0, 0.0).expect("valid");
        let east = GeoPoint::new(35.0, -116.0, 0.0).expect("valid");
        let south = GeoPoint::new(34.0, -117.0, 0.0).expect("valid");
        assert!((initial_bearing_deg(&origin, &north) - 0.0).abs() < 1.0e-6);
        assert!((initial_bearing_deg(&origin, &east) - 90.0).abs() < 0.5);
        assert!((initial_bearing_deg(&origin, &south) - 180.0).abs() < 1.0e-6);
    }

    #[test]
    fn the_demo_publishes_a_clipped_station_and_a_silent_one() {
        let observations = build(&grid()).expect("builds");
        assert_eq!(observations.len(), SITES.len());
        assert!(
            observations.iter().any(|station| station.clipped),
            "a clipped marker nothing reaches is a state nobody has seen"
        );
        assert!(
            observations
                .iter()
                .any(|station| station.data_age_s >= STATION_STALE_AT_S),
            "the same argument applies to the silent marker"
        );
        assert!(
            observations
                .iter()
                .any(|station| station.quality == "stale"),
            "and the staleness has to reach the product, not only the marker"
        );
    }

    #[test]
    fn every_station_carries_its_units_and_component() {
        for station in build(&grid()).expect("builds") {
            assert_eq!(station.units, "cm/s^2");
            assert_eq!(station.measure, "PGA");
            assert_eq!(station.component, "geometric_mean_horizontal");
            assert!(station.value.is_finite() && station.value > 0.0);
        }
    }
}
