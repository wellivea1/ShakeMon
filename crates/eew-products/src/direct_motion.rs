//! Declared local observed-motion envelope; no source or calibrated posterior.
use serde::{Deserialize, Serialize};

use crate::{
    ProductError,
    geometry::{GeoPoint, great_circle_km},
    grid::Grid,
    ground_motion_v2::StationMotionObservation,
    intensity::{MmiEstimate, mmi_from_pga, mmi_from_pgv},
};

pub const SCHEMA: &str = "eew.product.direct-motion-nowcast/1";
pub const LIVE_SCHEMA: &str = "eew.product.direct-motion-nowcast/2";
pub const LIVE_CLOCK_BASIS: &str = "unqualified host/source UTC for conditional sample age; same-process monotonic computation and expiry";
pub const MODEL_ID: &str = "local-observed-horizontal-envelope-power-distance/1";
pub const QUALIFICATION: &str = "experimental source-independent local envelope of latest causal finite-window 0.5-20 Hz canonical horizontal peaks; maximum of eligible station amplitudes times max(surface distance km,1)^(-exponent) within declared radius; authored development operator, not JMA PLUM or calibrated spatial prediction; overlapping windows and nearby stations are correlated; site/reference-rock response, spatial uncertainty, clock accuracy and applicability unknown; optional Worden conversion is relation only, not finalized JMA, damage, warning or measured latency";
pub const MAX_INPUTS: usize = 128;
pub const MAX_CELLS: u32 = 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveTiming {
    pub evaluation_utc: eew_domain::UtcTimestamp,
    pub evaluation_monotonic: eew_domain::MonotonicTimestamp,
    pub completed_utc: eew_domain::UtcTimestamp,
    pub completed_monotonic: eew_domain::MonotonicTimestamp,
    pub expiry_monotonic: eew_domain::MonotonicTimestamp,
    pub clock_basis: String,
    pub data_age_qualified: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NowcastConfig {
    pub grid: Grid,
    pub radius_km: f64,
    pub decay_exponent: f64,
    pub extrapolation_radius_km: f64,
    pub maximum_data_age_nanos: i64,
}
impl NowcastConfig {
    pub fn validate(&self) -> Result<(), ProductError> {
        let g = &self.grid;
        Grid::new(
            &g.grid_id,
            g.min_latitude_deg(),
            g.max_latitude_deg(),
            g.min_longitude_deg(),
            g.max_longitude_deg(),
            g.rows(),
            g.columns(),
        )?;
        for (lat, lon) in [
            (g.min_latitude_deg(), g.min_longitude_deg()),
            (g.max_latitude_deg(), g.max_longitude_deg()),
        ] {
            GeoPoint::new(lat, lon, 0.0)?;
        }
        if g.crs != "EPSG:4326"
            || g.grid_id.is_empty()
            || g.grid_id.len() > 128
            || u64::from(g.rows()) * u64::from(g.columns()) > u64::from(MAX_CELLS)
            || !self.radius_km.is_finite()
            || !(1.0..=200.0).contains(&self.radius_km)
            || !self.decay_exponent.is_finite()
            || !(0.0..=4.0).contains(&self.decay_exponent)
            || !self.extrapolation_radius_km.is_finite()
            || !(0.0..=self.radius_km).contains(&self.extrapolation_radius_km)
            || !(1_000_000_000..=600_000_000_000).contains(&self.maximum_data_age_nanos)
        {
            return Err(invalid("configuration bounds"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionMeasure {
    Pga,
    Pgv,
}
impl MotionMeasure {
    #[must_use]
    pub const fn units(self) -> &'static str {
        match self {
            Self::Pga => "m/s^2",
            Self::Pgv => "m/s",
        }
    }
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pga => "PGA",
            Self::Pgv => "PGV",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NowcastInput {
    pub site_id: String,
    pub motion: StationMotionObservation,
    pub revision: u64,
    pub payload_sha256: String,
    pub expiry_unix_nanos: i64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NowcastCell {
    /// None is missing support; Some(0) is an actual supported zero.
    pub value_si: Option<f64>,
    pub total_sigma_ln: Option<f64>,
    pub winning_input: Option<usize>,
    pub contributing_inputs: Vec<usize>,
    pub nearest_eligible_input_km: Option<f64>,
    /// Age of the oldest contributing computation-grid sample at publication.
    pub oldest_data_age_nanos: Option<i64>,
    pub clipped: Option<bool>,
    pub extrapolated: bool,
    /// Published conversion scatter is inside MmiEstimate; total MMI uncertainty is unknown.
    pub mmi: Option<MmiEstimate>,
    pub mmi_total_sigma: Option<f64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectMotionNowcast {
    pub schema_version: String,
    pub product_id: String,
    pub revision: u64,
    pub model_id: String,
    pub configuration_sha256: String,
    pub config: NowcastConfig,
    pub measure: MotionMeasure,
    pub session_start_unix_nanos: i64,
    pub available_at_unix_nanos: i64,
    pub expiry_unix_nanos: i64,
    pub inputs: Vec<NowcastInput>,
    pub cells: Vec<NowcastCell>,
    pub include_mmi: bool,
    pub mmi_coefficient_bits_sha256: Option<String>,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_timing: Option<LiveTiming>,
}

impl DirectMotionNowcast {
    pub fn validate(&self) -> Result<(), ProductError> {
        self.config.validate()?;
        if !matches!(self.schema_version.as_str(), SCHEMA | LIVE_SCHEMA)
            || (self.schema_version == LIVE_SCHEMA) != self.live_timing.is_some()
            || self.product_id.is_empty()
            || self.revision == 0
            || self.model_id != MODEL_ID
            || !digest(&self.configuration_sha256)
            || self.available_at_unix_nanos < self.session_start_unix_nanos
            || self.expiry_unix_nanos < self.available_at_unix_nanos
            || self
                .inputs
                .iter()
                .any(|i| i.motion.session_start_utc.unix_nanos() != self.session_start_unix_nanos)
            || !self.experimental
            || self.warning_capability
            || self.qualification != QUALIFICATION
            || self.mmi_coefficient_bits_sha256.as_deref()
                != self
                    .include_mmi
                    .then_some(crate::intensity::WORDEN_BILINEAR_COEFFICIENT_BITS_SHA256)
        {
            return Err(invalid("identity, timing or qualification"));
        }
        if let Some(timing) = &self.live_timing
            && (timing.clock_basis != LIVE_CLOCK_BASIS
                || timing.data_age_qualified
                || timing.completed_monotonic < timing.evaluation_monotonic
                || timing.expiry_monotonic < timing.completed_monotonic
                || timing.completed_utc.unix_nanos() != self.available_at_unix_nanos
                || timing.evaluation_utc.unix_nanos() < self.session_start_unix_nanos
                || i64::try_from(
                    timing.expiry_monotonic.nanos() - timing.completed_monotonic.nanos(),
                )
                .ok()
                .and_then(|remaining| self.available_at_unix_nanos.checked_add(remaining))
                    != Some(self.expiry_unix_nanos))
        {
            return Err(invalid("live clock boundary or qualification"));
        }
        let expected = compute_cells(
            &self.config,
            self.measure,
            self.evaluation_unix_nanos(),
            &self.inputs,
            self.include_mmi,
        )?;
        if self.cells.len() != expected.len()
            || self
                .cells
                .iter()
                .zip(expected)
                .any(|(actual, expected)| !matches_computed_cell(actual, &expected))
        {
            return Err(invalid(
                "values/support/age must match the declared original inputs",
            ));
        }
        Ok(())
    }

    /// Original numerical evaluation time, separate from live completion.
    #[must_use]
    pub fn evaluation_unix_nanos(&self) -> i64 {
        self.live_timing
            .as_ref()
            .map_or(self.available_at_unix_nanos, |t| {
                t.evaluation_utc.unix_nanos()
            })
    }
}

/// Shared producer/reader operator. No source, known sigma, station correction,
/// temporal maximum or correlation-as-independent weighting is invented.
pub fn compute_cells(
    config: &NowcastConfig,
    measure: MotionMeasure,
    now: i64,
    inputs: &[NowcastInput],
    include_mmi: bool,
) -> Result<Vec<NowcastCell>, ProductError> {
    config.validate()?;
    compute_points(
        config,
        measure,
        now,
        inputs,
        include_mmi,
        &config.grid.cell_centers()?,
    )
}

/// Same declared operator at bounded nominal surface points, without grid
/// interpolation. Target elevation/site response and coordinate uncertainty
/// remain outside this conditional calculation.
pub fn compute_points(
    config: &NowcastConfig,
    measure: MotionMeasure,
    now: i64,
    inputs: &[NowcastInput],
    include_mmi: bool,
    points: &[GeoPoint],
) -> Result<Vec<NowcastCell>, ProductError> {
    if points.len() > MAX_CELLS as usize {
        return Err(invalid("target point capacity"));
    }
    for p in points {
        GeoPoint::new(p.latitude_deg(), p.longitude_deg(), p.depth_km())?;
        if p.depth_km() != 0.0 {
            return Err(invalid("nominal target must be a surface coordinate"));
        }
    }
    config.validate()?;
    if inputs.len() > MAX_INPUTS {
        return Err(invalid("input capacity"));
    }
    let mut identities = std::collections::BTreeSet::new();
    let mut eligible = Vec::new();
    let mut groups = std::collections::BTreeMap::<&str, usize>::new();
    for (index, input) in inputs.iter().enumerate() {
        input.motion.validate()?;
        if input.site_id.is_empty()
            || input
                .motion
                .station_id
                .split('.')
                .take(2)
                .collect::<Vec<_>>()
                .join(".")
                != input.site_id
            || input.revision == 0
            || !digest(&input.payload_sha256)
            || input.expiry_unix_nanos < input.motion.available_at_utc.unix_nanos()
            || input.motion.available_at_utc.unix_nanos() > now
            || !identities.insert(&input.motion.observation_id)
        {
            return Err(invalid("input identity, expiry or future availability"));
        }
        let m = match measure {
            MotionMeasure::Pga => &input.motion.pga,
            MotionMeasure::Pgv => &input.motion.pgv,
        };
        let Some((peaks, end, location)) = m
            .peaks
            .as_ref()
            .zip(m.valid_grid_end_exclusive_utc)
            .zip(input.motion.location)
            .map(|((p, e), l)| (p, e, l))
        else {
            continue;
        };
        let last = end
            .unix_nanos()
            .checked_sub(20_000_000)
            .ok_or_else(|| invalid("grid sample time overflow"))?;
        let age = now
            .checked_sub(last)
            .ok_or_else(|| invalid("data age overflow"))?;
        if age < 0 {
            return Err(invalid("future computation-grid sample"));
        }
        if input.expiry_unix_nanos <= now
            || age >= config.maximum_data_age_nanos
            || input.motion.clipped == Some(true)
            || input.motion.amplitude_recommendation == "exclude"
        {
            continue;
        }
        *groups.entry(&input.site_id).or_default() += 1;
        eligible.push((index, peaks.north.max(peaks.east), location, age));
    }
    eligible.retain(|(i, _, _, _)| groups[inputs[*i].site_id.as_str()] == 1);
    let mut cells = Vec::new();
    for site in points {
        let mut cell = NowcastCell {
            value_si: None,
            total_sigma_ln: None,
            winning_input: None,
            contributing_inputs: Vec::new(),
            nearest_eligible_input_km: None,
            oldest_data_age_nanos: None,
            clipped: None,
            extrapolated: true,
            mmi: None,
            mmi_total_sigma: None,
        };
        let mut all_clipping_known = true;
        for &(index, amplitude, location, age) in &eligible {
            let distance = great_circle_km(site, &location);
            cell.nearest_eligible_input_km = Some(
                cell.nearest_eligible_input_km
                    .map_or(distance, |d| d.min(distance)),
            );
            if distance > config.radius_km {
                continue;
            }
            let value = amplitude * distance.max(1.0).powf(-config.decay_exponent);
            if !value.is_finite() {
                return Err(invalid("nonfinite envelope"));
            }
            cell.contributing_inputs.push(index);
            all_clipping_known &= inputs[index].motion.clipped == Some(false);
            cell.oldest_data_age_nanos =
                Some(cell.oldest_data_age_nanos.map_or(age, |old| old.max(age)));
            if cell.value_si.is_none_or(|old| value > old) {
                cell.value_si = Some(value);
                cell.winning_input = Some(index);
            }
        }
        cell.extrapolated = cell
            .nearest_eligible_input_km
            .is_none_or(|d| d > config.extrapolation_radius_km);
        if !cell.contributing_inputs.is_empty() {
            cell.clipped = all_clipping_known.then_some(false);
        }
        if let Some(value) = cell.value_si.filter(|v| *v > 0.0)
            && include_mmi
        {
            cell.mmi = Some(match measure {
                MotionMeasure::Pga => mmi_from_pga(value * 100.0)?,
                MotionMeasure::Pgv => mmi_from_pgv(value * 100.0)?,
            });
        }
        cells.push(cell);
    }
    Ok(cells)
}
fn digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
fn invalid(reason: &'static str) -> ProductError {
    ProductError::invalid("direct motion nowcast", reason)
}
/// Compare an original nowcast cell with the result of the same operator at
/// the target, allowing portable floating-point rounding.
#[must_use]
pub fn matches_computed_cell(actual: &NowcastCell, expected: &NowcastCell) -> bool {
    let same = |a: Option<f64>, b: Option<f64>| match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.is_finite()
                && (a - b).abs()
                    <= 16.0 * f64::EPSILON * a.abs().max(b.abs()).max(f64::MIN_POSITIVE)
        }
        _ => false,
    };
    if !same(actual.value_si, expected.value_si)
        || !same(
            actual.nearest_eligible_input_km,
            expected.nearest_eligible_input_km,
        )
    {
        return false;
    }
    let mut a = actual.clone();
    a.value_si = expected.value_si;
    a.nearest_eligible_input_km = expected.nearest_eligible_input_km;
    match (&actual.mmi, &expected.mmi) {
        (Some(x), Some(y)) if same(Some(x.value), Some(y.value)) => {
            let mut x = x.clone();
            x.value = y.value;
            a.mmi = Some(x);
        }
        (None, None) => {}
        _ => return false,
    }
    a == *expected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ground_motion_v2::{
        MotionInput, MotionMeasurement, MotionPeaks, STATION_MOTION_SCHEMA,
    };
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
            station_id: "XF.FIXTURE.00".to_owned(),
            component_group: "HH".to_owned(),
            location: Some(crate::geometry::GeoPoint::new(35.0, -117.0, 0.0).unwrap()),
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

    fn config() -> NowcastConfig {
        NowcastConfig {
            grid: Grid::new("authored", 34.9, 35.1, -117.1, -116.9, 2, 2).unwrap(),
            radius_km: 60.0,
            decay_exponent: 1.2,
            extrapolation_radius_km: 5.0,
            maximum_data_age_nanos: 1_000_000_000,
        }
    }
    fn input(amplitude: f64) -> NowcastInput {
        NowcastInput {
            site_id: "XF.FIXTURE".to_owned(),
            motion: motion(amplitude),
            revision: 1,
            payload_sha256: "f".repeat(64),
            expiry_unix_nanos: 2_000_000_000,
        }
    }
    #[test]
    fn local_envelope_matches_independent_python_distances_and_horizontal_components() {
        let frozen: serde_json::Value = serde_json::from_str(include_str!(
            "../tests/fixtures/direct-motion-reference.json"
        ))
        .unwrap();
        let cells = compute_cells(
            &config(),
            MotionMeasure::Pga,
            20_000_000,
            &[input(2.0)],
            true,
        )
        .unwrap();
        for (index, cell) in cells.iter().enumerate() {
            let expected = &frozen["cells"][index];
            assert!(
                (cell.value_si.unwrap() - expected["value_si"].as_f64().unwrap()).abs() < 2e-14
            );
            assert!(
                (cell.nearest_eligible_input_km.unwrap()
                    - expected["distance_km"].as_f64().unwrap())
                .abs()
                    < 2e-10
            );
            assert_eq!(cell.contributing_inputs, vec![0]);
            assert_eq!(cell.winning_input, Some(0));
            assert_eq!(cell.oldest_data_age_nanos, Some(20_000_000));
            assert_eq!(cell.total_sigma_ln, None);
            assert_eq!(cell.clipped, None);
            assert_eq!(cell.mmi.as_ref().unwrap().sigma, 0.66);
            assert!(cell.mmi_total_sigma.is_none());
        }
    }

    #[test]
    fn live_nowcast_keeps_evaluation_age_separate_from_completion_and_preserves_legacy() {
        use eew_domain::{MonotonicTimestamp, UtcTimestamp};
        let values = vec![input(2.0)];
        let mut frame = DirectMotionNowcast {
            schema_version: LIVE_SCHEMA.to_owned(),
            product_id: "live.fixture".to_owned(),
            revision: 1,
            model_id: MODEL_ID.to_owned(),
            configuration_sha256: "1".repeat(64),
            config: config(),
            measure: MotionMeasure::Pga,
            session_start_unix_nanos: 0,
            available_at_unix_nanos: 40_000_000,
            expiry_unix_nanos: 2_000_000_000,
            cells: compute_cells(&config(), MotionMeasure::Pga, 20_000_000, &values, false)
                .unwrap(),
            inputs: values,
            include_mmi: false,
            mmi_coefficient_bits_sha256: None,
            experimental: true,
            warning_capability: false,
            qualification: QUALIFICATION.to_owned(),
            live_timing: Some(LiveTiming {
                evaluation_utc: UtcTimestamp::from_unix_nanos(20_000_000).unwrap(),
                completed_utc: UtcTimestamp::from_unix_nanos(40_000_000).unwrap(),
                evaluation_monotonic: MonotonicTimestamp::from_nanos(20_000_000),
                completed_monotonic: MonotonicTimestamp::from_nanos(40_000_000),
                expiry_monotonic: MonotonicTimestamp::from_nanos(2_000_000_000),
                clock_basis: LIVE_CLOCK_BASIS.to_owned(),
                data_age_qualified: false,
            }),
        };
        frame.validate().unwrap();
        assert_eq!(frame.cells[0].oldest_data_age_nanos, Some(20_000_000));
        let mut wrong = frame.clone();
        wrong.live_timing.as_mut().unwrap().data_age_qualified = true;
        assert!(wrong.validate().is_err());
        let mut wrong = frame.clone();
        wrong.schema_version = SCHEMA.to_owned();
        assert!(wrong.validate().is_err());
        let mut wrong = frame.clone();
        wrong.cells[0].oldest_data_age_nanos = Some(40_000_000);
        assert!(wrong.validate().is_err());
        let mut wrong = frame.clone();
        wrong.live_timing.as_mut().unwrap().completed_monotonic =
            MonotonicTimestamp::from_nanos(10);
        assert!(wrong.validate().is_err());
        frame.schema_version = SCHEMA.to_owned();
        frame.live_timing = None;
        frame.available_at_unix_nanos = 20_000_000;
        frame.validate().unwrap();
        assert!(
            serde_json::to_value(frame)
                .unwrap()
                .get("live_timing")
                .is_none()
        );
    }

    #[test]
    fn nominal_points_match_native_cells_and_independent_meridian_attenuation() {
        let cfg = config();
        let inputs = [input(2.0)];
        let centres = cfg.grid.cell_centers().unwrap();
        assert_eq!(
            compute_points(
                &cfg,
                MotionMeasure::Pga,
                20_000_000,
                &inputs,
                true,
                &centres
            )
            .unwrap(),
            compute_cells(&cfg, MotionMeasure::Pga, 20_000_000, &inputs, true).unwrap()
        );
        let points = [
            GeoPoint::new(35.01, -117.0, 0.0).unwrap(),
            GeoPoint::new(35.0, -117.0, 0.0).unwrap(),
        ];
        let cells =
            compute_points(&cfg, MotionMeasure::Pga, 20_000_000, &inputs, true, &points).unwrap();
        let distance = 6371.0088 * (0.01_f64).to_radians();
        assert!((cells[0].value_si.unwrap() - 2.0 * distance.powf(-1.2)).abs() < 2e-12);
        assert_eq!(cells[1].value_si, Some(2.0));
        assert_eq!(cells[1].contributing_inputs, vec![0]);
        assert!(
            compute_points(
                &cfg,
                MotionMeasure::Pga,
                2_000_000_000,
                &inputs,
                true,
                &points
            )
            .unwrap()
            .iter()
            .all(|c| c.value_si.is_none())
        );
        assert!(
            compute_points(
                &cfg,
                MotionMeasure::Pga,
                20_000_000,
                &inputs,
                true,
                &vec![points[0]; MAX_CELLS as usize + 1]
            )
            .is_err()
        );
    }
    #[test]
    fn zero_missing_expired_stale_clipped_unknown_and_ambiguous_sites_remain_distinct() {
        let cfg = config();
        let zero = input(0.0);
        let cells = compute_cells(
            &cfg,
            MotionMeasure::Pgv,
            20_000_000,
            std::slice::from_ref(&zero),
            true,
        )
        .unwrap();
        assert!(
            cells
                .iter()
                .all(|c| c.value_si == Some(0.0) && c.mmi.is_none() && c.total_sigma_ln.is_none())
        );
        for now in [1_000_000_000, 2_000_000_000] {
            assert!(
                compute_cells(
                    &cfg,
                    MotionMeasure::Pga,
                    now,
                    std::slice::from_ref(&zero),
                    false
                )
                .unwrap()
                .iter()
                .all(|c| c.value_si.is_none())
            );
        }
        let mut clipped = zero.clone();
        clipped.motion.clipped = Some(true);
        let mut excluded = zero.clone();
        excluded.motion.amplitude_recommendation = "exclude".to_owned();
        let mut missing = zero.clone();
        missing.motion.location = None;
        let mut unavailable = zero.clone();
        assert!(unavailable.motion.location.is_some());
        unavailable.motion.inputs.clear();
        unavailable.motion.input_unit = None;
        unavailable.motion.core_signal_group_delay_nanos = None;
        for measurement in [&mut unavailable.motion.pga, &mut unavailable.motion.pgv] {
            measurement.peaks = None;
            measurement.unavailable_reason = Some("no_canonical_input".to_owned());
            measurement.valid_grid_start_utc = None;
            measurement.valid_grid_end_exclusive_utc = None;
            measurement.valid_sample_count = 0;
        }
        for refused in [clipped, excluded, missing, unavailable] {
            assert!(
                compute_cells(&cfg, MotionMeasure::Pga, 20_000_000, &[refused], false)
                    .unwrap()
                    .iter()
                    .all(|c| c.value_si.is_none() && c.contributing_inputs.is_empty())
            );
        }
        let mut duplicate = zero.clone();
        duplicate.motion.observation_id = "other.instrument".to_owned();
        duplicate.motion.component_group = "BH".to_owned();
        assert!(
            compute_cells(
                &cfg,
                MotionMeasure::Pga,
                20_000_000,
                &[zero, duplicate],
                false
            )
            .unwrap()
            .iter()
            .all(|c| c.value_si.is_none())
        );
        let mut distant = config();
        distant.radius_km = 1.0;
        distant.extrapolation_radius_km = 1.0;
        let cells = compute_cells(
            &distant,
            MotionMeasure::Pga,
            20_000_000,
            &[input(2.0)],
            false,
        )
        .unwrap();
        assert!(cells.iter().all(|c| c.value_si.is_none()
            && c.nearest_eligible_input_km.is_some()
            && c.extrapolated));
    }
    #[test]
    fn oldest_contributor_is_retained_without_independence_weighting_and_invalid_bindings_fail() {
        let first = input(2.0);
        let mut second = input(1.0);
        second.site_id = "XF.OTHER".to_owned();
        second.motion.station_id = "XF.OTHER.00".to_owned();
        second.motion.observation_id = "motion.other".to_owned();
        second.motion.pga.valid_grid_start_utc =
            Some(UtcTimestamp::from_unix_nanos(10_000_000).unwrap());
        second.motion.pga.valid_grid_end_exclusive_utc =
            Some(UtcTimestamp::from_unix_nanos(30_000_000).unwrap());
        let cells = compute_cells(
            &config(),
            MotionMeasure::Pga,
            20_000_000,
            &[first, second],
            false,
        )
        .unwrap();
        assert!(
            cells
                .iter()
                .all(|c| c.oldest_data_age_nanos == Some(20_000_000)
                    && c.contributing_inputs == [0, 1]
                    && c.winning_input == Some(0))
        );
        let mut bad = input(1.0);
        bad.site_id = "incorrect".to_owned();
        assert!(compute_cells(&config(), MotionMeasure::Pga, 20_000_000, &[bad], false).is_err());
        assert!(compute_cells(&config(), MotionMeasure::Pga, 0, &[input(1.0)], false).is_err());
        let mut cfg = config();
        cfg.maximum_data_age_nanos = 0;
        assert!(cfg.validate().is_err());
        let mut cfg = config();
        cfg.grid = Grid::new("excessive", 34.0, 36.0, -118.0, -116.0, 33, 33).unwrap();
        assert!(cfg.validate().is_err());
    }
}
