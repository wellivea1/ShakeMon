//! Site-impact availability contracts.
//!
//! A monitored site is private backend configuration, not a scientific
//! observation. This module therefore starts at the only scientifically honest
//! site-impact state the current implementation can publish: unavailable. An
//! available value will require a successor schema once authoritative source,
//! arrival, and ground-motion inputs and their uncertainty propagation exist.

use serde::{Deserialize, Serialize};

use crate::{CLAIM_BOUNDARY, ProductError};

/// Schema identity for a site whose scientific impact is unavailable.
pub const SITE_IMPACT_UNAVAILABLE_SCHEMA: &str = "eew.product.site-impact-unavailable/1";

/// Why no site-impact value was produced.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteImpactUnavailableReason {
    /// This site is retained but monitoring is disabled.
    SiteInactive,
    /// No admitted, validated producer can derive a site value yet.
    NoAuthoritativeSiteImpactProducer,
}

/// How coordinate uncertainty participated in the unavailable result.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocationUncertaintyHandling {
    /// No scientific value was computed, so location uncertainty was not
    /// evaluated or silently treated as zero.
    NotEvaluatedBecauseImpactUnavailable,
}

/// An explicit absence of site-specific source, arrival, shaking, or decision
/// science.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteImpactUnavailable {
    pub schema_version: String,
    /// Stable envelope/product identity.
    pub product_id: String,
    /// The private monitored-site identity this absence belongs to.
    pub site_id: String,
    /// Exact registry revision used to make this statement.
    pub site_revision: u64,
    pub reason: SiteImpactUnavailableReason,
    pub location_uncertainty_handling: LocationUncertaintyHandling,
    /// Repeated on the payload so an unwrapped export cannot lose the claim
    /// boundary carried by the surrounding local snapshot.
    pub qualification: String,
}

impl SiteImpactUnavailable {
    /// Checks that the payload remains value-free and names a usable site
    /// revision.
    ///
    /// # Errors
    ///
    /// Returns [`ProductError`] when a caller changes a schema or claim
    /// identity, omits an ID, or names revision zero.
    pub fn validate(&self) -> Result<(), ProductError> {
        if self.schema_version != SITE_IMPACT_UNAVAILABLE_SCHEMA {
            return Err(ProductError::invalid(
                "site impact schema",
                "must be eew.product.site-impact-unavailable/1",
            ));
        }
        if self.product_id.is_empty() {
            return Err(ProductError::invalid(
                "site impact product_id",
                "must not be empty",
            ));
        }
        if self.site_id.is_empty() {
            return Err(ProductError::invalid(
                "site impact site_id",
                "must not be empty",
            ));
        }
        if self.site_revision == 0 {
            return Err(ProductError::invalid(
                "site impact site_revision",
                "must be positive",
            ));
        }
        if self.qualification != CLAIM_BOUNDARY {
            return Err(ProductError::invalid(
                "site impact qualification",
                "must preserve the experimental claim boundary",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unavailable() -> SiteImpactUnavailable {
        SiteImpactUnavailable {
            schema_version: SITE_IMPACT_UNAVAILABLE_SCHEMA.to_owned(),
            product_id: "site-impact/site.local.1".to_owned(),
            site_id: "site.local.1".to_owned(),
            site_revision: 1,
            reason: SiteImpactUnavailableReason::NoAuthoritativeSiteImpactProducer,
            location_uncertainty_handling:
                LocationUncertaintyHandling::NotEvaluatedBecauseImpactUnavailable,
            qualification: CLAIM_BOUNDARY.to_owned(),
        }
    }

    #[test]
    fn unavailable_impact_carries_no_value_or_scientific_identity() {
        let product = unavailable();
        product.validate().expect("the fixture is valid");
        let rendered = serde_json::to_value(product).expect("serializable");
        for forbidden in [
            "value",
            "intensity",
            "shaking",
            "arrival",
            "source_revision_id",
            "decision",
        ] {
            assert!(
                rendered.get(forbidden).is_none(),
                "an unavailable product must not invent {forbidden}"
            );
        }
    }

    #[test]
    fn schema_revision_and_claim_boundary_are_enforced() {
        let mut product = unavailable();
        product.site_revision = 0;
        assert!(product.validate().is_err());

        let mut product = unavailable();
        product.qualification = "experimental".to_owned();
        assert!(product.validate().is_err());
    }
}
