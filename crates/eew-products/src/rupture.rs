//! Fault geometry and rupture progress.
//!
//! Strike is measured clockwise from north; dip is measured downward from
//! horizontal, to the right of the strike direction. Along-strike `s` and
//! down-dip `d` are km from the fault centre, so `s` spans
//! `[-length/2, +length/2]` and `d` spans `[-width/2, +width/2]`.
//!
//! Patch rupture onset is the fault-plane distance from the hypocentre divided
//! by the rupture velocity. This matches the offline reference exactly so the
//! two implementations can be compared value for value.

use serde::{Deserialize, Serialize};

use crate::{
    ProductError,
    geometry::{EARTH_RADIUS_KM, GeoPoint, offset_to_geopoint},
};

/// Whether a patch has ruptured at a given time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchState {
    /// The rupture front has passed this patch.
    Ruptured,
    /// The rupture front has not reached this patch.
    Unruptured,
    /// Onset uncertainty spans the query time.
    Uncertain,
}

/// One discretized element of a rupture surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaultPatch {
    /// Stable identity for this patch within its discretization.
    pub patch_id: String,
    /// Index along strike.
    pub along_index: u32,
    /// Index down dip.
    pub down_index: u32,
    /// Along-strike coordinate in km from the fault centre.
    pub along_strike_km: f64,
    /// Down-dip coordinate in km from the fault centre.
    pub down_dip_km: f64,
    /// Geographic centre of the patch.
    pub center: GeoPoint,
    /// Rupture onset in seconds after origin.
    pub rupture_onset_s: f64,
}

/// A planar rectangular rupture surface with a hypocentre on the plane.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RectangularFault {
    center: GeoPoint,
    strike_deg: f64,
    dip_deg: f64,
    length_km: f64,
    width_km: f64,
    hypocenter_along_fraction: f64,
    hypocenter_down_fraction: f64,
    rupture_velocity_km_s: f64,
}

impl RectangularFault {
    /// Builds a fault, rejecting geometry that cannot describe a surface.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        center: GeoPoint,
        strike_deg: f64,
        dip_deg: f64,
        length_km: f64,
        width_km: f64,
        hypocenter_along_fraction: f64,
        hypocenter_down_fraction: f64,
        rupture_velocity_km_s: f64,
    ) -> Result<Self, ProductError> {
        if !(length_km.is_finite() && length_km > 0.0) || !(width_km.is_finite() && width_km > 0.0)
        {
            return Err(ProductError::invalid(
                "fault dimensions",
                "length and width must be positive and finite",
            ));
        }
        if !dip_deg.is_finite() || !(0.0..=90.0).contains(&dip_deg) {
            return Err(ProductError::invalid("dip", "must lie in [0, 90] degrees"));
        }
        if !strike_deg.is_finite() {
            return Err(ProductError::invalid("strike", "must be finite"));
        }
        if !(rupture_velocity_km_s.is_finite() && rupture_velocity_km_s > 0.0) {
            return Err(ProductError::invalid(
                "rupture velocity",
                "must be positive and finite",
            ));
        }
        for fraction in [hypocenter_along_fraction, hypocenter_down_fraction] {
            if !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
                return Err(ProductError::invalid(
                    "hypocentre fraction",
                    "must lie in [0, 1]",
                ));
            }
        }
        Ok(Self {
            center,
            strike_deg,
            dip_deg,
            length_km,
            width_km,
            hypocenter_along_fraction,
            hypocenter_down_fraction,
            rupture_velocity_km_s,
        })
    }

    /// Along-strike hypocentre coordinate in km from the fault centre.
    #[must_use]
    pub fn hypocenter_along_km(&self) -> f64 {
        (self.hypocenter_along_fraction - 0.5) * self.length_km
    }

    /// Down-dip hypocentre coordinate in km from the fault centre.
    #[must_use]
    pub fn hypocenter_down_km(&self) -> f64 {
        (self.hypocenter_down_fraction - 0.5) * self.width_km
    }

    /// Rupture velocity in km/s.
    #[must_use]
    pub const fn rupture_velocity_km_s(&self) -> f64 {
        self.rupture_velocity_km_s
    }

    /// Maps plane coordinates to a geographic position.
    pub fn plane_point(
        &self,
        along_strike_km: f64,
        down_dip_km: f64,
    ) -> Result<GeoPoint, ProductError> {
        let strike = self.strike_deg.to_radians();
        let dip = self.dip_deg.to_radians();
        let east = along_strike_km * strike.sin() + down_dip_km * strike.cos() * dip.cos();
        let north = along_strike_km * strike.cos() - down_dip_km * strike.sin() * dip.cos();
        let depth = self.center.depth_km() + down_dip_km * dip.sin();
        if depth < 0.0 {
            return Err(ProductError::invalid(
                "fault geometry",
                "places a patch above the free surface",
            ));
        }
        offset_to_geopoint(&self.center, east, north, depth)
    }

    /// Geographic position of the hypocentre on the fault plane.
    pub fn hypocenter(&self) -> Result<GeoPoint, ProductError> {
        self.plane_point(self.hypocenter_along_km(), self.hypocenter_down_km())
    }

    /// Corners of the rectangular plane, in order around its perimeter.
    ///
    /// # Errors
    /// Returns a geometry error if a corner is above the surface or outside
    /// the regional coordinate representation.
    pub fn corners(&self) -> Result<[GeoPoint; 4], ProductError> {
        let along = self.length_km / 2.0;
        let down = self.width_km / 2.0;
        Ok([
            self.plane_point(-along, -down)?,
            self.plane_point(along, -down)?,
            self.plane_point(along, down)?,
            self.plane_point(-along, down)?,
        ])
    }

    /// Shortest three-dimensional distance to the bounded rupture plane, in km.
    /// Uses the same regional east/north/depth coordinates as `plane_point`.
    /// An off-centre hypocentre affects onset times, not this geometric distance.
    #[must_use]
    pub fn distance_to_surface_km(&self, receiver: &GeoPoint) -> f64 {
        let mean_lat = (self.center.latitude_deg() + receiver.latitude_deg()) / 2.0;
        let delta_lon = (receiver.longitude_deg() - self.center.longitude_deg() + 180.0)
            .rem_euclid(360.0)
            - 180.0;
        let east = EARTH_RADIUS_KM * delta_lon.to_radians() * mean_lat.to_radians().cos();
        let north =
            EARTH_RADIUS_KM * (receiver.latitude_deg() - self.center.latitude_deg()).to_radians();
        let depth = receiver.depth_km() - self.center.depth_km();
        let (sin_strike, cos_strike) = self.strike_deg.to_radians().sin_cos();
        let (sin_dip, cos_dip) = self.dip_deg.to_radians().sin_cos();

        let along = east * sin_strike + north * cos_strike;
        let cross = east * cos_strike - north * sin_strike;
        let down = cross * cos_dip + depth * sin_dip;
        let normal = depth * cos_dip - cross * sin_dip;
        let beyond_end = (along.abs() - self.length_km / 2.0).max(0.0);
        let beyond_edge = (down.abs() - self.width_km / 2.0).max(0.0);
        beyond_end.hypot(beyond_edge).hypot(normal)
    }

    /// Returns patches in row-major order with down-dip rows outermost.
    ///
    /// Patch identity is stable for a given `(along_count, down_count)` pair so
    /// a rupture-progress frame can reference the same patch across revisions.
    pub fn discretize(
        &self,
        along_count: u32,
        down_count: u32,
    ) -> Result<Vec<FaultPatch>, ProductError> {
        if along_count == 0 || down_count == 0 {
            return Err(ProductError::invalid("patch counts", "must be positive"));
        }
        let along_step = self.length_km / f64::from(along_count);
        let down_step = self.width_km / f64::from(down_count);
        let hypo_along = self.hypocenter_along_km();
        let hypo_down = self.hypocenter_down_km();

        let mut patches = Vec::with_capacity((along_count as usize) * (down_count as usize));
        for down_index in 0..down_count {
            let down_km = -self.width_km / 2.0 + (f64::from(down_index) + 0.5) * down_step;
            for along_index in 0..along_count {
                let along_km = -self.length_km / 2.0 + (f64::from(along_index) + 0.5) * along_step;
                let plane_distance = (along_km - hypo_along).hypot(down_km - hypo_down);
                patches.push(FaultPatch {
                    patch_id: format!("p{down_index:03}-{along_index:03}"),
                    along_index,
                    down_index,
                    along_strike_km: along_km,
                    down_dip_km: down_km,
                    center: self.plane_point(along_km, down_km)?,
                    rupture_onset_s: plane_distance / self.rupture_velocity_km_s,
                });
            }
        }
        Ok(patches)
    }
}

/// Classifies patches as ruptured or not at `elapsed_s`.
///
/// This model carries no onset uncertainty, so it never returns
/// [`PatchState::Uncertain`]; that variant exists for an inferred model that
/// does.
#[must_use]
pub fn patch_states(patches: &[FaultPatch], elapsed_s: f64) -> Vec<PatchState> {
    patches
        .iter()
        .map(|patch| {
            if patch.rupture_onset_s <= elapsed_s {
                PatchState::Ruptured
            } else {
                PatchState::Unruptured
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fault() -> RectangularFault {
        RectangularFault::new(
            GeoPoint::new(35.77, -117.60, 8.0).unwrap(),
            320.0,
            85.0,
            40.0,
            12.0,
            0.30,
            0.55,
            2.8,
        )
        .unwrap()
    }

    #[test]
    fn shortest_distance_uses_the_dipping_face_and_its_bounded_edges() {
        let center = GeoPoint::new(35.0, -117.0, 10.0).unwrap();
        let fault = RectangularFault::new(center, 0.0, 30.0, 40.0, 12.0, 0.1, 0.8, 2.8).unwrap();
        let surface = |east, north| offset_to_geopoint(&center, east, north, 0.0).unwrap();
        let distance = |east, north| fault.distance_to_surface_km(&surface(east, north));
        // North-striking, east-dipping. The normal under the middle lands
        // inside the face. Beyond the end, it also has a 5 km strike offset.
        let normal = 10.0 * 30_f64.to_radians().cos();
        assert!((distance(0.0, 0.0) - normal).abs() < 1e-8);
        assert!((distance(0.0, 25.0) - normal.hypot(5.0)).abs() < 1e-8);
        // Up-dip edge is 7 km deep, 6*cos(30°) km west of the centre.
        let offset_from_edge = 10.0 - 6.0 * 30_f64.to_radians().cos();
        assert!((distance(-10.0, 0.0) - offset_from_edge.hypot(7.0)).abs() < 1e-8);
        for corner in fault.corners().unwrap() {
            assert!(fault.distance_to_surface_km(&corner) < 1e-8);
        }
    }

    #[test]
    fn rotating_a_vertical_rupture_rotates_the_distance_field() {
        let center = GeoPoint::new(46.3, -122.1, 10.0).unwrap();
        let make = |strike| {
            RectangularFault::new(center, strike, 90.0, 40.0, 12.0, 0.5, 0.5, 3.0).unwrap()
        };
        let north = offset_to_geopoint(&center, 0.0, 30.0, 0.0).unwrap();
        let east = offset_to_geopoint(&center, 30.0, 0.0, 0.0).unwrap();
        let end_distance = 10_f64.hypot(4.0);
        let side_distance = 30_f64.hypot(4.0);
        for (strike, end, side) in [(0.0, north, east), (90.0, east, north)] {
            let rupture = make(strike);
            assert!((rupture.distance_to_surface_km(&end) - end_distance).abs() < 1e-8);
            assert!((rupture.distance_to_surface_km(&side) - side_distance).abs() < 1e-8);
        }
    }

    #[test]
    fn patch_identity_is_stable_and_unique() {
        let patches = fault().discretize(20, 6).unwrap();
        assert_eq!(patches.len(), 120);
        assert_eq!(patches[0].patch_id, "p000-000");
        assert_eq!(patches[119].patch_id, "p005-019");
        let mut ids: Vec<&str> = patches.iter().map(|p| p.patch_id.as_str()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 120);
    }

    #[test]
    fn onset_equals_plane_distance_over_velocity() {
        let fault = fault();
        for patch in fault.discretize(5, 3).unwrap() {
            let expected = (patch.along_strike_km - fault.hypocenter_along_km())
                .hypot(patch.down_dip_km - fault.hypocenter_down_km())
                / fault.rupture_velocity_km_s();
            assert!((patch.rupture_onset_s - expected).abs() < 1e-12);
        }
    }

    #[test]
    fn a_vertical_fault_dips_straight_down() {
        let fault = RectangularFault::new(
            GeoPoint::new(35.0, -117.0, 10.0).unwrap(),
            0.0,
            90.0,
            10.0,
            4.0,
            0.5,
            0.5,
            3.0,
        )
        .unwrap();
        let deeper = fault.plane_point(0.0, 2.0).unwrap();
        assert!((deeper.depth_km() - 12.0).abs() < 1e-9);
        assert!((deeper.latitude_deg() - 35.0).abs() < 1e-9);
    }

    #[test]
    fn patch_states_partition_by_onset() {
        let patches = fault().discretize(20, 6).unwrap();
        let states = patch_states(&patches, 4.0);
        assert_eq!(states.len(), patches.len());
        for (patch, state) in patches.iter().zip(states.iter()) {
            let expected = if patch.rupture_onset_s <= 4.0 {
                PatchState::Ruptured
            } else {
                PatchState::Unruptured
            };
            assert_eq!(*state, expected);
        }
    }

    #[test]
    fn rupture_is_partial_at_an_intermediate_time() {
        let patches = fault().discretize(20, 6).unwrap();
        let states = patch_states(&patches, 7.5);
        assert!(states.contains(&PatchState::Ruptured));
        assert!(states.contains(&PatchState::Unruptured));
    }

    #[test]
    fn invalid_geometry_is_rejected() {
        let center = GeoPoint::new(35.0, -117.0, 5.0).unwrap();
        assert!(RectangularFault::new(center, 0.0, 90.0, 0.0, 4.0, 0.5, 0.5, 3.0).is_err());
        assert!(RectangularFault::new(center, 0.0, 91.0, 10.0, 4.0, 0.5, 0.5, 3.0).is_err());
        assert!(RectangularFault::new(center, 0.0, 90.0, 10.0, 4.0, 1.5, 0.5, 3.0).is_err());
        assert!(RectangularFault::new(center, 0.0, 90.0, 10.0, 4.0, 0.5, 0.5, 0.0).is_err());
    }

    #[test]
    fn a_patch_above_the_free_surface_is_rejected() {
        let shallow = RectangularFault::new(
            GeoPoint::new(35.0, -117.0, 1.0).unwrap(),
            0.0,
            90.0,
            10.0,
            10.0,
            0.5,
            0.5,
            3.0,
        )
        .unwrap();
        assert!(shallow.discretize(2, 2).is_err());
    }

    #[test]
    fn zero_patch_counts_are_rejected() {
        assert!(fault().discretize(0, 6).is_err());
        assert!(fault().discretize(20, 0).is_err());
    }
}
