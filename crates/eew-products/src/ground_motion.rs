//! Station observations and ground-motion grid products.
//!
//! There is deliberately no untagged ground-motion field. Every grid names the
//! [`ProductKind`] that produced it, because a source prediction, a field
//! derived only from observations, and a posterior that combines them carry
//! different evidence and must never be confused on a map.

use serde::{Deserialize, Serialize};

use crate::{ProductError, geometry::GeoPoint, grid::Grid};

/// What produced a ground-motion or intensity grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductKind {
    /// Predicted from a source estimate, with no observations involved.
    SourcePrediction,
    /// Derived from observed shaking without requiring a source estimate.
    DirectObservedNowcast,
    /// A source prior updated with station residuals.
    ObservationUpdated,
    /// An explicitly registered combination of other products.
    Fused,
    /// A later post-event product used for review, never for the alert record.
    FinalizedReference,
}

impl ProductKind {
    /// Stable label used in serialized products.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::SourcePrediction => "source_prediction",
            Self::DirectObservedNowcast => "direct_observed_nowcast",
            Self::ObservationUpdated => "observation_updated",
            Self::Fused => "fused",
            Self::FinalizedReference => "finalized_reference",
        }
    }

    /// Whether this kind depends on a source estimate.
    #[must_use]
    pub const fn requires_source_revision(&self) -> bool {
        matches!(self, Self::SourcePrediction | Self::ObservationUpdated)
    }

    /// Whether this kind may be presented in a live alert view.
    ///
    /// A finalized reference is a review product; substituting it into the
    /// original record would rewrite what the system actually knew at the time.
    #[must_use]
    pub const fn is_review_only(&self) -> bool {
        matches!(self, Self::FinalizedReference)
    }
}

/// Whether processing was causal or used a finalized acausal path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Causality {
    /// Only past samples contributed.
    Causal,
    /// Future samples contributed; valid only for finalized products.
    FinalizedAcausal,
}

/// One station ground-motion observation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StationObservation {
    /// Stable observation identity.
    pub observation_id: String,
    /// Station identity.
    pub station_id: String,
    /// Station location.
    pub location: GeoPoint,
    /// Physical measure, for example `PGA`.
    pub measure: String,
    /// Units of the measure.
    pub units: String,
    /// Component definition the value refers to.
    pub component: String,
    /// Observed value.
    pub value: f64,
    /// One-sigma uncertainty in natural log space.
    pub sigma_ln: f64,
    /// Causal or finalized processing.
    pub causality: Causality,
    /// Age of the data behind this observation.
    pub data_age_s: f64,
    /// Whether the record clipped.
    pub clipped: bool,
    /// Quality state.
    pub quality: String,
}

impl StationObservation {
    /// Validates the value and uncertainty.
    pub fn validate(&self) -> Result<(), ProductError> {
        if !self.value.is_finite() || self.value <= 0.0 {
            return Err(ProductError::invalid(
                "observation value",
                "must be positive and finite",
            ));
        }
        if !self.sigma_ln.is_finite() || self.sigma_ln < 0.0 {
            return Err(ProductError::invalid(
                "observation sigma",
                "must be non-negative and finite",
            ));
        }
        if !self.data_age_s.is_finite() || self.data_age_s < 0.0 {
            return Err(ProductError::invalid(
                "observation data age",
                "must be non-negative and finite",
            ));
        }
        Ok(())
    }
}

/// A per-cell quality state.
///
/// A missing or unsupported cell is not low intensity, so absence has its own
/// representation rather than being encoded as a small number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellQuality {
    /// A value is present and supported.
    Ok,
    /// No value is available for this cell.
    Missing,
    /// The cell lies outside the model's supported region.
    Unsupported,
}

/// A ground-motion grid with full provenance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundMotionGrid {
    /// Schema identity carried with the product.
    pub schema_version: String,
    /// Stable product identity.
    pub product_id: String,
    /// What produced this grid.
    pub product_kind: ProductKind,
    /// Physical measure.
    pub measure: String,
    /// Units of the measure.
    pub units: String,
    /// Source revision, required for source-dependent kinds.
    pub source_revision_id: Option<String>,
    /// Grid identity and layout.
    pub grid: Grid,
    /// Central value per cell.
    pub values: Vec<f64>,
    /// One-sigma uncertainty per cell in natural log space.
    pub sigma_ln: Vec<f64>,
    /// Contributing observation count per cell.
    pub support_count: Vec<u32>,
    /// Distance to the nearest contributing observation per cell.
    pub nearest_observation_km: Vec<Option<f64>>,
    /// Data age per cell.
    pub data_age_s: Vec<f64>,
    /// Whether each cell is extrapolated beyond observational support.
    pub extrapolated: Vec<bool>,
    /// Per-cell quality state.
    pub quality: Vec<CellQuality>,
    /// Model identity.
    pub model_id: String,
    /// Qualification state of the model that produced this grid.
    pub qualification: String,
    /// Time after which this product must not be displayed as current.
    pub expiry_time_s: Option<f64>,
}

impl GroundMotionGrid {
    /// Schema identity emitted by this crate.
    pub const SCHEMA: &'static str = "eew.product.ground-motion-grid/1";

    /// Validates array lengths and the source-revision requirement.
    pub fn validate(&self) -> Result<(), ProductError> {
        self.grid.require_cell_length(self.values.len(), "values")?;
        self.grid
            .require_cell_length(self.sigma_ln.len(), "sigma_ln")?;
        self.grid
            .require_cell_length(self.support_count.len(), "support_count")?;
        self.grid
            .require_cell_length(self.nearest_observation_km.len(), "nearest_observation_km")?;
        self.grid
            .require_cell_length(self.data_age_s.len(), "data_age_s")?;
        self.grid
            .require_cell_length(self.extrapolated.len(), "extrapolated")?;
        self.grid
            .require_cell_length(self.quality.len(), "quality")?;

        if self.product_kind.requires_source_revision() && self.source_revision_id.is_none() {
            return Err(ProductError::MissingSourceRevision {
                kind: self.product_kind.label(),
            });
        }

        for (index, value) in self.values.iter().enumerate() {
            if self.quality[index] == CellQuality::Ok && !value.is_finite() {
                return Err(ProductError::invalid(
                    "grid value",
                    "must be finite wherever quality is ok",
                ));
            }
        }
        Ok(())
    }

    /// Cells with a usable value.
    #[must_use]
    pub fn supported_cell_count(&self) -> usize {
        self.quality
            .iter()
            .filter(|quality| **quality == CellQuality::Ok)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Grid {
        Grid::new("g", 35.0, 36.0, -118.0, -117.0, 2, 2).unwrap()
    }

    fn product(kind: ProductKind, revision: Option<&str>) -> GroundMotionGrid {
        GroundMotionGrid {
            schema_version: GroundMotionGrid::SCHEMA.to_owned(),
            product_id: "p".to_owned(),
            product_kind: kind,
            measure: "PGA".to_owned(),
            units: "cm/s^2".to_owned(),
            source_revision_id: revision.map(str::to_owned),
            grid: grid(),
            values: vec![1.0, 2.0, 3.0, 4.0],
            sigma_ln: vec![0.5; 4],
            support_count: vec![0; 4],
            nearest_observation_km: vec![None; 4],
            data_age_s: vec![1.0; 4],
            extrapolated: vec![false; 4],
            quality: vec![CellQuality::Ok; 4],
            model_id: "m".to_owned(),
            qualification: "development_unqualified".to_owned(),
            expiry_time_s: None,
        }
    }

    #[test]
    fn product_kind_labels_are_distinct_and_stable() {
        let kinds = [
            ProductKind::SourcePrediction,
            ProductKind::DirectObservedNowcast,
            ProductKind::ObservationUpdated,
            ProductKind::Fused,
            ProductKind::FinalizedReference,
        ];
        let mut labels: Vec<&str> = kinds.iter().map(ProductKind::label).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), 5);
    }

    #[test]
    fn source_dependent_kinds_require_a_revision() {
        assert!(
            product(ProductKind::SourcePrediction, None)
                .validate()
                .is_err()
        );
        assert!(
            product(ProductKind::ObservationUpdated, None)
                .validate()
                .is_err()
        );
        assert!(
            product(ProductKind::SourcePrediction, Some("r"))
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn a_nowcast_needs_no_source_revision() {
        assert!(
            product(ProductKind::DirectObservedNowcast, None)
                .validate()
                .is_ok()
        );
        assert!(!ProductKind::DirectObservedNowcast.requires_source_revision());
    }

    #[test]
    fn a_finalized_reference_is_review_only() {
        assert!(ProductKind::FinalizedReference.is_review_only());
        assert!(!ProductKind::SourcePrediction.is_review_only());
    }

    #[test]
    fn a_wrong_length_array_is_rejected() {
        let mut grid = product(ProductKind::DirectObservedNowcast, None);
        grid.sigma_ln.pop();
        assert!(grid.validate().is_err());
    }

    #[test]
    fn missing_cells_are_distinguishable_from_low_values() {
        let mut grid = product(ProductKind::DirectObservedNowcast, None);
        grid.quality[0] = CellQuality::Missing;
        grid.values[0] = f64::NAN;
        assert!(grid.validate().is_ok());
        assert_eq!(grid.supported_cell_count(), 3);
    }

    #[test]
    fn a_non_finite_value_in_a_supported_cell_is_rejected() {
        let mut grid = product(ProductKind::DirectObservedNowcast, None);
        grid.values[0] = f64::NAN;
        assert!(grid.validate().is_err());
    }

    #[test]
    fn observations_reject_impossible_values() {
        let mut observation = StationObservation {
            observation_id: "o".to_owned(),
            station_id: "S".to_owned(),
            location: GeoPoint::new(35.0, -117.0, 0.0).unwrap(),
            measure: "PGA".to_owned(),
            units: "cm/s^2".to_owned(),
            component: "geometric_mean_horizontal".to_owned(),
            value: 10.0,
            sigma_ln: 0.3,
            causality: Causality::Causal,
            data_age_s: 1.0,
            clipped: false,
            quality: "ok".to_owned(),
        };
        assert!(observation.validate().is_ok());
        observation.value = 0.0;
        assert!(observation.validate().is_err());
        observation.value = 10.0;
        observation.sigma_ln = -1.0;
        assert!(observation.validate().is_err());
    }

    #[test]
    fn product_kind_round_trips_through_json() {
        let text = serde_json::to_string(&ProductKind::ObservationUpdated).unwrap();
        assert_eq!(text, "\"observation_updated\"");
        let parsed: ProductKind = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, ProductKind::ObservationUpdated);
    }
}
