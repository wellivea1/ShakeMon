//! Regional geometry shared by every spatial product.
//!
//! The spherical model here mirrors the offline reference package so the two
//! implementations can be compared value for value. A production regional model
//! may adopt more exact geodesy while keeping this contract.

use serde::{Deserialize, Serialize};

use crate::ProductError;

/// Mean Earth radius in km, IUGG spherical approximation.
pub const EARTH_RADIUS_KM: f64 = 6371.0088;

/// A geographic position with depth measured positive downward.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GeoPoint {
    latitude_deg: f64,
    longitude_deg: f64,
    depth_km: f64,
}

impl GeoPoint {
    /// Builds a position, rejecting coordinates outside the valid domain.
    pub fn new(latitude_deg: f64, longitude_deg: f64, depth_km: f64) -> Result<Self, ProductError> {
        if !latitude_deg.is_finite() || !(-90.0..=90.0).contains(&latitude_deg) {
            return Err(ProductError::invalid("latitude", "must lie in [-90, 90]"));
        }
        if !longitude_deg.is_finite() || !(-180.0..=180.0).contains(&longitude_deg) {
            return Err(ProductError::invalid(
                "longitude",
                "must lie in [-180, 180]",
            ));
        }
        if !depth_km.is_finite() {
            return Err(ProductError::invalid("depth_km", "must be finite"));
        }
        Ok(Self {
            latitude_deg,
            longitude_deg,
            depth_km,
        })
    }

    /// Latitude in degrees.
    #[must_use]
    pub const fn latitude_deg(&self) -> f64 {
        self.latitude_deg
    }

    /// Longitude in degrees.
    #[must_use]
    pub const fn longitude_deg(&self) -> f64 {
        self.longitude_deg
    }

    /// Depth in km, positive downward.
    #[must_use]
    pub const fn depth_km(&self) -> f64 {
        self.depth_km
    }
}

/// Great-circle surface distance in km.
#[must_use]
pub fn great_circle_km(a: &GeoPoint, b: &GeoPoint) -> f64 {
    let lat1 = a.latitude_deg.to_radians();
    let lat2 = b.latitude_deg.to_radians();
    let delta_lat = lat2 - lat1;
    let delta_lon = (b.longitude_deg - a.longitude_deg).to_radians();
    let h =
        (delta_lat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (delta_lon / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS_KM * h.min(1.0).sqrt().asin()
}

/// Three-dimensional distance combining surface arc and depth difference.
#[must_use]
pub fn slant_distance_km(a: &GeoPoint, b: &GeoPoint) -> f64 {
    great_circle_km(a, b).hypot(b.depth_km - a.depth_km)
}

/// Returns the point offset east and north of `origin` at the given depth.
pub fn offset_to_geopoint(
    origin: &GeoPoint,
    east_km: f64,
    north_km: f64,
    depth_km: f64,
) -> Result<GeoPoint, ProductError> {
    let latitude = origin.latitude_deg + (north_km / EARTH_RADIUS_KM).to_degrees();
    let mean_lat = ((origin.latitude_deg + latitude) / 2.0).to_radians();
    let cos_lat = mean_lat.cos();
    if cos_lat.abs() < 1e-12 {
        return Err(ProductError::invalid(
            "longitude offset",
            "is undefined at the pole",
        ));
    }
    let longitude = origin.longitude_deg + (east_km / (EARTH_RADIUS_KM * cos_lat)).to_degrees();
    GeoPoint::new(latitude, longitude, depth_km)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_degree_of_latitude_is_about_111_km() {
        let a = GeoPoint::new(35.0, -117.0, 0.0).unwrap();
        let b = GeoPoint::new(36.0, -117.0, 0.0).unwrap();
        assert!((great_circle_km(&a, &b) - 111.195).abs() < 0.01);
    }

    #[test]
    fn identical_points_are_zero_apart() {
        let a = GeoPoint::new(34.5, -118.2, 3.0).unwrap();
        assert!(great_circle_km(&a, &a).abs() < 1e-12);
    }

    #[test]
    fn slant_distance_accounts_for_depth() {
        let a = GeoPoint::new(35.0, -117.0, 0.0).unwrap();
        let b = GeoPoint::new(35.0, -117.0, 10.0).unwrap();
        assert!((slant_distance_km(&a, &b) - 10.0).abs() < 1e-9);
    }

    #[test]
    fn offsets_round_trip() {
        let origin = GeoPoint::new(35.77, -117.60, 0.0).unwrap();
        let moved = offset_to_geopoint(&origin, 12.0, -8.0, 3.0).unwrap();
        let north = (moved.latitude_deg - origin.latitude_deg).to_radians() * EARTH_RADIUS_KM;
        assert!((north + 8.0).abs() < 1e-6);
    }

    #[test]
    fn invalid_coordinates_are_rejected() {
        assert!(GeoPoint::new(91.0, 0.0, 0.0).is_err());
        assert!(GeoPoint::new(0.0, 181.0, 0.0).is_err());
        assert!(GeoPoint::new(f64::NAN, 0.0, 0.0).is_err());
        assert!(GeoPoint::new(0.0, 0.0, f64::INFINITY).is_err());
    }
}
