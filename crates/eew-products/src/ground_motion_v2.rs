//! Finite-window station PGA/PGV with observed zero and unknown uncertainty.
//! Released `ground_motion::StationObservation` remains unchanged.

use eew_domain::UtcTimestamp;
use serde::{Deserialize, Serialize};

use crate::{ProductError, geometry::GeoPoint, ground_motion::Causality};

pub const STATION_MOTION_SCHEMA: &str = "eew.product.station-observation/2";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MotionPeaks {
    pub z_up: f64,
    pub north: f64,
    pub east: f64,
    pub horizontal_vector: f64,
    pub three_component_vector: f64,
}

impl MotionPeaks {
    pub fn validate(&self) -> Result<(), ProductError> {
        let values = [
            self.z_up,
            self.north,
            self.east,
            self.horizontal_vector,
            self.three_component_vector,
        ];
        if values
            .iter()
            .any(|value| !value.is_finite() || *value < 0.0)
        {
            return Err(ProductError::invalid(
                "station peaks",
                "must be finite and non-negative",
            ));
        }
        let tolerance = 1e-12 * self.three_component_vector.max(1.0);
        if self.horizontal_vector + tolerance < self.north.max(self.east)
            || self.horizontal_vector > self.north.hypot(self.east) + tolerance
            || self.three_component_vector + tolerance < self.z_up.max(self.horizontal_vector)
            || self.three_component_vector > self.z_up.hypot(self.horizontal_vector) + tolerance
        {
            return Err(ProductError::invalid(
                "station vector peaks",
                "must describe simultaneous vector norms",
            ));
        }
        Ok(())
    }
}

/// A native or converted measurement; absence is never encoded as zero.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MotionMeasurement {
    pub units: String,
    pub peaks: Option<MotionPeaks>,
    pub unavailable_reason: Option<String>,
    pub valid_grid_start_utc: Option<UtcTimestamp>,
    pub valid_grid_end_exclusive_utc: Option<UtcTimestamp>,
    pub valid_sample_count: u64,
    pub method: String,
    pub conversion_delay_nanos: u64,
    pub conversion_history_samples: u64,
    pub coefficient_bits_sha256: Option<String>,
    /// Absent until a named calibration supports this observation.
    pub sigma_ln: Option<f64>,
    pub uncertainty_basis: Option<String>,
}

impl MotionMeasurement {
    pub fn validate(&self, units: &str) -> Result<(), ProductError> {
        if self.units != units || self.method.is_empty() {
            return Err(ProductError::invalid(
                "station measurement",
                "requires declared units and method",
            ));
        }
        if let Some(peaks) = &self.peaks {
            peaks.validate()?;
            let (Some(start), Some(end)) =
                (self.valid_grid_start_utc, self.valid_grid_end_exclusive_utc)
            else {
                return Err(ProductError::invalid(
                    "station window",
                    "requires both valid-grid boundaries",
                ));
            };
            let span = i128::from(end.unix_nanos()) - i128::from(start.unix_nanos());
            if self.unavailable_reason.is_some()
                || self.valid_sample_count == 0
                || span != i128::from(self.valid_sample_count) * 20_000_000
            {
                return Err(ProductError::invalid(
                    "station window",
                    "must match the declared 50 Hz valid samples",
                ));
            }
        } else if self
            .unavailable_reason
            .as_ref()
            .is_none_or(String::is_empty)
            || self.valid_grid_start_utc.is_some()
            || self.valid_grid_end_exclusive_utc.is_some()
            || self.valid_sample_count != 0
        {
            return Err(ProductError::invalid(
                "unavailable station measurement",
                "requires a reason and no value/window",
            ));
        }
        match (self.sigma_ln, &self.uncertainty_basis) {
            (None, None) => {}
            (Some(sigma), Some(basis))
                if sigma.is_finite()
                    && sigma >= 0.0
                    && !basis.is_empty()
                    && self.peaks.is_some() => {}
            _ => {
                return Err(ProductError::invalid(
                    "station uncertainty",
                    "must be unknown or carry finite sigma and a named basis",
                ));
            }
        }
        if let Some(hash) = &self.coefficient_bits_sha256
            && !sha256_hex(hash)
        {
            return Err(ProductError::invalid(
                "station coefficient digest",
                "must be SHA-256 hex",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MotionInput {
    pub canonical_source: String,
    pub metadata_snapshot_sha256: String,
    pub metadata_epoch_sha256: String,
    pub response_sha256: String,
    pub resampled_values_sha256: String,
}

/// Independent observed station values, never an interpolated grid or warning.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StationMotionObservation {
    pub schema_version: String,
    pub observation_id: String,
    pub station_id: String,
    pub component_group: String,
    pub location: Option<GeoPoint>,
    pub waveform_provider: String,
    pub waveform_endpoint: String,
    pub evidence_class: String,
    pub causality: Causality,
    pub session_start_utc: UtcTimestamp,
    pub available_at_utc: UtcTimestamp,
    pub input_unit: Option<String>,
    pub pga: MotionMeasurement,
    pub pgv: MotionMeasurement,
    pub inputs: Vec<MotionInput>,
    pub pipeline_identity: String,
    pub pipeline_configuration_sha256: String,
    pub sample_rate_hz: u32,
    pub passband_hz: [f64; 2],
    pub core_signal_group_delay_nanos: Option<u64>,
    pub instrument_residual_delay_nanos: Option<i64>,
    pub source_clock_accuracy: String,
    pub quality: String,
    pub amplitude_recommendation: String,
    /// Unknown when the encoding/provider does not support this assessment.
    pub clipped: Option<bool>,
    pub conversion_reset: Option<String>,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: String,
}

impl StationMotionObservation {
    pub fn validate(&self) -> Result<(), ProductError> {
        if self.schema_version != STATION_MOTION_SCHEMA
            || self.observation_id.is_empty()
            || self.station_id.is_empty()
            || self.component_group.is_empty()
            || self.waveform_provider.is_empty()
            || self.waveform_endpoint.is_empty()
            || self.pipeline_identity.is_empty()
            || self.quality.is_empty()
            || self.amplitude_recommendation.is_empty()
            || self.evidence_class.is_empty()
            || self.causality != Causality::Causal
            || !self.experimental
            || self.warning_capability
            || self.qualification.is_empty()
            || self.sample_rate_hz != 50
            || self.passband_hz != [0.5, 20.0]
            || self.source_clock_accuracy != "unknown"
        {
            return Err(ProductError::invalid(
                "development station motion",
                "requires identity, scope, quality and experimental limits",
            ));
        }
        if let Some(location) = self.location {
            let _validated = GeoPoint::new(
                location.latitude_deg(),
                location.longitude_deg(),
                location.depth_km(),
            )?;
        }
        self.pga.validate("m/s^2")?;
        self.pgv.validate("m/s")?;
        if !sha256_hex(&self.pipeline_configuration_sha256)
            || self.inputs.iter().any(|input| {
                input.canonical_source.is_empty()
                    || !sha256_hex(&input.metadata_snapshot_sha256)
                    || !sha256_hex(&input.metadata_epoch_sha256)
                    || !sha256_hex(&input.response_sha256)
                    || !sha256_hex(&input.resampled_values_sha256)
            })
            || self.inputs.iter().enumerate().any(|(index, input)| {
                self.inputs[..index]
                    .iter()
                    .any(|previous| previous.canonical_source == input.canonical_source)
            })
        {
            return Err(ProductError::invalid(
                "station input provenance",
                "requires SHA-256 digests and distinct named inputs",
            ));
        }
        if (self.pga.peaks.is_some() || self.pgv.peaks.is_some())
            && (self.inputs.len() != 3
                || self.core_signal_group_delay_nanos.is_none()
                || !matches!(self.input_unit.as_deref(), Some("M/S" | "M/S**2")))
        {
            return Err(ProductError::invalid(
                "available station motion",
                "requires original physical units, three inputs and known core delay",
            ));
        }
        for measurement in [&self.pga, &self.pgv] {
            if measurement.valid_grid_end_exclusive_utc.is_some_and(|end| {
                end.unix_nanos().saturating_sub(20_000_000) > self.available_at_utc.unix_nanos()
            }) {
                return Err(ProductError::invalid(
                    "station availability",
                    "cannot precede its latest contributing sample",
                ));
            }
        }
        Ok(())
    }
}

fn sha256_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::{MotionMeasurement, MotionPeaks};
    use eew_domain::UtcTimestamp;

    #[test]
    fn observed_zero_and_unknown_uncertainty_are_distinct_from_unavailable()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut value = MotionMeasurement {
            units: "m/s".to_owned(),
            peaks: Some(MotionPeaks {
                z_up: 0.0,
                north: 0.0,
                east: 0.0,
                horizontal_vector: 0.0,
                three_component_vector: 0.0,
            }),
            unavailable_reason: None,
            valid_grid_start_utc: Some(UtcTimestamp::from_unix_nanos(0)?),
            valid_grid_end_exclusive_utc: Some(UtcTimestamp::from_unix_nanos(20_000_000)?),
            valid_sample_count: 1,
            method: "native".to_owned(),
            conversion_delay_nanos: 0,
            conversion_history_samples: 1,
            coefficient_bits_sha256: None,
            sigma_ln: None,
            uncertainty_basis: None,
        };
        value.validate("m/s")?;
        let serialized = serde_json::to_string(&value)?;
        assert!(serialized.contains("\"sigma_ln\":null"));
        assert_eq!(
            serde_json::from_str::<MotionMeasurement>(&serialized)?,
            value
        );
        value.unavailable_reason = Some("missing".to_owned());
        assert!(value.validate("m/s").is_err());
        value.peaks = None;
        value.valid_grid_start_utc = None;
        value.valid_grid_end_exclusive_utc = None;
        value.valid_sample_count = 0;
        value.validate("m/s")?;
        value.sigma_ln = Some(0.0);
        assert!(value.validate("m/s").is_err());
        Ok(())
    }

    #[test]
    fn vector_composition_cannot_pool_component_peaks_as_simultaneous() {
        let mut value = MotionPeaks {
            z_up: 4.0,
            north: 3.0,
            east: 4.0,
            horizontal_vector: 5.0,
            three_component_vector: 5.0,
        };
        assert!(value.validate().is_ok());
        value.three_component_vector = 7.0;
        assert!(value.validate().is_err());
        value.three_component_vector = f64::NAN;
        assert!(value.validate().is_err());
    }
}
