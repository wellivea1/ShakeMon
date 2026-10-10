//! Source-independent, finite-window development MMI conversion inspection.
//! The released motion readers remain unchanged; the two bases are never fused.

use serde::{Deserialize, Serialize};

use crate::{
    ProductError,
    ground_motion_v2::{MotionMeasurement, StationMotionObservation},
    intensity::{
        MmiBasis, MmiEstimate, WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256, WORDEN_BILINEAR_ID,
        mmi_from_pga, mmi_from_pgv,
    },
};

pub const STATION_MMI_SCHEMA: &str = "eew.product.station-mmi/1";
pub const COMPONENT_DEFINITION: &str = "maximum_of_absolute_canonical_north_and_east_peaks";
pub const QUALIFICATION: &str = "experimental causal finite-window 0.5–20 Hz MMI conversion inspection; maximum canonical horizontal component; PGA and PGV bases separate, no fusion; published Worden bilinear coefficients without magnitude/distance residuals; applicability to band/window/instrument and total uncertainty unqualified; no finalized JMA, spatial field, damage, warning or measured-latency claim";

/// The relation's published scatter is not the total uncertainty of this input.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StationMmiMeasure {
    pub input_horizontal_amplitude_si: Option<f64>,
    pub estimate: Option<MmiEstimate>,
    pub unavailable_reason: Option<String>,
    pub total_sigma_mmi: Option<f64>,
}

impl StationMmiMeasure {
    fn convert(
        measurement: &MotionMeasurement,
        basis: MmiBasis,
        clipped: Option<bool>,
    ) -> Result<Self, ProductError> {
        let amplitude = measurement.peaks.as_ref().map(|p| p.north.max(p.east));
        let refusal = if clipped == Some(true) {
            Some("clipped_input".to_owned())
        } else if let Some(reason) = &measurement.unavailable_reason {
            Some(reason.clone())
        } else if amplitude.is_none_or(|value| value <= 0.0) {
            Some("non_positive_horizontal_amplitude".to_owned())
        } else {
            None
        };
        let estimate = if refusal.is_none() {
            let amplitude = amplitude.ok_or_else(|| {
                ProductError::invalid("MMI input", "requires horizontal amplitude")
            })? * 100.0;
            Some(match basis {
                MmiBasis::Pga => mmi_from_pga(amplitude)?,
                MmiBasis::Pgv => mmi_from_pgv(amplitude)?,
            })
        } else {
            None
        };
        Ok(Self {
            input_horizontal_amplitude_si: amplitude,
            estimate,
            unavailable_reason: refusal,
            total_sigma_mmi: None,
        })
    }
}

/// Binds both conversions to the original complete typed motion revision.
/// Its opaque debug traces are retained in the parent product, not copied here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StationMmiObservation {
    pub schema_version: String,
    pub observation_id: String,
    pub input_motion: StationMotionObservation,
    pub input_motion_revision: u64,
    /// SHA-256 of the publisher's compact serde_json payload bytes.
    pub input_motion_payload_sha256: String,
    pub model_id: String,
    /// Ordered PGA then PGV coefficients as little-endian binary64 bits.
    pub model_coefficient_bits_sha256: String,
    pub component_definition: String,
    pub scale: String,
    pub processing_status: String,
    pub pga: StationMmiMeasure,
    pub pgv: StationMmiMeasure,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: String,
}

impl StationMmiObservation {
    pub fn from_motion(
        observation_id: String,
        input_motion: StationMotionObservation,
        input_motion_revision: u64,
        input_motion_payload_sha256: String,
        model_coefficient_bits_sha256: String,
    ) -> Result<Self, ProductError> {
        input_motion.validate()?;
        let pga =
            StationMmiMeasure::convert(&input_motion.pga, MmiBasis::Pga, input_motion.clipped)?;
        let pgv =
            StationMmiMeasure::convert(&input_motion.pgv, MmiBasis::Pgv, input_motion.clipped)?;
        let result = Self {
            schema_version: STATION_MMI_SCHEMA.to_owned(),
            observation_id,
            input_motion,
            input_motion_revision,
            input_motion_payload_sha256,
            model_id: WORDEN_BILINEAR_ID.to_owned(),
            model_coefficient_bits_sha256,
            component_definition: COMPONENT_DEFINITION.to_owned(),
            scale: "MMI".to_owned(),
            processing_status: "causal_finite_window_development".to_owned(),
            pga,
            pgv,
            experimental: true,
            warning_capability: false,
            qualification: QUALIFICATION.to_owned(),
        };
        result.validate()?;
        Ok(result)
    }

    pub fn validate(&self) -> Result<(), ProductError> {
        self.input_motion.validate()?;
        if self.schema_version != STATION_MMI_SCHEMA
            || self.observation_id.is_empty()
            || self.observation_id == self.input_motion.observation_id
            || self.input_motion_revision == 0
            || !sha256(&self.input_motion_payload_sha256)
            || self.model_coefficient_bits_sha256 != WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256
            || self.model_id != WORDEN_BILINEAR_ID
            || self.component_definition != COMPONENT_DEFINITION
            || self.scale != "MMI"
            || self.processing_status != "causal_finite_window_development"
            || !self.experimental
            || self.warning_capability
            || self.qualification.is_empty()
        {
            return Err(ProductError::invalid(
                "station MMI",
                "requires scoped identity, provenance and development limits",
            ));
        }
        for (measure, input, basis, sigma, model) in [
            (
                &self.pga,
                &self.input_motion.pga,
                MmiBasis::Pga,
                0.66,
                "worden2012_california_pga_to_mmi",
            ),
            (
                &self.pgv,
                &self.input_motion.pgv,
                MmiBasis::Pgv,
                0.63,
                "worden2012_california_pgv_to_mmi",
            ),
        ] {
            let amplitude = input.peaks.as_ref().map(|p| p.north.max(p.east));
            if measure.total_sigma_mmi.is_some()
                || match (amplitude, measure.input_horizontal_amplitude_si) {
                    (None, None) => false,
                    (Some(a), Some(b)) => {
                        !b.is_finite()
                            || b < 0.0
                            || (a == 0.0) != (b == 0.0)
                            || (a - b).abs() > 8.0 * f64::EPSILON * a.max(b).max(f64::MIN_POSITIVE)
                    }
                    _ => true,
                }
            {
                return Err(ProductError::invalid(
                    "MMI amplitude/uncertainty",
                    "must retain the horizontal input and unknown total uncertainty",
                ));
            }
            if let Some(estimate) = &measure.estimate {
                if amplitude.is_none_or(|a| a <= 0.0)
                    || self.input_motion.clipped == Some(true)
                    || measure.unavailable_reason.is_some()
                    || !estimate.value.is_finite()
                    || !(1.0..=10.0).contains(&estimate.value)
                    || estimate.basis != basis
                    || estimate.conversion_model != model
                    || !estimate.sigma.is_finite()
                    || (estimate.sigma - sigma).abs() > 1e-12
                {
                    return Err(ProductError::invalid(
                        "MMI estimate",
                        "must retain separate basis, relation scatter and eligible positive input",
                    ));
                }
                let centimeters = amplitude
                    .ok_or_else(|| ProductError::invalid("MMI input", "requires amplitude"))?
                    * 100.0;
                let expected = match basis {
                    MmiBasis::Pga => mmi_from_pga(centimeters)?,
                    MmiBasis::Pgv => mmi_from_pgv(centimeters)?,
                };
                if (estimate.value - expected.value).abs() > 1e-12
                    || estimate.clipped != expected.clipped
                {
                    return Err(ProductError::invalid(
                        "MMI conversion",
                        "must match the declared horizontal SI input and fixed relation",
                    ));
                }
            } else if measure
                .unavailable_reason
                .as_ref()
                .is_none_or(String::is_empty)
            {
                return Err(ProductError::invalid(
                    "unavailable MMI",
                    "requires a reason",
                ));
            }
        }
        Ok(())
    }
}

fn sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ground_motion_v2::{MotionInput, MotionPeaks, STATION_MOTION_SCHEMA};
    use eew_domain::UtcTimestamp;

    fn motion(amplitude: f64) -> StationMotionObservation {
        let measurement = |units: &str| MotionMeasurement {
            units: units.to_owned(),
            peaks: Some(MotionPeaks {
                z_up: 10.0 * amplitude,
                north: amplitude / 2.0,
                east: amplitude,
                horizontal_vector: amplitude.hypot(amplitude / 2.0),
                three_component_vector: (10.0 * amplitude).hypot(amplitude.hypot(amplitude / 2.0)),
            }),
            unavailable_reason: None,
            valid_grid_start_utc: Some(UtcTimestamp::from_unix_nanos(0).unwrap()),
            valid_grid_end_exclusive_utc: Some(UtcTimestamp::from_unix_nanos(20_000_000).unwrap()),
            valid_sample_count: 1,
            method: "authored_fixture".to_owned(),
            conversion_delay_nanos: 0,
            conversion_history_samples: 1,
            coefficient_bits_sha256: None,
            sigma_ln: None,
            uncertainty_basis: None,
        };
        StationMotionObservation {
            schema_version: STATION_MOTION_SCHEMA.to_owned(),
            observation_id: "motion.fixture".to_owned(),
            station_id: "fixture".to_owned(),
            component_group: "HH".to_owned(),
            location: None,
            waveform_provider: "authored".to_owned(),
            waveform_endpoint: "authored".to_owned(),
            evidence_class: "synthetic_fault_injection".to_owned(),
            causality: crate::ground_motion::Causality::Causal,
            session_start_utc: UtcTimestamp::from_unix_nanos(0).unwrap(),
            available_at_utc: UtcTimestamp::from_unix_nanos(20_000_000).unwrap(),
            input_unit: Some("M/S**2".to_owned()),
            pga: measurement("m/s^2"),
            pgv: measurement("m/s"),
            inputs: ["Z", "N", "E"]
                .map(|component| MotionInput {
                    canonical_source: format!("fixture.{component}"),
                    metadata_snapshot_sha256: "a".repeat(64),
                    metadata_epoch_sha256: "b".repeat(64),
                    response_sha256: "c".repeat(64),
                    resampled_values_sha256: "d".repeat(64),
                })
                .to_vec(),
            pipeline_identity: "authored".to_owned(),
            pipeline_configuration_sha256: "e".repeat(64),
            sample_rate_hz: 50,
            passband_hz: [0.5, 20.0],
            core_signal_group_delay_nanos: Some(0),
            instrument_residual_delay_nanos: None,
            source_clock_accuracy: "unknown".to_owned(),
            quality: "authored".to_owned(),
            amplitude_recommendation: "include".to_owned(),
            clipped: None,
            conversion_reset: None,
            experimental: true,
            warning_capability: false,
            qualification: "authored numerical fixture".to_owned(),
        }
    }

    fn convert(motion: StationMotionObservation) -> StationMmiObservation {
        StationMmiObservation::from_motion(
            "mmi.fixture".to_owned(),
            motion,
            7,
            "f".repeat(64),
            WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256.to_owned(),
        )
        .unwrap()
    }

    #[test]
    fn horizontal_si_conversion_matches_frozen_independent_python_reference() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/station-mmi-reference.json"))
                .unwrap();
        for row in fixture["vectors"].as_array().unwrap() {
            let amplitude = row["amplitude_si"].as_f64().unwrap();
            let value = convert(motion(amplitude));
            for (basis, metric) in [("pga", &value.pga), ("pgv", &value.pgv)] {
                let expected = &row[basis];
                let actual = metric.estimate.as_ref().unwrap();
                assert!(
                    (actual.value - expected["value"].as_f64().unwrap()).abs() < 1e-12,
                    "{basis}: {amplitude}"
                );
                assert_eq!(actual.clipped, expected["clipped"].as_bool().unwrap());
                assert_eq!(metric.input_horizontal_amplitude_si, Some(amplitude));
                assert_eq!(metric.total_sigma_mmi, None);
            }
        }
        assert_eq!(
            fixture["coefficient_bits_sha256"].as_str(),
            Some(WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256)
        );
    }

    #[test]
    fn zero_missing_and_clipped_inputs_do_not_become_low_intensity() {
        let mut parent = motion(0.0);
        parent.pga.peaks.as_mut().unwrap().z_up = 10.0;
        parent.pga.peaks.as_mut().unwrap().three_component_vector = 10.0;
        let zero = convert(parent);
        assert_eq!(zero.pga.input_horizontal_amplitude_si, Some(0.0));
        assert!(zero.pga.estimate.is_none());
        let mut parent = motion(0.1);
        parent.pgv.peaks = None;
        parent.pgv.unavailable_reason = Some("conversion_warmup".to_owned());
        parent.pgv.valid_grid_start_utc = None;
        parent.pgv.valid_grid_end_exclusive_utc = None;
        parent.pgv.valid_sample_count = 0;
        let missing = convert(parent);
        assert!(missing.pga.estimate.is_some());
        assert!(missing.pgv.estimate.is_none());
        assert_eq!(missing.pgv.input_horizontal_amplitude_si, None);
        assert_eq!(
            missing.pgv.unavailable_reason.as_deref(),
            Some("conversion_warmup")
        );
        let mut parent = motion(0.1);
        parent.clipped = Some(true);
        let clipped = convert(parent);
        assert!(clipped.pga.estimate.is_none() && clipped.pgv.estimate.is_none());
        assert_eq!(
            clipped.pga.unavailable_reason.as_deref(),
            Some("clipped_input")
        );
    }

    #[test]
    fn total_uncertainty_jma_vector_substitution_and_wrong_coefficients_are_refused() {
        let value = convert(motion(0.1));
        let mut corrupt = value.clone();
        corrupt.pga.total_sigma_mmi = Some(0.66);
        assert!(corrupt.validate().is_err());
        let mut corrupt = value.clone();
        corrupt.scale = "JMA".to_owned();
        assert!(corrupt.validate().is_err());
        let mut corrupt = value.clone();
        corrupt.pga.input_horizontal_amplitude_si = Some(1.0);
        assert!(corrupt.validate().is_err());
        let mut corrupt = value.clone();
        corrupt.model_coefficient_bits_sha256 = "0".repeat(64);
        assert!(corrupt.validate().is_err());
        let mut corrupt = value;
        corrupt.pga.estimate.as_mut().unwrap().basis = MmiBasis::Pgv;
        assert!(corrupt.validate().is_err());
        let mut tiny = convert(motion(1e-14));
        tiny.pga.input_horizontal_amplitude_si = Some(0.0);
        assert!(
            tiny.validate().is_err(),
            "a positive tiny input must not be described as observed zero"
        );
    }

    #[test]
    #[ignore = "requires private emitted natural MMI output paths; no acquisition or kernel replay"]
    fn emitted_natural_mmi_products_conform_to_current_reader()
    -> Result<(), Box<dyn std::error::Error>> {
        let cases: serde_json::Value =
            serde_json::from_slice(&std::fs::read(std::env::var("EEW_MMI_EMITTED_CASES")?)?)?;
        let directory = std::path::PathBuf::from(std::env::var("EEW_MMI_EMITTED_RESULTS")?);
        let mut checked = 0_u64;
        for case in cases.as_array().ok_or("case array")? {
            let path = directory.join(format!(
                "{}.json",
                case["name"].as_str().ok_or("case name")?
            ));
            if std::fs::metadata(&path)?.len() > 128 * 1024 * 1024 {
                return Err("emitted output exceeds reader check bound".into());
            }
            let output: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            let products = output["products"].as_array().ok_or("product array")?;
            if products.len() > 50_000 {
                return Err("emitted product count exceeds bound".into());
            }
            let mut windows = 0;
            for product in products {
                if product["envelope"]["payload_schema_version"] == STATION_MMI_SCHEMA {
                    let value: StationMmiObservation =
                        serde_json::from_value(product["envelope"]["payload"].clone())?;
                    value.validate()?;
                    checked += 1;
                    if product["operation"] == "upsert" {
                        windows += 1;
                    }
                }
            }
            assert_eq!(
                windows,
                case["expected"]["frames"]
                    .as_u64()
                    .ok_or("expected frames")?
            );
        }
        assert_eq!(checked, 5_442);
        Ok(())
    }
}
