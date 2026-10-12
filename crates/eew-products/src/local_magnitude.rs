//! Explicit uncalibrated Southern California local-magnitude relation.
//!
//! Amplitude is simulated Wood–Anderson trace displacement in millimetres;
//! distance is hypocentral kilometres. The original ML scale is preserved.
//! No station correction, Mw conversion or calibrated uncertainty is supplied.

use crate::{ProductError, geometry::GeoPoint, source::MagnitudeEstimate};
use serde::{Deserialize, Serialize};

pub const LOCAL_MAGNITUDE_ID: &str = "hutton-boore1987-socal-no-station-corrections/1";
pub const SOURCE_MAGNITUDE_SCHEMA: &str = "eew.product.source-magnitude/1";
pub const LOCAL_MAGNITUDE_COEFFICIENTS: [f64; 4] = [1.110, 0.00189, 100.0, 3.0];
pub const LOCAL_MAGNITUDE_COEFFICIENT_SHA256: &str =
    "ba2cc67d25cc44ab4899d56f4c8ea10bb512dda02eba5f031afe4859a8bd72f1";
pub const WAVEFORM_MODEL_ID: &str = "wood-anderson2080-0p8s-0p7-50hz-bilinear-fir201/1";
pub const WAVEFORM_MODEL_SHA256: &str =
    "fe4bb22c4a5e14c130b2a3eebec825093dc2015e4a2f5870904749f20e08054b";
pub const REQUEST_SCOPE: [f64; 6] = [32.0, 36.5, -121.0, -114.0, 0.0, 20.0];
pub const DISTANCE_SCOPE_KM: [f64; 2] = [10.0, 700.0];
pub const AGGREGATION_ID: &str =
    "mean-available-horizontal-component-ml-per-site-then-distinct-site-median/1";
pub const MAGNITUDE_WINDOW_NANOS: i64 = 60_000_000_000;
pub const MINIMUM_MAGNITUDE_STATIONS: usize = 2;
pub const VELOCITY_COEFFICIENT_SHA256: &str =
    "d5d5c01d24fe803f68c492ea230ce698720f192a390a6f3489c67d4b35540e09";
pub const ACCELERATION_COEFFICIENT_SHA256: &str =
    "9131479dca0b47efa469ca2bb27b2cf6c7f01f098e30123af8a52b9af61cc870";
pub const LOCAL_MAGNITUDE_SCALE: &str = "ML_hutton_boore1987_development";
pub const QUALIFICATION: &str = "uncalibrated development local magnitude from causal finite-history Wood-Anderson waveform amplitudes in the admitted 0.5–20 Hz band; Hutton/Boore Southern California relation without station corrections; site means of available horizontal-component ML values, then median across distinct stations; overlapping windows are correlated evidence, not independent observations; no Mw conversion, credible lower bound, calibrated uncertainty, saturation qualification, H2 or warning claim";

/// Relation conformance only. Callers separately carry region, depth, waveform
/// processing, windows, quality and source-condition applicability.
pub fn component_local_magnitude(
    amplitude_mm: f64,
    hypocentral_km: f64,
) -> Result<f64, ProductError> {
    if !amplitude_mm.is_finite()
        || amplitude_mm <= 0.0
        || !hypocentral_km.is_finite()
        || !(DISTANCE_SCOPE_KM[0]..=DISTANCE_SCOPE_KM[1]).contains(&hypocentral_km)
    {
        return Err(ProductError::invalid(
            "local magnitude input",
            "requires positive finite WA millimetres and 10–700 hypocentral kilometres",
        ));
    }
    let [a, b, r0, c] = LOCAL_MAGNITUDE_COEFFICIENTS;
    let value =
        amplitude_mm.log10() + a * (hypocentral_km / r0).log10() + b * (hypocentral_km - r0) + c;
    if !value.is_finite() {
        return Err(ProductError::invalid("local magnitude", "must be finite"));
    }
    Ok(value)
}

/// A conservative engineering request box, not a claim of calibrated coverage.
#[must_use]
pub fn local_magnitude_request_scope(point: &GeoPoint) -> bool {
    (REQUEST_SCOPE[0]..=REQUEST_SCOPE[1]).contains(&point.latitude_deg())
        && (REQUEST_SCOPE[2]..=REQUEST_SCOPE[3]).contains(&point.longitude_deg())
        && (REQUEST_SCOPE[4]..=REQUEST_SCOPE[5]).contains(&point.depth_km())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MagnitudeWaveformReference {
    pub motion: crate::ground_motion_v2::StationMotionObservation,
    pub motion_product_id: String,
    pub motion_revision: u64,
    pub motion_payload_sha256: String,
    pub waveform_values_sha256: String,
    pub coefficient_bits_sha256: Option<String>,
    pub available_at_unix_nanos: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalMagnitudeStation {
    pub station_id: String,
    pub instrument_group_sha256: Option<String>,
    pub receiver: GeoPoint,
    pub hypocentral_distance_km: f64,
    pub conditional_p_unix_nanos: i64,
    pub signal_start_unix_nanos: Option<i64>,
    pub signal_end_exclusive_unix_nanos: Option<i64>,
    pub north_peak_mm: Option<f64>,
    pub east_peak_mm: Option<f64>,
    pub north_ml: Option<f64>,
    pub east_ml: Option<f64>,
    pub station_ml: Option<f64>,
    pub valid_samples: usize,
    pub clipped: Option<bool>,
    pub unavailable_reason: Option<String>,
    pub inputs: Vec<MagnitudeWaveformReference>,
}

impl LocalMagnitudeStation {
    pub fn validate(&self) -> Result<(), ProductError> {
        if self.station_id.is_empty()
            || self
                .instrument_group_sha256
                .as_ref()
                .is_some_and(|v| !digest(v))
            || !self.hypocentral_distance_km.is_finite()
            || self.hypocentral_distance_km < 0.0
            || self.inputs.len() > 600
        {
            return Err(invalid("station identity, distance or input bound"));
        }
        GeoPoint::new(
            self.receiver.latitude_deg(),
            self.receiver.longitude_deg(),
            self.receiver.depth_km(),
        )?;
        for input in &self.inputs {
            input.motion.validate()?;
            if input.motion.observation_id != input.motion_product_id
                || input.motion.available_at_utc.unix_nanos() != input.available_at_unix_nanos
            {
                return Err(invalid("original motion identity/availability"));
            }
            if input.motion_product_id.is_empty()
                || input.motion_revision == 0
                || !digest(&input.motion_payload_sha256)
                || !digest(&input.waveform_values_sha256)
                || input
                    .coefficient_bits_sha256
                    .as_ref()
                    .is_some_and(|v| !digest(v))
            {
                return Err(invalid("waveform identity"));
            }
            if let Some(digest) = &input.coefficient_bits_sha256 {
                let expected = match input.motion.input_unit.as_deref() {
                    Some("M/S") => VELOCITY_COEFFICIENT_SHA256,
                    Some("M/S**2") => ACCELERATION_COEFFICIENT_SHA256,
                    _ => return Err(invalid("waveform input unit")),
                };
                if digest != expected {
                    return Err(invalid("waveform coefficient/model mismatch"));
                }
            }
        }
        if [self.north_peak_mm, self.east_peak_mm]
            .into_iter()
            .flatten()
            .any(|v| !v.is_finite() || v < 0.0)
        {
            return Err(invalid("peak amplitude"));
        }
        let expected = |amplitude: Option<f64>| -> Result<Option<f64>, ProductError> {
            amplitude
                .filter(|v| *v > 0.0)
                .map(|v| component_local_magnitude(v, self.hypocentral_distance_km))
                .transpose()
        };
        if self.station_ml.is_some() {
            if self.instrument_group_sha256.is_none()
                || self.clipped == Some(true)
                || self.unavailable_reason.is_some()
                || self.valid_samples == 0
                || self.inputs.is_empty()
                || (self.clipped == Some(false)
                    && self
                        .inputs
                        .iter()
                        .any(|input| input.motion.clipped != Some(false)))
                || self.inputs.iter().any(|input| {
                    input.coefficient_bits_sha256.is_none()
                        || input.motion.clipped == Some(true)
                        || input.motion.amplitude_recommendation == "exclude"
                })
                || self
                    .signal_start_unix_nanos
                    .zip(self.signal_end_exclusive_unix_nanos)
                    .is_none_or(|(a, b)| a >= b || a < self.conditional_p_unix_nanos)
            {
                return Err(invalid("available station support"));
            }
            if !same(self.north_ml, expected(self.north_peak_mm)?)
                || !same(self.east_ml, expected(self.east_peak_mm)?)
                || !same(
                    self.station_ml,
                    mean_components(self.north_ml, self.east_ml),
                )
            {
                return Err(invalid("component/site relation"));
            }
        } else if self
            .unavailable_reason
            .as_ref()
            .is_none_or(String::is_empty)
            || self.north_ml.is_some()
            || self.east_ml.is_some()
        {
            return Err(invalid("unavailable station semantics"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceMagnitudeObservation {
    pub schema_version: String,
    pub product_id: String,
    pub source_product_id: String,
    pub source_revision: u32,
    pub available_at_unix_nanos: i64,
    pub model_id: String,
    pub model_coefficient_bits_sha256: String,
    pub waveform_model_id: String,
    pub waveform_model_sha256: String,
    pub source_hypocenter: Option<GeoPoint>,
    pub stations: Vec<LocalMagnitudeStation>,
    pub minimum_stations: usize,
    pub estimate: MagnitudeEstimate,
    pub total_sigma: Option<f64>,
    pub first_assigned_p_onset_unix_nanos: Option<i64>,
    pub unavailable_reason: Option<String>,
    pub qualification: String,
    pub experimental: bool,
    pub warning_capability: bool,
}

impl SourceMagnitudeObservation {
    pub fn validate(&self) -> Result<(), ProductError> {
        if self.schema_version != SOURCE_MAGNITUDE_SCHEMA
            || self.product_id.is_empty()
            || self.source_product_id.is_empty()
            || self.source_revision == 0
            || self.model_id != LOCAL_MAGNITUDE_ID
            || self.model_coefficient_bits_sha256 != LOCAL_MAGNITUDE_COEFFICIENT_SHA256
            || self.waveform_model_id != WAVEFORM_MODEL_ID
            || self.waveform_model_sha256 != WAVEFORM_MODEL_SHA256
            || !(2..=64).contains(&self.minimum_stations)
            || self.stations.len() > 64
            || self.total_sigma.is_some()
            || self.qualification != QUALIFICATION
            || !self.experimental
            || self.warning_capability
        {
            return Err(invalid("identity/model/uncertainty semantics"));
        }
        if self
            .first_assigned_p_onset_unix_nanos
            .is_some_and(|p| p > self.available_at_unix_nanos)
        {
            return Err(invalid("future assigned P onset"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for station in &self.stations {
            station.validate()?;
            if let Some(point) = self.source_hypocenter {
                let distance = crate::geometry::slant_distance_km(&point, &station.receiver);
                if !same(Some(distance), Some(station.hypocentral_distance_km)) {
                    return Err(invalid("source/receiver distance mismatch"));
                }
            }
            if !seen.insert(&station.station_id) {
                return Err(invalid("repeated station treated as independent"));
            }
            if station
                .inputs
                .iter()
                .any(|input| input.available_at_unix_nanos > self.available_at_unix_nanos)
            {
                return Err(invalid("future waveform input"));
            }
        }
        if self.minimum_stations != MINIMUM_MAGNITUDE_STATIONS {
            return Err(invalid("unsupported station support policy"));
        }
        let expected = median_stations(&self.stations, self.minimum_stations);
        match &self.estimate {
            MagnitudeEstimate::ProvisionalUncalibrated {
                value,
                scale,
                uncertainty,
            } if scale == LOCAL_MAGNITUDE_SCALE
                && uncertainty.is_none()
                && self.unavailable_reason.is_none()
                && self
                    .source_hypocenter
                    .as_ref()
                    .is_some_and(local_magnitude_request_scope)
                && same(Some(*value), expected)
                && expected.is_some() =>
            {
                Ok(())
            }
            MagnitudeEstimate::Unavailable
                if self
                    .unavailable_reason
                    .as_ref()
                    .is_some_and(|v| !v.is_empty()) =>
            {
                Ok(())
            }
            _ => Err(invalid("estimate/scale/support semantics")),
        }
    }
}

#[must_use]
pub fn mean_components(north: Option<f64>, east: Option<f64>) -> Option<f64> {
    match (north, east) {
        (Some(a), Some(b)) => Some(a * 0.5 + b * 0.5),
        (Some(a), None) | (None, Some(a)) => Some(a),
        _ => None,
    }
}

#[must_use]
pub fn median_stations(stations: &[LocalMagnitudeStation], minimum: usize) -> Option<f64> {
    let mut values: Vec<_> = stations.iter().filter_map(|s| s.station_ml).collect();
    if values.len() < minimum || minimum == 0 || values.iter().any(|v| !v.is_finite()) {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let m = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        values[m - 1] * 0.5 + values[m] * 0.5
    } else {
        values[m]
    })
}

fn digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn same(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.is_finite()
                && b.is_finite()
                && (a - b).abs() <= 8.0 * f64::EPSILON * (1.0 + a.abs().max(b.abs()))
        }
        _ => false,
    }
}
fn invalid(reason: &'static str) -> ProductError {
    ProductError::invalid("source magnitude", reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_magnitude_preserves_trace_millimetres_hypocentral_distance_and_scale() {
        assert_eq!(component_local_magnitude(1.0, 100.0).unwrap(), 3.0);
        assert_eq!(component_local_magnitude(10.0, 100.0).unwrap(), 4.0);
        assert_eq!(component_local_magnitude(0.001, 100.0).unwrap(), 0.0);
        for (a, r) in [
            (0.0, 100.0),
            (-1.0, 100.0),
            (f64::NAN, 100.0),
            (1.0, 9.0),
            (1.0, 701.0),
            (1.0, f64::INFINITY),
        ] {
            assert!(component_local_magnitude(a, r).is_err());
        }
        assert_eq!(mean_components(Some(2.0), Some(4.0)), Some(3.0));
        assert_eq!(mean_components(None, Some(4.0)), Some(4.0));
        assert_eq!(mean_components(None, None), None);
    }
    fn unavailable() -> SourceMagnitudeObservation {
        SourceMagnitudeObservation {
            schema_version: SOURCE_MAGNITUDE_SCHEMA.to_owned(),
            product_id: "event.test.magnitude".to_owned(),
            source_product_id: "event.test.source".to_owned(),
            source_revision: 1,
            available_at_unix_nanos: 100,
            model_id: LOCAL_MAGNITUDE_ID.to_owned(),
            model_coefficient_bits_sha256: LOCAL_MAGNITUDE_COEFFICIENT_SHA256.to_owned(),
            waveform_model_id: WAVEFORM_MODEL_ID.to_owned(),
            waveform_model_sha256: WAVEFORM_MODEL_SHA256.to_owned(),
            source_hypocenter: None,
            stations: Vec::new(),
            minimum_stations: 2,
            estimate: MagnitudeEstimate::Unavailable,
            total_sigma: None,
            first_assigned_p_onset_unix_nanos: None,
            unavailable_reason: Some("no supported source".to_owned()),
            qualification: QUALIFICATION.to_owned(),
            experimental: true,
            warning_capability: false,
        }
    }
    #[test]
    fn local_magnitude_reader_refuses_invented_uncertainty_future_onsets_and_calibrated_states() {
        let original = unavailable();
        assert!(original.validate().is_ok());
        let text = serde_json::to_string(&original).unwrap();
        assert_eq!(
            serde_json::from_str::<SourceMagnitudeObservation>(&text).unwrap(),
            original
        );
        let mut invalid = original.clone();
        invalid.total_sigma = Some(0.0);
        assert!(invalid.validate().is_err());
        invalid = original.clone();
        invalid.first_assigned_p_onset_unix_nanos = Some(101);
        assert!(invalid.validate().is_err());
        invalid = original.clone();
        invalid.model_coefficient_bits_sha256 = "0".repeat(64);
        assert!(invalid.validate().is_err());
        invalid = original.clone();
        invalid.estimate = MagnitudeEstimate::Calibrated {
            value: 3.0,
            scale: "Mw".to_owned(),
            uncertainty: Some(0.2),
        };
        assert!(invalid.validate().is_err());
        invalid = original;
        invalid.estimate = MagnitudeEstimate::LowerBound {
            value: 3.0,
            scale: LOCAL_MAGNITUDE_SCALE.to_owned(),
            uncertainty: None,
        };
        assert!(invalid.validate().is_err());
    }
    #[test]
    fn local_magnitude_reader_refuses_duplicate_station_evidence_and_known_clipped_values() {
        let station = LocalMagnitudeStation {
            station_id: "CI.TEST".to_owned(),
            instrument_group_sha256: Some("0".repeat(64)),
            receiver: GeoPoint::new(34.5, -118.2, 0.0).unwrap(),
            hypocentral_distance_km: 10.0,
            conditional_p_unix_nanos: 0,
            signal_start_unix_nanos: None,
            signal_end_exclusive_unix_nanos: None,
            north_peak_mm: Some(0.0),
            east_peak_mm: Some(0.0),
            north_ml: None,
            east_ml: None,
            station_ml: None,
            valid_samples: 0,
            clipped: Some(true),
            unavailable_reason: Some("clipped_input".to_owned()),
            inputs: Vec::new(),
        };
        assert!(station.validate().is_ok());
        let mut bad = station.clone();
        bad.station_ml = Some(3.0);
        assert!(bad.validate().is_err());
        let mut product = unavailable();
        product.stations = vec![station.clone(), station];
        assert!(product.validate().is_err());
    }
    #[test]
    fn magnitude_state_rejects_nonfinite_values_and_unknown_scale_without_rejecting_negative_ml() {
        for (value, scale, sigma) in [
            (f64::NAN, "ML", None),
            (3.0, " ", None),
            (3.0, "ML", Some(-1.0)),
            (3.0, "ML", Some(f64::INFINITY)),
        ] {
            assert!(
                MagnitudeEstimate::ProvisionalUncalibrated {
                    value,
                    scale: scale.to_owned(),
                    uncertainty: sigma
                }
                .validate()
                .is_err()
            );
        }
        assert!(
            MagnitudeEstimate::ProvisionalUncalibrated {
                value: -1.0,
                scale: LOCAL_MAGNITUDE_SCALE.to_owned(),
                uncertainty: None
            }
            .validate()
            .is_ok()
        );
    }
}
