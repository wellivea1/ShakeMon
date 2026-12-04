//! Independent, finite-window development PGA/PGV from canonical physical frames.
//!
//! Native peaks and explicit causal FIR conversions remain separate. The fixed
//! 50 Hz kernels approximate differentiation/integration only in 0.5–20 Hz. Full
//! valid history is required; no integration constant or zero prehistory is
//! presented as observed motion. These are band-limited development measurements.

use std::collections::{BTreeMap, VecDeque};

use eew_domain::{ContentHash, UtcTimestamp};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    CanonicalZneVector, ComponentGroupKey, DetectorInputFrame, HealthUseRecommendation,
    PhysicalUnit, ResponseCorrectionProfile,
};

mod coefficients;
#[cfg(test)]
mod tests;
mod vertical;
mod vertical_lane;

pub use vertical::{
    VERTICAL_MOTION_IDENTITY, VerticalMotionFrame, VerticalMotionObserver,
    VerticalMotionUnavailable, VerticalWindowMotion,
};
pub use vertical_lane::{
    MAX_RECENT_VERTICAL_WINDOWS, VerticalLaneCounters, VerticalLaneError, VerticalMotionLane,
    VerticalMotionWindow,
};

pub const STATION_MOTION_IDENTITY: &str = "eew-core/causal-band-limited-station-motion/1";
pub const MOTION_SAMPLE_RATE_HZ: u32 = 50;
const SAMPLE_NANOS: i64 = 20_000_000;

/// Absolute component peaks and peaks of simultaneous vector norms.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct MotionPeaks {
    pub z_up: f64,
    pub north: f64,
    pub east: f64,
    pub horizontal_vector: f64,
    pub three_component_vector: f64,
}

impl MotionPeaks {
    fn observe(&mut self, vector: CanonicalZneVector) -> Result<(), StationMotionError> {
        let horizontal = vector.north.hypot(vector.east);
        let combined = vector.z_up.hypot(horizontal);
        if !combined.is_finite() {
            return Err(StationMotionError::NonFinite);
        }
        self.z_up = self.z_up.max(vector.z_up.abs());
        self.north = self.north.max(vector.north.abs());
        self.east = self.east.max(vector.east.abs());
        self.horizontal_vector = self.horizontal_vector.max(horizontal);
        self.three_component_vector = self.three_component_vector.max(combined);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionUnavailable {
    CanonicalInputUnavailable,
    UnsupportedBasis,
    AmplitudeExcluded,
    NoValidSamples,
    ConversionWarmup,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionReset {
    Initial,
    InputUnavailable,
    AmplitudeExcluded,
    BasisChanged,
    Gap,
    Overlap,
    InvalidPrefix,
}

/// One measurement window on the upstream computation grid, with its delay.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WindowMotion {
    pub unit: PhysicalUnit,
    pub peaks: Option<MotionPeaks>,
    pub unavailable: Option<MotionUnavailable>,
    pub valid_grid_start_utc: Option<UtcTimestamp>,
    pub valid_grid_end_exclusive_utc: Option<UtcTimestamp>,
    pub valid_sample_count: usize,
    pub method: &'static str,
    pub conversion_delay_nanos: u64,
    pub conversion_history_samples: usize,
    pub coefficient_bits_sha256: Option<ContentHash>,
}

impl WindowMotion {
    fn unavailable(unit: PhysicalUnit, reason: MotionUnavailable) -> Self {
        Self {
            unit,
            peaks: None,
            unavailable: Some(reason),
            valid_grid_start_utc: None,
            valid_grid_end_exclusive_utc: None,
            valid_sample_count: 0,
            method: "unavailable",
            conversion_delay_nanos: 0,
            conversion_history_samples: 0,
            coefficient_bits_sha256: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StationMotionFrame {
    pub pga: WindowMotion,
    pub pgv: WindowMotion,
    pub reset: Option<MotionReset>,
}

impl StationMotionFrame {
    fn unavailable(reason: MotionUnavailable, reset: MotionReset) -> Self {
        Self {
            pga: WindowMotion::unavailable(PhysicalUnit::MetresPerSecondSquared, reason),
            pgv: WindowMotion::unavailable(PhysicalUnit::MetresPerSecond, reason),
            reset: Some(reset),
        }
    }
}

#[derive(Debug, Error, PartialEq)]
pub enum StationMotionError {
    #[error("station motion group capacity must be between 1 and 2048")]
    InvalidCapacity,
    #[error("station motion group capacity exhausted")]
    Capacity,
    #[error(
        "station motion grid regressed: previous window {previous_window} ended at {previous_end}; observed window {observed_window} starts at {observed_start}"
    )]
    Backwards {
        previous_window: i64,
        observed_window: i64,
        previous_end: i64,
        observed_start: i64,
    },
    #[error("station motion input grid/validity was inconsistent or overflowed")]
    InvalidGrid,
    #[error("station motion valid input or output was non-finite")]
    NonFinite,
    #[error("station motion basis could not be serialized: {0}")]
    Basis(String),
}

#[derive(Clone, Debug)]
struct Stream {
    basis: Vec<u8>,
    end: UtcTimestamp,
    window_index: i64,
    history: VecDeque<CanonicalZneVector>,
}

/// Bounded scientific state independent of candidates, picks and sources.
#[derive(Clone, Debug)]
pub struct StationMotionObserver {
    response_profile: ResponseCorrectionProfile,
    maximum_groups: usize,
    streams: BTreeMap<ComponentGroupKey, Stream>,
}

impl StationMotionObserver {
    /// Identity of actual fixed kernel bits and the declared conversion scope.
    #[must_use]
    pub fn kernel_identity() -> ContentHash {
        let mut hash = Sha256::new();
        hash.update(STATION_MOTION_IDENTITY.as_bytes());
        hash.update(MOTION_SAMPLE_RATE_HZ.to_le_bytes());
        hash.update(coefficient_hash(&coefficients::DIFFERENTIATE).as_bytes());
        hash.update(coefficient_hash(&coefficients::INTEGRATE).as_bytes());
        ContentHash::from_bytes(hash.finalize().into())
    }

    pub fn new(maximum_groups: usize) -> Result<Self, StationMotionError> {
        Self::with_expected_response(
            maximum_groups,
            ResponseCorrectionProfile::CompensatedAnchorV5,
        )
    }

    /// Observes only canonical frames from the explicitly selected /6 correction.
    pub fn for_nyquist_regularized_response(
        maximum_groups: usize,
    ) -> Result<Self, StationMotionError> {
        Self::with_expected_response(
            maximum_groups,
            ResponseCorrectionProfile::NyquistRegularizedV6,
        )
    }

    /// Observes only canonical frames from the explicitly selected /7 correction.
    pub fn for_delay_search_response(maximum_groups: usize) -> Result<Self, StationMotionError> {
        Self::with_expected_response(
            maximum_groups,
            ResponseCorrectionProfile::CompensatedDelaySearchV7,
        )
    }

    /// Observes canonical frames from the experimental archived RPV correction.
    pub fn for_rpv_phase_slope_response(maximum_groups: usize) -> Result<Self, StationMotionError> {
        Self::with_expected_response(
            maximum_groups,
            ResponseCorrectionProfile::RpvPhaseSlopeDevelopment,
        )
    }

    /// Observes canonical frames from the experimental archived PDR correction.
    pub fn for_pdr_fixed_response(maximum_groups: usize) -> Result<Self, StationMotionError> {
        Self::with_expected_response(
            maximum_groups,
            ResponseCorrectionProfile::PdrFixedDevelopment,
        )
    }

    fn with_expected_response(
        maximum_groups: usize,
        response_profile: ResponseCorrectionProfile,
    ) -> Result<Self, StationMotionError> {
        if !(1..=2048).contains(&maximum_groups) {
            return Err(StationMotionError::InvalidCapacity);
        }
        Ok(Self {
            response_profile,
            maximum_groups,
            streams: BTreeMap::new(),
        })
    }

    /// Discards all causal histories while preserving the selected input contract.
    pub fn reset_all(&mut self) {
        self.streams.clear();
    }

    /// Clears only the named instrument's conversion history.
    pub fn reset(&mut self, group: &ComponentGroupKey) {
        let _removed = self.streams.remove(group);
    }

    /// Computes a frame before adopting its state. Failed input leaves state intact.
    pub fn observe(
        &mut self,
        frame: &DetectorInputFrame,
    ) -> Result<StationMotionFrame, StationMotionError> {
        let group = &frame.component_window().summary().group;
        let input = match admit_response(frame, self.response_profile)? {
            PhysicalAdmission::Ready(input) => input,
            PhysicalAdmission::Unavailable { reason, reset } => {
                self.reset(group);
                return Ok(StationMotionFrame::unavailable(reason, reset));
            }
        };
        let PhysicalInput {
            canonical,
            first,
            start,
            end,
            basis,
        } = input;
        let values = canonical.values();
        if !self.streams.contains_key(group) && self.streams.len() >= self.maximum_groups {
            return Err(StationMotionError::Capacity);
        }
        let mut reset;
        let mut state = match self.streams.get(group) {
            Some(previous) => {
                let mut next = previous.clone();
                reset = continuity(
                    previous,
                    &basis,
                    start,
                    canonical.basis().input_window_index,
                )?;
                if reset.is_some() {
                    next.history.clear();
                }
                next
            }
            None => {
                reset = Some(MotionReset::Initial);
                Stream {
                    basis: basis.clone(),
                    end: start,
                    window_index: canonical.basis().input_window_index,
                    history: VecDeque::new(),
                }
            }
        };
        if first > 0 || frame.orientation().summary().upstream_reset_channels > 0 {
            state.history.clear();
            reset = Some(MotionReset::InvalidPrefix);
        }
        let integrate = canonical.unit() == PhysicalUnit::MetresPerSecondSquared;
        let kernel = if integrate {
            coefficients::INTEGRATE.as_slice()
        } else {
            coefficients::DIFFERENTIATE.as_slice()
        };
        let mut native = MotionPeaks::default();
        let mut converted = MotionPeaks::default();
        let mut converted_first = None;
        for (index, vector) in values.iter().copied().enumerate().skip(first) {
            native.observe(vector)?;
            if let Some(output) = convert(&mut state.history, vector, kernel)? {
                converted.observe(output)?;
                let _first = converted_first.get_or_insert(index);
            }
        }
        let native = WindowMotion {
            unit: canonical.unit(),
            peaks: Some(native),
            unavailable: None,
            valid_grid_start_utc: Some(grid_time(start, first)?),
            valid_grid_end_exclusive_utc: Some(end),
            valid_sample_count: values.len() - first,
            method: "native-canonical-absolute-and-vector-peaks/1",
            conversion_delay_nanos: 0,
            conversion_history_samples: 1,
            coefficient_bits_sha256: None,
        };
        let converted_unit = if integrate {
            PhysicalUnit::MetresPerSecond
        } else {
            PhysicalUnit::MetresPerSecondSquared
        };
        let mut transformed =
            WindowMotion::unavailable(converted_unit, MotionUnavailable::ConversionWarmup);
        transformed.method = if integrate {
            "bounded-zero-dc-causal-fir-integration-50hz/1"
        } else {
            "bounded-causal-fir-differentiation-50hz/1"
        };
        transformed.conversion_history_samples = kernel.len();
        transformed.conversion_delay_nanos = u64::try_from((kernel.len() - 1) / 2)
            .map_err(|_| StationMotionError::InvalidGrid)?
            * 20_000_000;
        transformed.coefficient_bits_sha256 = Some(coefficient_hash(kernel));
        if let Some(index) = converted_first {
            transformed.peaks = Some(converted);
            transformed.unavailable = None;
            transformed.valid_grid_start_utc = Some(grid_time(start, index)?);
            transformed.valid_grid_end_exclusive_utc = Some(end);
            transformed.valid_sample_count = values.len() - index;
        }
        state.end = end;
        state.window_index = canonical.basis().input_window_index;
        state.basis = basis;
        let _previous = self.streams.insert(group.clone(), state);
        let (pga, pgv) = if integrate {
            (native, transformed)
        } else {
            (transformed, native)
        };
        Ok(StationMotionFrame { pga, pgv, reset })
    }
}

pub(crate) struct PhysicalInput<'a> {
    pub canonical: &'a crate::CanonicalZneSamples,
    pub first: usize,
    pub start: UtcTimestamp,
    pub end: UtcTimestamp,
    pub basis: Vec<u8>,
}

pub(crate) enum PhysicalAdmission<'a> {
    Ready(PhysicalInput<'a>),
    Unavailable {
        reason: MotionUnavailable,
        reset: MotionReset,
    },
}

/// Shared admission for the finite-history physical consumers.
pub(crate) fn admit_response(
    frame: &DetectorInputFrame,
    expected: ResponseCorrectionProfile,
) -> Result<PhysicalAdmission<'_>, StationMotionError> {
    let Some(canonical) = frame.canonical() else {
        return Ok(PhysicalAdmission::Unavailable {
            reason: MotionUnavailable::CanonicalInputUnavailable,
            reset: MotionReset::InputUnavailable,
        });
    };
    let passband = frame.response_correction().summary().config;
    if !matches!(
        canonical.unit(),
        PhysicalUnit::MetresPerSecond | PhysicalUnit::MetresPerSecondSquared
    ) || canonical.basis().target_sample_rate_hz != MOTION_SAMPLE_RATE_HZ
        || !canonical.basis().response_removed
        || frame.response_correction().summary().correction_identity != expected.identity()
        || passband.high_pass_hz() != 0.5
        || passband.low_pass_hz() != 20.0
    {
        return Ok(PhysicalAdmission::Unavailable {
            reason: MotionUnavailable::UnsupportedBasis,
            reset: MotionReset::InputUnavailable,
        });
    }
    if frame
        .response_correction()
        .summary()
        .health_assessed_window
        .station_health
        .amplitude_recommendation
        == HealthUseRecommendation::Exclude
    {
        return Ok(PhysicalAdmission::Unavailable {
            reason: MotionUnavailable::AmplitudeExcluded,
            reset: MotionReset::AmplitudeExcluded,
        });
    }
    let Some(first) = canonical.validity().valid_from_output_sample_index else {
        return Ok(PhysicalAdmission::Unavailable {
            reason: MotionUnavailable::NoValidSamples,
            reset: MotionReset::InputUnavailable,
        });
    };
    let values = canonical.values();
    let start = canonical
        .output_start_utc()
        .ok_or(StationMotionError::InvalidGrid)?;
    let end = canonical
        .output_end_exclusive_utc()
        .ok_or(StationMotionError::InvalidGrid)?;
    if first >= values.len()
        || canonical.validity().valid_sample_count != values.len() - first
        || grid_time(start, values.len())? != end
    {
        return Err(StationMotionError::InvalidGrid);
    }
    for vector in &values[first..] {
        if !vector.z_up.is_finite() || !vector.north.is_finite() || !vector.east.is_finite() {
            return Err(StationMotionError::NonFinite);
        }
    }
    let basis = serde_json::to_vec(&(
        canonical.unit(),
        canonical.basis().target_sample_rate_hz,
        canonical.basis().signal_group_delay_nanos,
        frame.summary().instrument_residual_delay_nanos,
        frame.summary().pipeline_identity,
        passband,
        canonical.basis().config,
        (
            canonical.basis().input_grid_phase_nanos,
            canonical.basis().output_grid_phase_nanos,
            canonical.basis().timing_precision_basis,
            canonical.basis().timing_quantum_nanos,
        ),
        canonical
            .basis()
            .inputs
            .iter()
            .map(|input| {
                (
                    &input.canonical_source,
                    input.metadata_epoch_sha256,
                    input.response_sha256,
                    input.direction_cosines_zne,
                )
            })
            .collect::<Vec<_>>(),
    ))
    .map_err(|error| StationMotionError::Basis(error.to_string()))?;
    Ok(PhysicalAdmission::Ready(PhysicalInput {
        canonical,
        first,
        start,
        end,
        basis,
    }))
}

fn continuity(
    previous: &Stream,
    basis: &[u8],
    start: UtcTimestamp,
    index: i64,
) -> Result<Option<MotionReset>, StationMotionError> {
    // Declared processing-window order is distinct from retained source UTC.
    // A later window can overlap by a timestamp-quantum/phase change. Preserve
    // its original UTC, clear only this group's history, and require warmup.
    if index <= previous.window_index {
        return Err(StationMotionError::Backwards {
            previous_window: previous.window_index,
            observed_window: index,
            previous_end: previous.end.unix_nanos(),
            observed_start: start.unix_nanos(),
        });
    }
    Ok(if previous.basis != basis {
        Some(MotionReset::BasisChanged)
    } else if start > previous.end {
        Some(MotionReset::Gap)
    } else if start < previous.end {
        Some(MotionReset::Overlap)
    } else {
        None
    })
}

pub(crate) fn grid_time(
    start: UtcTimestamp,
    index: usize,
) -> Result<UtcTimestamp, StationMotionError> {
    let offset = i64::try_from(index)
        .ok()
        .and_then(|n| n.checked_mul(SAMPLE_NANOS))
        .ok_or(StationMotionError::InvalidGrid)?;
    let nanos = start
        .unix_nanos()
        .checked_add(offset)
        .ok_or(StationMotionError::InvalidGrid)?;
    UtcTimestamp::from_unix_nanos(nanos).map_err(|_| StationMotionError::InvalidGrid)
}

pub(crate) fn coefficient_hash(kernel: &[f64]) -> ContentHash {
    let mut hash = Sha256::new();
    for value in kernel {
        hash.update(value.to_bits().to_le_bytes());
    }
    ContentHash::from_bytes(hash.finalize().into())
}

pub(crate) fn convert(
    history: &mut VecDeque<CanonicalZneVector>,
    vector: CanonicalZneVector,
    kernel: &[f64],
) -> Result<Option<CanonicalZneVector>, StationMotionError> {
    history.push_back(vector);
    if history.len() > kernel.len() {
        let _old = history.pop_front();
    }
    if history.len() < kernel.len() {
        return Ok(None);
    }
    let mut output = CanonicalZneVector {
        z_up: 0.0,
        north: 0.0,
        east: 0.0,
    };
    for (value, coefficient) in history.iter().rev().zip(kernel) {
        output.z_up += value.z_up * coefficient;
        output.north += value.north * coefficient;
        output.east += value.east * coefficient;
    }
    if !output.z_up.is_finite() || !output.north.is_finite() || !output.east.is_finite() {
        return Err(StationMotionError::NonFinite);
    }
    Ok(Some(output))
}
