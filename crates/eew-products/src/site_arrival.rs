//! Conditional arrivals at a saved nominal coordinate; no qualified countdown.
use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use serde::{Deserialize, Serialize};

use crate::{ProductError, site_motion::LocationTreatment};

pub const SCHEMA: &str = "eew.product.nominal-site-arrivals/1";
pub const MAX_SOURCES: usize = 64;
pub const LIVE_CLOCK_BASIS: &str = "unqualified source/host UTC; same-process backend nominal-reference evaluation, publication and parent monotonic leases; delivery accuracy unqualified";
pub const QUALIFICATION: &str = "experimental conditional P/S reference at the saved nominal surface coordinate; original point source and constant-velocity model; fast/nominal/slow values are model sensitivity, not calibrated coverage; source, clock, coordinate radius, elevation and site uncertainty are not propagated; no qualified countdown, warning or protective action";

/// Separate replay and live clocks prevent replay time from becoming live age.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum SiteReferenceClock {
    Replay {
        evaluated_replay_nanos: u64,
        evaluated_unix_nanos: i64,
    },
    Live {
        evaluation_utc: UtcTimestamp,
        evaluation_monotonic: MonotonicTimestamp,
        published_utc: UtcTimestamp,
        published_monotonic: MonotonicTimestamp,
        expiry_monotonic: Option<MonotonicTimestamp>,
        clock_basis: String,
        data_age_qualified: bool,
    },
}
impl SiteReferenceClock {
    pub fn validate(&self) -> Result<(), ProductError> {
        if let Self::Live {
            evaluation_monotonic,
            published_monotonic,
            expiry_monotonic,
            clock_basis,
            data_age_qualified,
            ..
        } = self
            && (evaluation_monotonic > published_monotonic
                || expiry_monotonic.is_some_and(|t| t < *published_monotonic)
                || clock_basis != LIVE_CLOCK_BASIS
                || *data_age_qualified)
        {
            return Err(invalid("live clocks or qualification"));
        }
        Ok(())
    }
}

/// Hash of the complete original native envelope, not a reconstructed DTO.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalParent {
    pub product_id: String,
    pub revision: u64,
    pub schema: String,
    pub envelope_sha256: String,
    pub expiry_monotonic: Option<MonotonicTimestamp>,
}
impl OriginalParent {
    pub fn validate(&self) -> Result<(), ProductError> {
        if self.product_id.is_empty()
            || self.product_id.len() > 256
            || self.revision == 0
            || self.schema.is_empty()
            || self.schema.len() > 256
            || !digest(&self.envelope_sha256)
        {
            return Err(invalid("original parent identity"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrivalUnavailable {
    TentativeSource,
    OutsideDeclaredGrid,
    OutsideDeclaredDistance,
    OriginalArrivalsAbsent,
    InputValidationRefused,
    ClockOrLeaseUnavailable,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConditionalArrivals {
    pub source_session_start_unix_nanos: i64,
    pub model_id: String,
    pub source_configuration_sha256: String,
    pub slant_distance_km: f64,
    /// Fast/nominal/slow seconds relative to the original source session start.
    pub p_sensitivity_s: [f64; 3],
    pub s_sensitivity_s: [f64; 3],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceArrivalReference {
    pub source: OriginalParent,
    pub original_arrivals: [Option<OriginalParent>; 2],
    pub source_expiry_monotonic: Option<MonotonicTimestamp>,
    pub values: Option<ConditionalArrivals>,
    pub unavailable: Option<ArrivalUnavailable>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArrivalReferenceState {
    SourcesEvaluated,
    NoCurrentSources,
    SiteInactive,
    InputCapacityExceeded,
    MessageBudgetExceeded,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NominalSiteArrivals {
    pub schema_version: String,
    pub product_id: String,
    pub revision: u64,
    pub site_id: String,
    pub site_revision: u64,
    pub horizontal_coordinate_uncertainty_metres: f64,
    pub location_treatment: LocationTreatment,
    pub clock: SiteReferenceClock,
    pub state: ArrivalReferenceState,
    pub parent_count: usize,
    pub sources: Vec<SourceArrivalReference>,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: String,
}
impl NominalSiteArrivals {
    pub fn validate(&self) -> Result<(), ProductError> {
        self.clock.validate()?;
        if self.schema_version != SCHEMA
            || self.product_id.is_empty()
            || self.product_id.len() > 256
            || self.site_id.is_empty()
            || self.site_id.len() > 256
            || self.revision == 0
            || self.site_revision == 0
            || !self.horizontal_coordinate_uncertainty_metres.is_finite()
            || !(0.0..=1_000_000.0).contains(&self.horizontal_coordinate_uncertainty_metres)
            || self.location_treatment != LocationTreatment::ConditionalNominalSurfaceOnly
            || !self.experimental
            || self.warning_capability
            || self.qualification != QUALIFICATION
            || self.sources.len() > MAX_SOURCES
        {
            return Err(invalid("identity, nominal target or qualification"));
        }
        if self.state == ArrivalReferenceState::SourcesEvaluated {
            if self.sources.is_empty() || self.parent_count != self.sources.len() {
                return Err(invalid("complete source set"));
            }
        } else if !self.sources.is_empty() {
            return Err(invalid("unavailable reference carries sources"));
        }
        if (self.state == ArrivalReferenceState::NoCurrentSources && self.parent_count != 0)
            || (self.state == ArrivalReferenceState::InputCapacityExceeded
                && self.parent_count <= MAX_SOURCES)
        {
            return Err(invalid("refusal and parent count"));
        }
        let mut ids = std::collections::BTreeSet::new();
        for source in &self.sources {
            source.source.validate()?;
            let domain_valid = match self.clock {
                SiteReferenceClock::Replay { .. } => {
                    source.source.schema == crate::source_v2::SourceRevisionV2::SCHEMA
                        && source.source_expiry_monotonic.is_none()
                        && std::iter::once(&source.source)
                            .chain(source.original_arrivals.iter().flatten())
                            .all(|p| p.expiry_monotonic.is_none())
                }
                SiteReferenceClock::Live { .. } => {
                    source.source.schema == crate::source_v2::SourceRevisionV2::LIVE_SCHEMA
                        && source.source_expiry_monotonic.is_some()
                        && source.source_expiry_monotonic == source.source.expiry_monotonic
                }
            };
            if !domain_valid {
                return Err(invalid("source and evaluation clock domains"));
            }
            if !ids.insert(&source.source.product_id)
                || !matches!(
                    source.source.schema.as_str(),
                    crate::source_v2::SourceRevisionV2::SCHEMA
                        | crate::source_v2::SourceRevisionV2::LIVE_SCHEMA
                )
                || source.values.is_some() == source.unavailable.is_some()
            {
                return Err(invalid("source applicability"));
            }
            for parent in source.original_arrivals.iter().flatten() {
                parent.validate()?;
                if parent.schema != crate::arrival::ArrivalField::SCHEMA {
                    return Err(invalid("arrival parent schema"));
                }
            }
            if let Some(values) = &source.values {
                if source.original_arrivals.iter().any(Option::is_none)
                    || values.model_id.is_empty()
                    || values.model_id.len() > 256
                    || !digest(&values.source_configuration_sha256)
                    || !values.slant_distance_km.is_finite()
                    || values.slant_distance_km < 0.0
                {
                    return Err(invalid("model, distance or original arrivals"));
                }
                for triple in [values.p_sensitivity_s, values.s_sensitivity_s] {
                    if triple.iter().any(|v| !v.is_finite())
                        || triple[0] > triple[1]
                        || triple[1] > triple[2]
                    {
                        return Err(invalid("ordered conditional sensitivity"));
                    }
                }
                if values
                    .p_sensitivity_s
                    .iter()
                    .zip(values.s_sensitivity_s)
                    .any(|(p, s)| *p > s)
                {
                    return Err(invalid("P/S ordering"));
                }
                if let SiteReferenceClock::Live {
                    expiry_monotonic,
                    published_monotonic,
                    ..
                } = &self.clock
                {
                    for parent in std::iter::once(&source.source)
                        .chain(source.original_arrivals.iter().flatten())
                    {
                        if parent
                            .expiry_monotonic
                            .is_none_or(|t| t <= *published_monotonic)
                            || expiry_monotonic
                                .is_none_or(|t| parent.expiry_monotonic.is_some_and(|p| t > p))
                        {
                            return Err(invalid("original source/arrival lease"));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
fn invalid(reason: &str) -> ProductError {
    ProductError::invalid("nominal site arrivals", reason)
}
