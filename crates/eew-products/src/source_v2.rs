//! Source estimates whose calibrated uncertainty may be unavailable.
//! Schema 1 remains unchanged; unknown intervals are never encoded as zero.
use crate::{
    ProductError,
    geometry::GeoPoint,
    source::{LifecycleState, MagnitudeEstimate, SourceGeometry},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginTimeEstimate {
    pub nominal_s: f64,
    pub earliest_s: Option<f64>,
    pub latest_s: Option<f64>,
}

impl OriginTimeEstimate {
    pub fn validate(&self) -> Result<(), ProductError> {
        if !self.nominal_s.is_finite() {
            return Err(ProductError::invalid("origin time", "must be finite"));
        }
        match (self.earliest_s, self.latest_s) {
            (None, None) => Ok(()),
            (Some(a), Some(b))
                if a.is_finite() && b.is_finite() && a <= self.nominal_s && self.nominal_s <= b =>
            {
                Ok(())
            }
            _ => Err(ProductError::invalid(
                "origin interval",
                "must be absent or a finite bracketing pair",
            )),
        }
    }
}

/// Immutable revision with explicit unknown calibrated origin/location coverage.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRevisionV2 {
    pub schema_version: String,
    pub product_id: String,
    pub revision: u32,
    pub geometry: SourceGeometry,
    pub effective_time_s: f64,
    pub generated_time_s: f64,
    pub origin_time: OriginTimeEstimate,
    pub horizontal_uncertainty_km: Option<f64>,
    pub depth_uncertainty_km: Option<f64>,
    pub magnitude: MagnitudeEstimate,
    pub lifecycle: LifecycleState,
    pub evidence_class: String,
    pub supersedes_revision: Option<u32>,
    pub expiry_time_s: Option<f64>,
    pub model_hashes: Vec<(String, String)>,
    pub input_observation_ids: Vec<String>,
    /// Meaning of unavailable uncertainty, fixed depth and input assumptions.
    pub qualification: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_timing: Option<LiveSourceTiming>,
}

/// Actual fit computation and publication clocks for the live /3 consumer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSourceTiming {
    pub fitting_performed: bool,
    pub session_start_utc: eew_domain::UtcTimestamp,
    pub fitting_started_utc: eew_domain::UtcTimestamp,
    pub fitting_started_monotonic: eew_domain::MonotonicTimestamp,
    pub fitting_completed_utc: eew_domain::UtcTimestamp,
    pub fitting_completed_monotonic: eew_domain::MonotonicTimestamp,
    pub published_utc: eew_domain::UtcTimestamp,
    pub published_monotonic: eew_domain::MonotonicTimestamp,
    pub expiry_monotonic: eew_domain::MonotonicTimestamp,
    pub clock_basis: String,
    pub data_age_qualified: bool,
}

pub const LIVE_CLOCK_BASIS: &str = "unqualified host/source UTC for conditional source and arrival times; same-process fit computation, publication and expiry";

impl LiveSourceTiming {
    pub fn validate(&self) -> Result<(), ProductError> {
        if self.clock_basis != LIVE_CLOCK_BASIS
            || self.data_age_qualified
            || self.fitting_completed_monotonic < self.fitting_started_monotonic
            || self.published_monotonic < self.fitting_completed_monotonic
            || self.expiry_monotonic < self.published_monotonic
            || self.published_utc < self.session_start_utc
        {
            return Err(ProductError::invalid(
                "live source timing",
                "clock boundary or qualification",
            ));
        }
        Ok(())
    }
}

impl SourceRevisionV2 {
    pub const SCHEMA: &'static str = "eew.product.source-revision/2";
    pub const LIVE_SCHEMA: &'static str = "eew.product.source-revision/3";
    #[expect(
        clippy::cast_precision_loss,
        reason = "explicit relative UTC presentation seconds; clock accuracy remains unqualified"
    )]
    pub fn validate(&self) -> Result<(), ProductError> {
        if !matches!(
            self.schema_version.as_str(),
            Self::SCHEMA | Self::LIVE_SCHEMA
        ) || (self.schema_version == Self::LIVE_SCHEMA) != self.live_timing.is_some()
            || self.revision == 0
            || self.product_id.is_empty()
            || !self.effective_time_s.is_finite()
            || !self.generated_time_s.is_finite()
            || self.qualification.is_empty()
            || self.evidence_class.is_empty()
            || self.expiry_time_s.is_some_and(|value| !value.is_finite())
            || self
                .supersedes_revision
                .is_some_and(|value| value >= self.revision)
            || [self.horizontal_uncertainty_km, self.depth_uncertainty_km]
                .iter()
                .flatten()
                .any(|value| !value.is_finite() || *value < 0.0)
        {
            return Err(ProductError::invalid(
                "source revision/2",
                "invalid identity, time or uncertainty",
            ));
        }
        if let Some(point) = self.geometry.hypocenter() {
            GeoPoint::new(
                point.latitude_deg(),
                point.longitude_deg(),
                point.depth_km(),
            )?;
        }
        self.magnitude.validate()?;
        self.origin_time.validate()?;
        if let Some(timing) = &self.live_timing {
            timing.validate()?;
            let delta = timing
                .published_utc
                .unix_nanos()
                .checked_sub(timing.session_start_utc.unix_nanos())
                .ok_or_else(|| {
                    ProductError::invalid("source publication", "UTC relative time overflow")
                })?;
            let remaining =
                i64::try_from(timing.expiry_monotonic.nanos() - timing.published_monotonic.nanos())
                    .map_err(|_| {
                        ProductError::invalid("source expiry", "monotonic duration overflow")
                    })?;
            let expiry = delta
                .checked_add(remaining)
                .ok_or_else(|| ProductError::invalid("source expiry", "relative time overflow"))?;
            if (self.generated_time_s - delta as f64 / 1e9).abs() > 1e-9
                || (self.effective_time_s - self.generated_time_s).abs() > 1e-9
                || self
                    .expiry_time_s
                    .is_none_or(|s| (s - expiry as f64 / 1e9).abs() > 1e-9)
            {
                return Err(ProductError::invalid(
                    "live source time",
                    "presentation must match original publication and lease clocks",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::OriginTimeEstimate;

    #[test]
    fn unknown_origin_interval_round_trips_without_zero_coverage() {
        let unknown = OriginTimeEstimate {
            nominal_s: 4.0,
            earliest_s: None,
            latest_s: None,
        };
        assert!(unknown.validate().is_ok());
        let value = serde_json::to_value(&unknown).expect("serializable");
        assert!(value["earliest_s"].is_null());
        assert!(value["latest_s"].is_null());
        assert_eq!(
            serde_json::from_value::<OriginTimeEstimate>(value).expect("readable"),
            unknown
        );
    }

    #[test]
    fn origin_interval_requires_both_finite_bounds_bracketing_nominal() {
        for (nominal, earliest, latest) in [
            (4.0, Some(3.0), None),
            (4.0, None, Some(5.0)),
            (4.0, Some(5.0), Some(6.0)),
            (4.0, Some(3.0), Some(f64::INFINITY)),
            (f64::NAN, None, None),
        ] {
            assert!(
                OriginTimeEstimate {
                    nominal_s: nominal,
                    earliest_s: earliest,
                    latest_s: latest
                }
                .validate()
                .is_err()
            );
        }
    }
}
