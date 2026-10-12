//! Source revisions and event hypotheses.
//!
//! Two contract rules that the offline reference enforces at run time are
//! enforced here by construction instead:
//!
//! * a magnitude state of "unavailable" cannot carry a magnitude value, because
//!   [`MagnitudeEstimate::Unavailable`] has no value field;
//! * a finite-fault revision cannot exist without geometry, because the
//!   geometry lives inside the [`SourceGeometry`] variant that names it.
//!
//! A revision is an immutable statement about what the system believed at one
//! time. Revisions supersede one another explicitly; a client may animate a
//! transition between them but must never present that animation as physics.

use serde::{Deserialize, Serialize};

use crate::{ProductError, geometry::GeoPoint, rupture::RectangularFault};

/// The magnitude of a source, with its availability encoded in the type.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MagnitudeEstimate {
    /// No magnitude is available. This is not the same as zero.
    Unavailable,
    /// The true magnitude is at least this value; it may still grow.
    LowerBound {
        /// Magnitude value.
        value: f64,
        /// Named magnitude scale.
        scale: String,
        /// One-sigma uncertainty where known.
        uncertainty: Option<f64>,
    },
    /// A working estimate produced by an uncalibrated method.
    ProvisionalUncalibrated {
        /// Magnitude value.
        value: f64,
        /// Named magnitude scale.
        scale: String,
        /// One-sigma uncertainty where known.
        uncertainty: Option<f64>,
    },
    /// An estimate from a method calibrated against reviewed data.
    Calibrated {
        /// Magnitude value.
        value: f64,
        /// Named magnitude scale.
        scale: String,
        /// One-sigma uncertainty where known.
        uncertainty: Option<f64>,
    },
}

impl MagnitudeEstimate {
    /// Rejects fabricated numerical states while permitting negative local
    /// magnitudes and explicitly unknown uncertainty.
    pub fn validate(&self) -> Result<(), ProductError> {
        match self {
            Self::Unavailable => Ok(()),
            Self::LowerBound {
                value,
                scale,
                uncertainty,
            }
            | Self::ProvisionalUncalibrated {
                value,
                scale,
                uncertainty,
            }
            | Self::Calibrated {
                value,
                scale,
                uncertainty,
            } => {
                if !value.is_finite()
                    || scale.trim().is_empty()
                    || uncertainty.is_some_and(|v| !v.is_finite() || v < 0.0)
                {
                    Err(ProductError::invalid(
                        "magnitude",
                        "requires a finite value, named scale and nonnegative finite or unknown uncertainty",
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }
    /// The magnitude value, if any is available.
    #[must_use]
    pub const fn value(&self) -> Option<f64> {
        match self {
            Self::Unavailable => None,
            Self::LowerBound { value, .. }
            | Self::ProvisionalUncalibrated { value, .. }
            | Self::Calibrated { value, .. } => Some(*value),
        }
    }

    /// The magnitude scale, if a value is available.
    #[must_use]
    pub fn scale(&self) -> Option<&str> {
        match self {
            Self::Unavailable => None,
            Self::LowerBound { scale, .. }
            | Self::ProvisionalUncalibrated { scale, .. }
            | Self::Calibrated { scale, .. } => Some(scale.as_str()),
        }
    }

    /// Whether this estimate came from a calibrated method.
    #[must_use]
    pub const fn is_calibrated(&self) -> bool {
        matches!(self, Self::Calibrated { .. })
    }
}

/// How a source is represented geometrically.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "representation", rename_all = "snake_case")]
pub enum SourceGeometry {
    /// An event is suspected but not yet located.
    UnknownTentative,
    /// A single point.
    PointSource {
        /// Hypocentre.
        hypocenter: GeoPoint,
    },
    /// A line between two endpoints.
    LineSource {
        /// Hypocentre.
        hypocenter: GeoPoint,
        /// The two line endpoints.
        endpoints: [GeoPoint; 2],
    },
    /// One planar rupture surface.
    RectangularFiniteFault {
        /// Hypocentre.
        hypocenter: GeoPoint,
        /// Rupture plane.
        fault: RectangularFault,
    },
    /// Several planar rupture surfaces.
    MultiSegmentFiniteFault {
        /// Hypocentre.
        hypocenter: GeoPoint,
        /// Rupture segments, at least one.
        segments: Vec<RectangularFault>,
    },
    /// A source supplied by an external reviewed authority.
    ExternalReviewedSource {
        /// Hypocentre.
        hypocenter: GeoPoint,
        /// Identity of the providing authority.
        provider: String,
    },
}

impl SourceGeometry {
    /// The hypocentre, absent only for a tentative source.
    #[must_use]
    pub const fn hypocenter(&self) -> Option<&GeoPoint> {
        match self {
            Self::UnknownTentative => None,
            Self::PointSource { hypocenter }
            | Self::LineSource { hypocenter, .. }
            | Self::RectangularFiniteFault { hypocenter, .. }
            | Self::MultiSegmentFiniteFault { hypocenter, .. }
            | Self::ExternalReviewedSource { hypocenter, .. } => Some(hypocenter),
        }
    }

    /// The stable representation label used in serialized products.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::UnknownTentative => "unknown_tentative",
            Self::PointSource { .. } => "point_source",
            Self::LineSource { .. } => "line_source",
            Self::RectangularFiniteFault { .. } => "rectangular_finite_fault",
            Self::MultiSegmentFiniteFault { .. } => "multi_segment_finite_fault",
            Self::ExternalReviewedSource { .. } => "external_reviewed_source",
        }
    }

    /// Whether this representation describes a finite rupture surface.
    #[must_use]
    pub const fn is_finite(&self) -> bool {
        matches!(
            self,
            Self::RectangularFiniteFault { .. } | Self::MultiSegmentFiniteFault { .. }
        )
    }
}

/// Lifecycle of a source revision or hypothesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    /// Still being revised as observations arrive.
    Growing,
    /// Not currently changing, but not final.
    Stable,
    /// Will not be revised further.
    Final,
    /// Withdrawn; it should no longer drive any display.
    Cancelled,
    /// Passed its validity window.
    Expired,
}

impl LifecycleState {
    /// Whether a revision in this state may still drive an animated display.
    #[must_use]
    pub const fn may_drive_display(&self) -> bool {
        matches!(self, Self::Growing | Self::Stable | Self::Final)
    }
}

/// Origin time with an explicit uncertainty interval.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OriginTimeDistribution {
    nominal_s: f64,
    earliest_s: f64,
    latest_s: f64,
}

impl OriginTimeDistribution {
    /// Builds a distribution, requiring the interval to bracket the nominal.
    pub fn new(nominal_s: f64, earliest_s: f64, latest_s: f64) -> Result<Self, ProductError> {
        if ![nominal_s, earliest_s, latest_s]
            .iter()
            .all(|value| value.is_finite())
        {
            return Err(ProductError::invalid("origin time", "must be finite"));
        }
        if !(earliest_s <= nominal_s && nominal_s <= latest_s) {
            return Err(ProductError::invalid(
                "origin time",
                "interval must bracket the nominal value",
            ));
        }
        Ok(Self {
            nominal_s,
            earliest_s,
            latest_s,
        })
    }

    /// Nominal origin time in seconds.
    #[must_use]
    pub const fn nominal_s(&self) -> f64 {
        self.nominal_s
    }

    /// Earliest plausible origin time in seconds.
    #[must_use]
    pub const fn earliest_s(&self) -> f64 {
        self.earliest_s
    }

    /// Latest plausible origin time in seconds.
    #[must_use]
    pub const fn latest_s(&self) -> f64 {
        self.latest_s
    }
}

/// One immutable revision of an event source estimate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceRevision {
    /// Schema identity carried with the product.
    pub schema_version: String,
    /// Stable product identity, shared across revisions of one event.
    pub product_id: String,
    /// Monotonically increasing revision number.
    pub revision: u32,
    /// Geometry and representation.
    pub geometry: SourceGeometry,
    /// When this revision takes effect.
    pub effective_time_s: f64,
    /// When this revision was produced.
    pub generated_time_s: f64,
    /// Origin time and its uncertainty.
    pub origin_time: OriginTimeDistribution,
    /// Horizontal location uncertainty in km.
    pub horizontal_uncertainty_km: f64,
    /// Depth uncertainty in km.
    pub depth_uncertainty_km: f64,
    /// Magnitude state and value.
    pub magnitude: MagnitudeEstimate,
    /// Lifecycle state.
    pub lifecycle: LifecycleState,
    /// Evidence class of the computation that produced this revision.
    pub evidence_class: String,
    /// Revision this one supersedes, if any.
    pub supersedes_revision: Option<u32>,
    /// Time after which this revision must not drive a display.
    pub expiry_time_s: Option<f64>,
    /// Model, coefficient, and configuration hashes.
    pub model_hashes: Vec<(String, String)>,
    /// Observations that contributed to this revision.
    pub input_observation_ids: Vec<String>,
}

impl SourceRevision {
    /// Schema identity emitted by this crate.
    pub const SCHEMA: &'static str = "eew.product.source-revision/1";

    /// Whether the revision may drive an animated display at `now_s`.
    ///
    /// A client must not advance an animation from an expired or cancelled
    /// revision, so this combines lifecycle with the expiry time rather than
    /// leaving the two checks to every call site.
    #[must_use]
    pub fn may_drive_display_at(&self, now_s: f64) -> bool {
        if !self.lifecycle.may_drive_display() {
            return false;
        }
        match self.expiry_time_s {
            Some(expiry) => now_s < expiry,
            None => true,
        }
    }
}

/// A bounded incremental event hypothesis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventHypothesis {
    /// Stable hypothesis identity.
    pub hypothesis_id: String,
    /// When the hypothesis was created.
    pub created_time_s: f64,
    /// Lifecycle state.
    pub lifecycle: LifecycleState,
    /// Source revisions produced under this hypothesis.
    pub revisions: Vec<u32>,
    /// Picks currently assigned.
    pub assigned_pick_ids: Vec<String>,
    /// Why the hypothesis was cancelled, when it was.
    pub cancelled_reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point() -> SourceGeometry {
        SourceGeometry::PointSource {
            hypocenter: GeoPoint::new(35.77, -117.60, 8.0).unwrap(),
        }
    }

    #[test]
    fn unavailable_magnitude_carries_no_value() {
        let magnitude = MagnitudeEstimate::Unavailable;
        assert_eq!(magnitude.value(), None);
        assert_eq!(magnitude.scale(), None);
        assert!(!magnitude.is_calibrated());
    }

    #[test]
    fn a_magnitude_value_always_carries_a_scale() {
        let magnitude = MagnitudeEstimate::LowerBound {
            value: 5.1,
            scale: "synthetic_reference_scale".to_owned(),
            uncertainty: Some(0.4),
        };
        assert_eq!(magnitude.value(), Some(5.1));
        assert!(magnitude.scale().is_some());
        assert!(!magnitude.is_calibrated());
    }

    #[test]
    fn representation_labels_are_stable() {
        assert_eq!(point().label(), "point_source");
        assert_eq!(
            SourceGeometry::UnknownTentative.label(),
            "unknown_tentative"
        );
        assert!(!point().is_finite());
    }

    #[test]
    fn tentative_source_has_no_hypocenter() {
        assert!(SourceGeometry::UnknownTentative.hypocenter().is_none());
        assert!(point().hypocenter().is_some());
    }

    #[test]
    fn origin_interval_must_bracket_the_nominal_value() {
        assert!(OriginTimeDistribution::new(0.0, -0.5, 0.5).is_ok());
        assert!(OriginTimeDistribution::new(0.0, 0.5, 1.0).is_err());
        assert!(OriginTimeDistribution::new(0.0, -0.5, f64::NAN).is_err());
    }

    fn revision(lifecycle: LifecycleState, expiry: Option<f64>) -> SourceRevision {
        SourceRevision {
            schema_version: SourceRevision::SCHEMA.to_owned(),
            product_id: "e1".to_owned(),
            revision: 1,
            geometry: point(),
            effective_time_s: 1.0,
            generated_time_s: 1.1,
            origin_time: OriginTimeDistribution::new(0.0, -0.5, 0.5).unwrap(),
            horizontal_uncertainty_km: 5.0,
            depth_uncertainty_km: 5.0,
            magnitude: MagnitudeEstimate::Unavailable,
            lifecycle,
            evidence_class: "synthetic_reference".to_owned(),
            supersedes_revision: None,
            expiry_time_s: expiry,
            model_hashes: Vec::new(),
            input_observation_ids: Vec::new(),
        }
    }

    #[test]
    fn cancelled_revisions_never_drive_a_display() {
        assert!(!revision(LifecycleState::Cancelled, None).may_drive_display_at(0.0));
        assert!(!revision(LifecycleState::Expired, None).may_drive_display_at(0.0));
    }

    #[test]
    fn expiry_stops_animation_even_while_stable() {
        let stable = revision(LifecycleState::Stable, Some(10.0));
        assert!(stable.may_drive_display_at(9.9));
        assert!(!stable.may_drive_display_at(10.0));
        assert!(!stable.may_drive_display_at(10.1));
    }

    #[test]
    fn a_revision_without_expiry_keeps_driving_a_display() {
        assert!(revision(LifecycleState::Growing, None).may_drive_display_at(1e6));
    }

    #[test]
    fn magnitude_round_trips_through_json() {
        let magnitude = MagnitudeEstimate::Calibrated {
            value: 6.4,
            scale: "Mw".to_owned(),
            uncertainty: None,
        };
        let text = serde_json::to_string(&magnitude).unwrap();
        assert!(text.contains("\"state\":\"calibrated\""));
        let parsed: MagnitudeEstimate = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, magnitude);
    }

    #[test]
    fn geometry_round_trips_through_json() {
        let text = serde_json::to_string(&point()).unwrap();
        assert!(text.contains("\"representation\":\"point_source\""));
        let parsed: SourceGeometry = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, point());
    }
}
