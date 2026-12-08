//! Causal finite-history Wood–Anderson waveform model on admitted physical frames.
//!
//! This is an explicit 201-tap truncation of a 50 Hz bilinear response, not the
//! study's offline preprocessing. Outputs are simulated trace displacement in
//! metres on the causal output grid. Phase delay is frequency dependent; no
//! constant delay or observed prehistory is invented. Full history is required.

use std::collections::{BTreeMap, VecDeque};

use eew_domain::{ContentHash, UtcTimestamp};
use sha2::{Digest, Sha256};

use crate::station_motion::{
    MotionReset, MotionUnavailable, PhysicalAdmission, StationMotionError, admit_response,
    coefficient_hash, convert, grid_time,
};
use crate::{
    CanonicalZneVector, ComponentGroupKey, DetectorInputFrame, PhysicalUnit,
    ResponseCorrectionProfile,
};

mod coefficients;
#[cfg(test)]
mod tests;

pub const WOOD_ANDERSON_ID: &str = "wood-anderson2080-0p8s-0p7-50hz-bilinear-fir201/1";
pub const WOOD_ANDERSON_HISTORY: usize = 201;

#[derive(Clone, Debug, PartialEq)]
pub struct WoodAndersonFrame {
    pub samples: Vec<CanonicalZneVector>,
    pub output_start_utc: Option<UtcTimestamp>,
    pub output_end_exclusive_utc: Option<UtcTimestamp>,
    pub input_unit: Option<PhysicalUnit>,
    pub unavailable: Option<MotionUnavailable>,
    pub reset: Option<MotionReset>,
    pub coefficient_bits_sha256: Option<ContentHash>,
    pub output_values_sha256: ContentHash,
}

#[derive(Clone, Debug)]
struct Stream {
    basis: Vec<u8>,
    end: UtcTimestamp,
    window_index: i64,
    history: VecDeque<CanonicalZneVector>,
}

#[derive(Clone, Debug)]
pub struct WoodAndersonObserver {
    response_profile: ResponseCorrectionProfile,
    maximum_groups: usize,
    streams: BTreeMap<ComponentGroupKey, Stream>,
}

impl WoodAndersonObserver {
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

    #[must_use]
    pub fn kernel_identity() -> ContentHash {
        let mut hash = Sha256::new();
        hash.update(WOOD_ANDERSON_ID.as_bytes());
        hash.update(coefficient_hash(&coefficients::VELOCITY).as_bytes());
        hash.update(coefficient_hash(&coefficients::ACCELERATION).as_bytes());
        ContentHash::from_bytes(hash.finalize().into())
    }

    /// Discards all causal histories after transport continuity loss.
    pub fn reset_all(&mut self) {
        self.streams.clear();
    }

    /// Clears the named instrument's history when its metadata is retired.
    pub fn reset(&mut self, group: &ComponentGroupKey) {
        let _old = self.streams.remove(group);
    }

    /// Failed numeric/grid input leaves state intact; unsupported input resets
    /// only its own group. No sample before complete valid history is emitted.
    pub fn observe(
        &mut self,
        frame: &DetectorInputFrame,
    ) -> Result<WoodAndersonFrame, StationMotionError> {
        let group = &frame.component_window().summary().group;
        let input = match admit_response(frame, self.response_profile)? {
            PhysicalAdmission::Ready(input) => input,
            PhysicalAdmission::Unavailable { reason, reset } => {
                self.reset(group);
                return Ok(WoodAndersonFrame {
                    samples: Vec::new(),
                    output_start_utc: None,
                    output_end_exclusive_utc: None,
                    input_unit: frame.unit(),
                    unavailable: Some(reason),
                    reset: Some(reset),
                    coefficient_bits_sha256: None,
                    output_values_sha256: coefficient_hash(&[]),
                });
            }
        };
        if !self.streams.contains_key(group) && self.streams.len() >= self.maximum_groups {
            return Err(StationMotionError::Capacity);
        }
        let index = input.canonical.basis().input_window_index;
        let mut reset = None;
        let mut state = if let Some(old) = self.streams.get(group) {
            if index <= old.window_index {
                return Err(StationMotionError::Backwards {
                    previous_window: old.window_index,
                    observed_window: index,
                    previous_end: old.end.unix_nanos(),
                    observed_start: input.start.unix_nanos(),
                });
            }
            if old.basis != input.basis {
                reset = Some(MotionReset::BasisChanged);
            } else if input.start > old.end {
                reset = Some(MotionReset::Gap);
            } else if input.start < old.end {
                reset = Some(MotionReset::Overlap);
            }
            old.clone()
        } else {
            reset = Some(MotionReset::Initial);
            Stream {
                basis: input.basis.clone(),
                end: input.start,
                window_index: index,
                history: VecDeque::new(),
            }
        };
        if input.first > 0 || frame.orientation().summary().upstream_reset_channels > 0 {
            reset = Some(MotionReset::InvalidPrefix);
        }
        if reset.is_some() {
            state.history.clear();
        }
        let unit = input.canonical.unit();
        let kernel = if unit == PhysicalUnit::MetresPerSecond {
            &coefficients::VELOCITY
        } else {
            &coefficients::ACCELERATION
        };
        let mut samples = Vec::new();
        let mut first_output = None;
        for (i, vector) in input
            .canonical
            .values()
            .iter()
            .copied()
            .enumerate()
            .skip(input.first)
        {
            if let Some(value) = convert(&mut state.history, vector, kernel)? {
                let _first = first_output.get_or_insert(i);
                samples.push(value);
            }
        }
        let mut hash = Sha256::new();
        for value in &samples {
            for component in [value.z_up, value.north, value.east] {
                hash.update(component.to_bits().to_le_bytes());
            }
        }
        let output = WoodAndersonFrame {
            output_start_utc: first_output
                .map(|i| grid_time(input.start, i))
                .transpose()?,
            output_end_exclusive_utc: first_output.map(|_| input.end),
            unavailable: first_output
                .is_none()
                .then_some(MotionUnavailable::ConversionWarmup),
            samples,
            input_unit: Some(unit),
            reset,
            coefficient_bits_sha256: Some(coefficient_hash(kernel)),
            output_values_sha256: ContentHash::from_bytes(hash.finalize().into()),
        };
        state.basis = input.basis;
        state.end = input.end;
        state.window_index = index;
        let _old = self.streams.insert(group.clone(), state);
        Ok(output)
    }
}
