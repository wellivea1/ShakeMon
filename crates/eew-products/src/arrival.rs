//! P- and S-arrival time fields.
//!
//! The authoritative product is an arrival-time field, never a drawn circle. A
//! client may animate the intersection of a replay clock with this field, but
//! that animation is rendering: it produces no new scientific revision.
//!
//! For a finite fault the first arrival at a site is the minimum over rupture
//! patches of the patch onset plus the phase travel time from that patch. This
//! lets a wavefront expand from a growing rupture rather than remaining
//! concentric about the hypocentre forever.

use serde::{Deserialize, Serialize};

use crate::{
    ProductError,
    geometry::{GeoPoint, great_circle_km, slant_distance_km},
    grid::Grid,
    rupture::FaultPatch,
};

/// Seismic phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Compressional first arrival.
    P,
    /// Shear arrival.
    S,
}

impl Phase {
    /// Stable label used in serialized products.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::P => "P",
            Self::S => "S",
        }
    }
}

/// A constant-velocity regional reference model with declared uncertainty.
///
/// This is deliberately the simplest defensible model. It pins units, ordering,
/// and uncertainty plumbing; it does not represent regional structure.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VelocityModel {
    /// Stable model identity.
    pub model_id: String,
    p_velocity_km_s: f64,
    s_velocity_km_s: f64,
    fractional_uncertainty: f64,
}

impl VelocityModel {
    /// Builds a model, rejecting non-physical velocities.
    pub fn new(
        model_id: impl Into<String>,
        p_velocity_km_s: f64,
        s_velocity_km_s: f64,
        fractional_uncertainty: f64,
    ) -> Result<Self, ProductError> {
        if !(p_velocity_km_s.is_finite() && p_velocity_km_s > 0.0)
            || !(s_velocity_km_s.is_finite() && s_velocity_km_s > 0.0)
        {
            return Err(ProductError::invalid(
                "phase velocities",
                "must be positive and finite",
            ));
        }
        if s_velocity_km_s >= p_velocity_km_s {
            return Err(ProductError::invalid(
                "S velocity",
                "must be lower than the P velocity",
            ));
        }
        if !fractional_uncertainty.is_finite() || !(0.0..1.0).contains(&fractional_uncertainty) {
            return Err(ProductError::invalid(
                "fractional uncertainty",
                "must lie in [0, 1)",
            ));
        }
        Ok(Self {
            model_id: model_id.into(),
            p_velocity_km_s,
            s_velocity_km_s,
            fractional_uncertainty,
        })
    }

    /// Nominal velocity for a phase in km/s.
    #[must_use]
    pub const fn velocity(&self, phase: Phase) -> f64 {
        match phase {
            Phase::P => self.p_velocity_km_s,
            Phase::S => self.s_velocity_km_s,
        }
    }

    /// Declared fractional velocity uncertainty.
    #[must_use]
    pub const fn fractional_uncertainty(&self) -> f64 {
        self.fractional_uncertainty
    }

    /// Nominal constant-velocity duration shared by source fitting and arrivals.
    /// This reference calculation does not represent regional crustal structure.
    #[must_use]
    pub fn travel_time_s(&self, phase: Phase, source: &GeoPoint, receiver: &GeoPoint) -> f64 {
        self.travel_time_for_surface_arc_s(
            phase,
            great_circle_km(source, receiver),
            receiver.depth_km() - source.depth_km(),
        )
    }

    /// Nominal duration given a known great-circle arc and a signed depth difference in km.
    #[must_use]
    pub fn travel_time_for_surface_arc_s(
        &self,
        phase: Phase,
        surface_arc_km: f64,
        depth_difference_km: f64,
    ) -> f64 {
        surface_arc_km.hypot(depth_difference_km) / self.velocity(phase)
    }

    /// Conditional fast/nominal/slow arrivals at one receiver. These model
    /// sensitivity values exclude source, receiver and clock uncertainty.
    #[must_use]
    pub fn point_arrivals_s(
        &self,
        phase: Phase,
        origin_time_s: f64,
        source: &GeoPoint,
        receiver: &GeoPoint,
    ) -> [f64; 3] {
        let distance = slant_distance_km(source, receiver);
        let velocity = self.velocity(phase);
        [
            origin_time_s + distance / (velocity * (1.0 + self.fractional_uncertainty)),
            origin_time_s + self.travel_time_s(phase, source, receiver),
            origin_time_s + distance / (velocity * (1.0 - self.fractional_uncertainty)),
        ]
    }
}

/// An arrival-time field with earliest, nominal, and latest surfaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArrivalField {
    /// Schema identity carried with the product.
    pub schema_version: String,
    /// Stable product identity.
    pub product_id: String,
    /// The source revision this field was computed from.
    pub source_revision_id: String,
    /// Phase.
    pub phase: Phase,
    /// Source representation label.
    pub source_representation: String,
    /// Velocity model identity.
    pub velocity_model_id: String,
    /// Grid identity and layout.
    pub grid: Grid,
    /// Earliest plausible arrival per cell.
    pub earliest_s: Vec<f64>,
    /// Nominal arrival per cell.
    pub nominal_s: Vec<f64>,
    /// Latest plausible arrival per cell.
    pub latest_s: Vec<f64>,
    /// Controlling patch per cell, absent for a point source.
    pub controlling_patch_id: Vec<Option<String>>,
    /// Cells outside the supported region.
    pub extrapolated: Vec<bool>,
    /// Evidence class of the computation.
    pub evidence_class: String,
}

impl ArrivalField {
    /// Schema identity emitted by this crate.
    pub const SCHEMA: &'static str = "eew.product.arrival-field/1";

    /// Validates array lengths and the ordering of the three surfaces.
    pub fn validate(&self) -> Result<(), ProductError> {
        self.grid
            .require_cell_length(self.earliest_s.len(), "earliest_s")?;
        self.grid
            .require_cell_length(self.nominal_s.len(), "nominal_s")?;
        self.grid
            .require_cell_length(self.latest_s.len(), "latest_s")?;
        self.grid
            .require_cell_length(self.controlling_patch_id.len(), "controlling_patch_id")?;
        self.grid
            .require_cell_length(self.extrapolated.len(), "extrapolated")?;

        for index in 0..self.nominal_s.len() {
            let (early, nominal, late) = (
                self.earliest_s[index],
                self.nominal_s[index],
                self.latest_s[index],
            );
            if !(early.is_finite() && nominal.is_finite() && late.is_finite()) {
                return Err(ProductError::invalid(
                    "arrival surfaces",
                    "must contain only finite times",
                ));
            }
            if !(early <= nominal && nominal <= late) {
                return Err(ProductError::invalid(
                    "arrival surfaces",
                    "must satisfy earliest <= nominal <= latest in every cell",
                ));
            }
        }
        Ok(())
    }

    /// Whether the phase has already arrived at a cell by `now_s`.
    ///
    /// Returning a state rather than a signed countdown keeps a client from
    /// rendering a negative time remaining.
    pub fn has_arrived(&self, index: usize, now_s: f64) -> Result<bool, ProductError> {
        self.nominal_s
            .get(index)
            .map(|arrival| *arrival <= now_s)
            .ok_or_else(|| ProductError::invalid("cell index", "is out of range"))
    }

    /// Seconds until nominal arrival, or `None` once it has arrived.
    pub fn seconds_until(&self, index: usize, now_s: f64) -> Result<Option<f64>, ProductError> {
        let arrival = *self
            .nominal_s
            .get(index)
            .ok_or_else(|| ProductError::invalid("cell index", "is out of range"))?;
        Ok((arrival > now_s).then_some(arrival - now_s))
    }
}

/// Parameters shared by every arrival-field computation.
///
/// These travel together because they describe one product request. Passing
/// them individually pushed both constructors past the argument limit and made
/// call sites easy to transpose.
pub struct ArrivalFieldRequest<'a> {
    /// Stable product identity.
    pub product_id: String,
    /// The source revision this field is computed from.
    pub source_revision_id: String,
    /// Phase to compute.
    pub phase: Phase,
    /// Origin time the field is referenced to.
    pub origin_time_s: f64,
    /// Velocity model.
    pub model: &'a VelocityModel,
    /// Grid to evaluate over.
    pub grid: &'a Grid,
    /// Evidence class of the computation.
    pub evidence_class: String,
}

impl ArrivalFieldRequest<'_> {
    /// Nominal, fast, and slow velocities implied by the model uncertainty.
    fn velocities(&self) -> (f64, f64, f64) {
        let nominal = self.model.velocity(self.phase);
        let spread = self.model.fractional_uncertainty();
        (nominal, nominal * (1.0 + spread), nominal * (1.0 - spread))
    }

    fn into_field(
        self,
        representation: &str,
        earliest_s: Vec<f64>,
        nominal_s: Vec<f64>,
        latest_s: Vec<f64>,
        controlling_patch_id: Vec<Option<String>>,
    ) -> Result<ArrivalField, ProductError> {
        let cells = nominal_s.len();
        let field = ArrivalField {
            schema_version: ArrivalField::SCHEMA.to_owned(),
            product_id: self.product_id,
            source_revision_id: self.source_revision_id,
            phase: self.phase,
            source_representation: representation.to_owned(),
            velocity_model_id: self.model.model_id.clone(),
            grid: self.grid.clone(),
            earliest_s,
            nominal_s,
            latest_s,
            controlling_patch_id,
            extrapolated: vec![false; cells],
            evidence_class: self.evidence_class,
        };
        field.validate()?;
        Ok(field)
    }
}

/// Computes an arrival field for a point source under a constant velocity.
pub fn point_source_arrival_field(
    request: ArrivalFieldRequest<'_>,
    hypocenter: &GeoPoint,
) -> Result<ArrivalField, ProductError> {
    let centers = request.grid.cell_centers()?;

    let mut earliest = Vec::with_capacity(centers.len());
    let mut nominal = Vec::with_capacity(centers.len());
    let mut latest = Vec::with_capacity(centers.len());

    for site in &centers {
        let [early, middle, late] =
            request
                .model
                .point_arrivals_s(request.phase, request.origin_time_s, hypocenter, site);
        earliest.push(early);
        nominal.push(middle);
        latest.push(late);
    }

    let controlling = vec![None; centers.len()];
    request.into_field("point_source", earliest, nominal, latest, controlling)
}

/// Computes an arrival field for a finite fault, minimizing over patches.
///
/// The controlling patch is recorded per cell so a client can make the
/// responsible source element inspectable instead of presenting an unexplained
/// noncircular front.
pub fn finite_fault_arrival_field(
    request: ArrivalFieldRequest<'_>,
    patches: &[FaultPatch],
) -> Result<ArrivalField, ProductError> {
    let Some(first) = patches.first() else {
        return Err(ProductError::invalid(
            "finite-fault arrival field",
            "requires at least one patch",
        ));
    };

    let (nominal_velocity, fast, slow) = request.velocities();
    let centers = request.grid.cell_centers()?;

    let mut earliest = Vec::with_capacity(centers.len());
    let mut nominal = Vec::with_capacity(centers.len());
    let mut latest = Vec::with_capacity(centers.len());
    let mut controlling = Vec::with_capacity(centers.len());

    for site in &centers {
        let mut best_nominal = f64::INFINITY;
        let mut best_patch = first.patch_id.clone();
        let mut best_earliest = f64::INFINITY;
        let mut best_latest = f64::INFINITY;

        for patch in patches {
            let distance = slant_distance_km(&patch.center, site);
            let candidate = patch.rupture_onset_s + distance / nominal_velocity;
            if candidate < best_nominal {
                best_nominal = candidate;
                best_patch.clone_from(&patch.patch_id);
            }
            best_earliest = best_earliest.min(patch.rupture_onset_s + distance / fast);
            best_latest = best_latest.min(patch.rupture_onset_s + distance / slow);
        }

        earliest.push(request.origin_time_s + best_earliest);
        nominal.push(request.origin_time_s + best_nominal);
        latest.push(request.origin_time_s + best_latest);
        controlling.push(Some(best_patch));
    }

    request.into_field(
        "rectangular_finite_fault",
        earliest,
        nominal,
        latest,
        controlling,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rupture::RectangularFault;

    fn grid() -> Grid {
        Grid::new("small", 35.4, 36.1, -118.0, -117.2, 6, 6).unwrap()
    }

    fn model() -> VelocityModel {
        VelocityModel::new("test-model", 6.1, 3.55, 0.06).unwrap()
    }

    fn hypocenter() -> GeoPoint {
        GeoPoint::new(35.77, -117.60, 8.0).unwrap()
    }

    fn fault() -> RectangularFault {
        RectangularFault::new(hypocenter(), 320.0, 85.0, 40.0, 12.0, 0.3, 0.55, 2.8).unwrap()
    }

    fn request<'a>(
        phase: Phase,
        model: &'a VelocityModel,
        grid: &'a Grid,
    ) -> ArrivalFieldRequest<'a> {
        ArrivalFieldRequest {
            product_id: "p".to_owned(),
            source_revision_id: "r".to_owned(),
            phase,
            origin_time_s: 0.0,
            model,
            grid,
            evidence_class: "synthetic_reference".to_owned(),
        }
    }

    fn point_field(phase: Phase) -> ArrivalField {
        let model = model();
        let grid = grid();
        point_source_arrival_field(request(phase, &model, &grid), &hypocenter()).unwrap()
    }

    #[test]
    fn point_source_matches_distance_over_velocity() {
        let field = point_field(Phase::P);
        for (index, site) in grid().cell_centers().unwrap().iter().enumerate() {
            let distance = slant_distance_km(&hypocenter(), site);
            assert!((field.nominal_s[index] - distance / 6.1).abs() < 1e-12);
        }
    }

    #[test]
    fn uncertainty_brackets_the_nominal_surface() {
        let field = point_field(Phase::S);
        field.validate().unwrap();
    }

    #[test]
    fn s_always_arrives_after_p() {
        let p = point_field(Phase::P);
        let s = point_field(Phase::S);
        for index in 0..p.nominal_s.len() {
            assert!(s.nominal_s[index] > p.nominal_s[index]);
        }
    }

    #[test]
    fn finite_fault_minimizes_over_patches() {
        let patches = fault().discretize(10, 3).unwrap();
        let model = model();
        let grid = grid();
        let field = finite_fault_arrival_field(request(Phase::P, &model, &grid), &patches).unwrap();
        for (index, site) in grid.cell_centers().unwrap().iter().enumerate() {
            let expected = patches
                .iter()
                .map(|patch| patch.rupture_onset_s + slant_distance_km(&patch.center, site) / 6.1)
                .fold(f64::INFINITY, f64::min);
            assert!((field.nominal_s[index] - expected).abs() < 1e-9);
        }
    }

    #[test]
    fn controlling_patch_varies_across_a_long_rupture() {
        let patches = fault().discretize(10, 3).unwrap();
        let model = model();
        let grid = grid();
        let field = finite_fault_arrival_field(request(Phase::P, &model, &grid), &patches).unwrap();
        let mut seen: Vec<&str> = field
            .controlling_patch_id
            .iter()
            .filter_map(|value| value.as_deref())
            .collect();
        seen.sort_unstable();
        seen.dedup();
        assert!(seen.len() > 1);
    }

    #[test]
    fn empty_patch_list_is_rejected() {
        let model = model();
        let grid = grid();
        assert!(finite_fault_arrival_field(request(Phase::P, &model, &grid), &[]).is_err());
    }

    #[test]
    fn arrival_state_never_reports_a_negative_countdown() {
        let field = point_field(Phase::P);
        let arrival = field.nominal_s[0];
        assert!(field.has_arrived(0, arrival + 1.0).unwrap());
        assert_eq!(field.seconds_until(0, arrival + 1.0).unwrap(), None);
        let remaining = field.seconds_until(0, arrival - 2.0).unwrap();
        assert!(remaining.is_some_and(|value| value > 0.0));
    }

    #[test]
    fn out_of_range_cell_queries_are_rejected() {
        let field = point_field(Phase::P);
        assert!(field.has_arrived(9999, 0.0).is_err());
        assert!(field.seconds_until(9999, 0.0).is_err());
    }

    #[test]
    fn validation_rejects_unordered_surfaces() {
        let mut field = point_field(Phase::P);
        field.earliest_s[0] = field.latest_s[0] + 1.0;
        assert!(field.validate().is_err());
    }

    #[test]
    fn validation_rejects_a_wrong_length_array() {
        let mut field = point_field(Phase::P);
        field.nominal_s.pop();
        assert!(field.validate().is_err());
    }

    #[test]
    fn velocity_model_validation() {
        assert!(VelocityModel::new("bad", 3.0, 6.0, 0.05).is_err());
        assert!(VelocityModel::new("bad", 0.0, -1.0, 0.05).is_err());
        assert!(VelocityModel::new("bad", 6.1, 3.55, 1.0).is_err());
    }
}
