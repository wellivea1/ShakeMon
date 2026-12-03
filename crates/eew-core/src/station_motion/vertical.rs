//! Vertical-only finite-window development PGA/PGV (ADR-0114 stage 1).
//!
//! A dedicated consumer of the shared detector-input front end for one
//! declared vertical channel. Canonical rotation needs three components, so
//! this reads the response-corrected, resampled channel directly and never
//! fills a north or east axis. Peaks are labelled `vertical_only`: vertical
//! motion understates horizontal shaking, and no intensity, site decision or
//! horizontal equivalent is derived from them here.
//!
//! The fixed 50 Hz kernels, band, health exclusion, full-history warmup and
//! continuity rules are those of the three-component observer, which this
//! module does not change.

use std::collections::{BTreeMap, VecDeque};

use eew_domain::{ContentHash, UtcTimestamp};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{
    MOTION_SAMPLE_RATE_HZ, MotionReset, StationMotionError, coefficient_hash, coefficients,
    grid_time,
};
use crate::{
    CausalResamplingAvailability, ComponentBasis, ComponentGroupKey, ComponentOrientationClass,
    DetectorInputFrame, HealthUseRecommendation, PhysicalUnit, ResamplingContinuity,
    ResponseCorrectionProfile,
};

pub const VERTICAL_MOTION_IDENTITY: &str = "eew-core/causal-band-limited-vertical-motion/1";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerticalMotionUnavailable {
    /// The frame does not hold exactly one channel.
    NotSingleChannel,
    /// Admitted StationXML geometry is not vertical within the assembly tolerance.
    OrientationNotVertical,
    ResampledInputUnavailable,
    UnsupportedBasis,
    AmplitudeExcluded,
    NoValidSamples,
    ConversionWarmup,
}

/// One vertical measurement window on the upstream computation grid.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VerticalWindowMotion {
    pub unit: PhysicalUnit,
    /// Absolute peak of the declared vertical channel. Never a horizontal,
    /// vector or converted-to-horizontal value.
    pub vertical_peak: Option<f64>,
    pub unavailable: Option<VerticalMotionUnavailable>,
    pub valid_grid_start_utc: Option<UtcTimestamp>,
    pub valid_grid_end_exclusive_utc: Option<UtcTimestamp>,
    pub valid_sample_count: usize,
    pub method: &'static str,
    pub conversion_delay_nanos: u64,
    pub conversion_history_samples: usize,
    pub coefficient_bits_sha256: Option<ContentHash>,
}

impl VerticalWindowMotion {
    fn unavailable(unit: PhysicalUnit, reason: VerticalMotionUnavailable) -> Self {
        Self {
            unit,
            vertical_peak: None,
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
pub struct VerticalMotionFrame {
    /// Always [`ComponentBasis::VerticalOnly`].
    pub component_basis: ComponentBasis,
    pub canonical_source: Option<String>,
    pub declared_azimuth_degrees: Option<f64>,
    pub declared_dip_degrees: Option<f64>,
    pub pga: VerticalWindowMotion,
    pub pgv: VerticalWindowMotion,
    pub reset: Option<MotionReset>,
}

impl VerticalMotionFrame {
    fn unavailable(
        identity: Option<(&str, f64, f64)>,
        reason: VerticalMotionUnavailable,
        reset: MotionReset,
    ) -> Self {
        Self {
            component_basis: ComponentBasis::VerticalOnly,
            canonical_source: identity.map(|(source, _, _)| source.to_owned()),
            declared_azimuth_degrees: identity.map(|(_, azimuth, _)| azimuth),
            declared_dip_degrees: identity.map(|(_, _, dip)| dip),
            pga: VerticalWindowMotion::unavailable(PhysicalUnit::MetresPerSecondSquared, reason),
            pgv: VerticalWindowMotion::unavailable(PhysicalUnit::MetresPerSecond, reason),
            reset: Some(reset),
        }
    }
}

#[derive(Clone, Debug)]
struct VerticalStream {
    basis: Vec<u8>,
    end: UtcTimestamp,
    window_index: i64,
    history: VecDeque<f64>,
}

/// Bounded vertical-only state, independent of candidates, picks and sources.
#[derive(Clone, Debug)]
pub struct VerticalMotionObserver {
    response_profile: ResponseCorrectionProfile,
    maximum_groups: usize,
    streams: BTreeMap<ComponentGroupKey, VerticalStream>,
}

impl VerticalMotionObserver {
    /// Identity of the fixed kernel bits under the vertical-only scope.
    #[must_use]
    pub fn kernel_identity() -> ContentHash {
        let mut hash = Sha256::new();
        hash.update(VERTICAL_MOTION_IDENTITY.as_bytes());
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

    /// Observes only frames from the explicitly selected /6 correction.
    pub fn for_nyquist_regularized_response(
        maximum_groups: usize,
    ) -> Result<Self, StationMotionError> {
        Self::with_expected_response(
            maximum_groups,
            ResponseCorrectionProfile::NyquistRegularizedV6,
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

    pub fn reset_all(&mut self) {
        self.streams.clear();
    }

    pub fn reset(&mut self, group: &ComponentGroupKey) {
        let _removed = self.streams.remove(group);
    }

    /// Computes a frame before adopting its state. Failed input leaves state intact.
    pub fn observe(
        &mut self,
        frame: &DetectorInputFrame,
    ) -> Result<VerticalMotionFrame, StationMotionError> {
        let group = &frame.component_window().summary().group;
        let input = match admit_vertical(frame, self.response_profile)? {
            VerticalAdmission::Ready(input) => input,
            VerticalAdmission::Unavailable {
                identity,
                reason,
                reset,
            } => {
                self.reset(group);
                let identity = identity
                    .as_ref()
                    .map(|(source, azimuth, dip)| (source.as_str(), *azimuth, *dip));
                return Ok(VerticalMotionFrame::unavailable(identity, reason, reset));
            }
        };
        if !self.streams.contains_key(group) && self.streams.len() >= self.maximum_groups {
            return Err(StationMotionError::Capacity);
        }
        let mut reset;
        let mut state = match self.streams.get(group) {
            Some(previous) => {
                let mut next = previous.clone();
                reset = continuity(previous, &input.basis, input.start, input.window_index)?;
                if reset.is_some() {
                    next.history.clear();
                }
                next
            }
            None => {
                reset = Some(MotionReset::Initial);
                VerticalStream {
                    basis: input.basis.clone(),
                    end: input.start,
                    window_index: input.window_index,
                    history: VecDeque::new(),
                }
            }
        };
        if input.first > 0 || input.upstream_reset {
            state.history.clear();
            reset = Some(MotionReset::InvalidPrefix);
        }
        let integrate = input.unit == PhysicalUnit::MetresPerSecondSquared;
        let kernel = if integrate {
            coefficients::INTEGRATE.as_slice()
        } else {
            coefficients::DIFFERENTIATE.as_slice()
        };
        let mut native = 0.0_f64;
        let mut converted = 0.0_f64;
        let mut converted_first = None;
        for (index, value) in input.values.iter().copied().enumerate().skip(input.first) {
            native = native.max(value.abs());
            if let Some(output) = convert(&mut state.history, value, kernel)? {
                converted = converted.max(output.abs());
                let _first = converted_first.get_or_insert(index);
            }
        }
        let count = input.values.len();
        let native = VerticalWindowMotion {
            unit: input.unit,
            vertical_peak: Some(native),
            unavailable: None,
            valid_grid_start_utc: Some(grid_time(input.start, input.first)?),
            valid_grid_end_exclusive_utc: Some(input.end),
            valid_sample_count: count - input.first,
            method: "native-vertical-absolute-peak/1",
            conversion_delay_nanos: 0,
            conversion_history_samples: 1,
            coefficient_bits_sha256: None,
        };
        let converted_unit = if integrate {
            PhysicalUnit::MetresPerSecond
        } else {
            PhysicalUnit::MetresPerSecondSquared
        };
        let mut transformed = VerticalWindowMotion::unavailable(
            converted_unit,
            VerticalMotionUnavailable::ConversionWarmup,
        );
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
            transformed.vertical_peak = Some(converted);
            transformed.unavailable = None;
            transformed.valid_grid_start_utc = Some(grid_time(input.start, index)?);
            transformed.valid_grid_end_exclusive_utc = Some(input.end);
            transformed.valid_sample_count = count - index;
        }
        state.end = input.end;
        state.window_index = input.window_index;
        state.basis = input.basis;
        let _previous = self.streams.insert(group.clone(), state);
        let (pga, pgv) = if integrate {
            (native, transformed)
        } else {
            (transformed, native)
        };
        Ok(VerticalMotionFrame {
            component_basis: ComponentBasis::VerticalOnly,
            canonical_source: Some(input.source),
            declared_azimuth_degrees: Some(input.azimuth),
            declared_dip_degrees: Some(input.dip),
            pga,
            pgv,
            reset,
        })
    }
}

struct VerticalInput<'a> {
    source: String,
    azimuth: f64,
    dip: f64,
    unit: PhysicalUnit,
    values: &'a [f64],
    first: usize,
    start: UtcTimestamp,
    end: UtcTimestamp,
    window_index: i64,
    upstream_reset: bool,
    basis: Vec<u8>,
}

enum VerticalAdmission<'a> {
    Ready(VerticalInput<'a>),
    Unavailable {
        identity: Option<(String, f64, f64)>,
        reason: VerticalMotionUnavailable,
        reset: MotionReset,
    },
}

fn admit_vertical(
    frame: &DetectorInputFrame,
    expected: ResponseCorrectionProfile,
) -> Result<VerticalAdmission<'_>, StationMotionError> {
    let unavailable = |identity, reason, reset| {
        Ok(VerticalAdmission::Unavailable {
            identity,
            reason,
            reset,
        })
    };
    let components = &frame.component_window().summary().components;
    let channels = frame.resampling().channels();
    let summaries = &frame.resampling().summary().channels;
    if components.len() != 1 || channels.len() != 1 || summaries.len() != 1 {
        return unavailable(
            None,
            VerticalMotionUnavailable::NotSingleChannel,
            MotionReset::InputUnavailable,
        );
    }
    let component = &components[0];
    let summary = &summaries[0];
    if summary.canonical_source != component.normalization.canonical_source {
        return Err(StationMotionError::InvalidGrid);
    }
    let identity = Some((
        summary.canonical_source.clone(),
        component.azimuth_degrees,
        component.dip_degrees,
    ));
    if component.orientation_class != ComponentOrientationClass::Vertical {
        return unavailable(
            identity,
            VerticalMotionUnavailable::OrientationNotVertical,
            MotionReset::InputUnavailable,
        );
    }
    let (Some(samples), CausalResamplingAvailability::Available { .. }) =
        (channels[0].resampled(), &summary.availability)
    else {
        return unavailable(
            identity,
            VerticalMotionUnavailable::ResampledInputUnavailable,
            MotionReset::InputUnavailable,
        );
    };
    let correction = frame.response_correction().summary();
    let passband = correction.config;
    let basis = samples.basis();
    if !matches!(
        samples.unit(),
        PhysicalUnit::MetresPerSecond | PhysicalUnit::MetresPerSecondSquared
    ) || basis.design.target_sample_rate_hz != MOTION_SAMPLE_RATE_HZ
        || !basis.response_removed
        || correction.correction_identity != expected.identity()
        || passband.high_pass_hz() != 0.5
        || passband.low_pass_hz() != 20.0
    {
        return unavailable(
            identity,
            VerticalMotionUnavailable::UnsupportedBasis,
            MotionReset::InputUnavailable,
        );
    }
    if correction
        .health_assessed_window
        .station_health
        .amplitude_recommendation
        == HealthUseRecommendation::Exclude
    {
        return unavailable(
            identity,
            VerticalMotionUnavailable::AmplitudeExcluded,
            MotionReset::AmplitudeExcluded,
        );
    }
    let Some(first) = summary
        .validity
        .as_ref()
        .and_then(|validity| validity.valid_from_output_sample_index)
    else {
        return unavailable(
            identity,
            VerticalMotionUnavailable::NoValidSamples,
            MotionReset::InputUnavailable,
        );
    };
    let values = samples.values();
    let start = samples
        .output_start_utc()
        .ok_or(StationMotionError::InvalidGrid)?;
    let end = samples
        .output_end_exclusive_utc()
        .ok_or(StationMotionError::InvalidGrid)?;
    if first >= values.len() || grid_time(start, values.len())? != end {
        return Err(StationMotionError::InvalidGrid);
    }
    if values[first..].iter().any(|value| !value.is_finite()) {
        return Err(StationMotionError::NonFinite);
    }
    let encoded = serde_json::to_vec(&(
        ComponentBasis::VerticalOnly,
        samples.unit(),
        basis.design.target_sample_rate_hz,
        basis.design.signal_group_delay_nanos,
        frame.summary().instrument_residual_delay_nanos,
        frame.summary().pipeline_identity,
        passband,
        basis.config,
        (
            basis.input_grid_phase_nanos,
            basis.output_grid_phase_nanos,
            basis.timing_precision_basis,
            basis.timing_quantum_nanos,
        ),
        (
            &summary.canonical_source,
            &component.normalization.metadata_epoch_sha256,
            &component.normalization.response_sha256,
            component.azimuth_degrees,
            component.dip_degrees,
        ),
    ))
    .map_err(|error| StationMotionError::Basis(error.to_string()))?;
    let (source, azimuth, dip) = identity.ok_or(StationMotionError::InvalidGrid)?;
    Ok(VerticalAdmission::Ready(VerticalInput {
        source,
        azimuth,
        dip,
        unit: samples.unit(),
        values,
        first,
        start,
        end,
        window_index: basis.input_window_index,
        upstream_reset: matches!(summary.continuity, ResamplingContinuity::Reset { .. }),
        basis: encoded,
    }))
}

fn continuity(
    previous: &VerticalStream,
    basis: &[u8],
    start: UtcTimestamp,
    index: i64,
) -> Result<Option<MotionReset>, StationMotionError> {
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

/// The three-component z-axis arithmetic on one scalar channel, in the same
/// summation order, so identical inputs give identical bits.
fn convert(
    history: &mut VecDeque<f64>,
    value: f64,
    kernel: &[f64],
) -> Result<Option<f64>, StationMotionError> {
    history.push_back(value);
    if history.len() > kernel.len() {
        let _old = history.pop_front();
    }
    if history.len() < kernel.len() {
        return Ok(None);
    }
    let mut output = 0.0;
    for (value, coefficient) in history.iter().rev().zip(kernel) {
        output += value * coefficient;
    }
    if !output.is_finite() {
        return Err(StationMotionError::NonFinite);
    }
    Ok(Some(output))
}
