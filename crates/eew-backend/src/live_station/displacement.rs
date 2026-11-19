//! Bounded native-rate displacement diagnostics on the admitted station windows.

use std::collections::BTreeSet;

use eew_core::{
    CausalResponseCorrectionAnalyzer, CausalResponseCorrectionAvailability, Clock, ClockReading,
    DetectorInputFrame, DetectorInputPipelineConfig, DisplacementStartup,
    ResponseCorrectionImplementation, ResponseCorrectionValidity,
};
use eew_domain::{ContentHash, UtcTimestamp};
use serde::Serialize;

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Observation {
    Measured {
        available_at: ClockReading,
        channels: Vec<Channel>,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Serialize)]
pub struct Channel {
    source: String,
    sample_start_utc: UtcTimestamp,
    sample_end_exclusive_utc: UtcTimestamp,
    dip_degrees: f64,
    metadata_epoch_sha256: String,
    response_sha256: Option<String>,
    capture_manifest_sha256s: BTreeSet<String>,
    input_scalar_sha256: Option<ContentHash>,
    displacement_values_sha256: Option<ContentHash>,
    displacement_sos_sha256: Option<ContentHash>,
    input_correction_coefficients_sha256: Option<ContentHash>,
    instrument_residual_delay_seconds: Option<f64>,
    availability: CausalResponseCorrectionAvailability,
    validity: Option<ResponseCorrectionValidity>,
    peak_valid_absolute_metres: Option<f64>,
}

pub(super) struct Observer {
    analyzer: CausalResponseCorrectionAnalyzer,
    failure: Option<String>,
}

impl Observer {
    pub(super) fn new(
        config: DetectorInputPipelineConfig,
        startup: DisplacementStartup,
    ) -> Result<Self, eew_core::CausalPassbandError> {
        Ok(Self {
            analyzer: CausalResponseCorrectionAnalyzer::development_displacement_with_startup(
                config.response_correction(),
                config.response_correction_profile(),
                startup,
            )?,
            failure: None,
        })
    }

    pub(super) fn reset(&mut self) {
        self.failure = self.analyzer.reset().err().map(|error| error.to_string());
    }

    pub(super) fn observe(&mut self, frame: &DetectorInputFrame, clock: &dyn Clock) -> Observation {
        let input = frame.component_window();
        if input.summary().coverage_is_incomplete() {
            self.reset();
            return Observation::Unavailable {
                reason: self
                    .failure
                    .clone()
                    .unwrap_or_else(|| "incomplete_component_coverage".to_owned()),
            };
        }
        if let Some(reason) = &self.failure {
            return Observation::Unavailable {
                reason: reason.clone(),
            };
        }
        let health = &frame.response_correction().summary().health_assessed_window;
        let result = self.analyzer.process_window(input, health);
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                let reason = error.to_string();
                self.failure = Some(reason.clone());
                return Observation::Unavailable { reason };
            }
        };
        let available_at = match clock.now() {
            Ok(now) => now,
            Err(error) => {
                let reason = error.to_string();
                self.failure = Some(reason.clone());
                return Observation::Unavailable { reason };
            }
        };
        let channels = result
            .channels()
            .iter()
            .zip(&input.summary().components)
            .zip(input.channels())
            .map(|((channel, component), input_channel)| {
                let summary = channel.summary();
                let peak = channel.corrected().and_then(|samples| {
                    let first = summary.validity.as_ref()?.valid_from_sample_index?;
                    samples.values()[first..]
                        .iter()
                        .map(|value| value.abs())
                        .reduce(f64::max)
                });
                let design = summary.design.as_ref();
                let coefficients = design.and_then(|design| match &design.implementation {
                    ResponseCorrectionImplementation::BoundedDisplacement {
                        input_correction,
                        sos_sha256,
                        ..
                    } => Some((*sos_sha256, input_correction.coefficient_sha256)),
                    _ => None,
                });
                Channel {
                    source: summary.canonical_source.clone(),
                    sample_start_utc: component.window_start_utc,
                    sample_end_exclusive_utc: component.window_end_exclusive_utc,
                    dip_degrees: component.dip_degrees,
                    metadata_epoch_sha256: component.normalization.metadata_epoch_sha256.clone(),
                    response_sha256: component.normalization.response_sha256.clone(),
                    capture_manifest_sha256s: input_channel
                        .slices()
                        .iter()
                        .filter_map(|slice| Some(slice.record().capture()?.manifest_sha256.clone()))
                        .collect(),
                    input_scalar_sha256: summary.input_scalar_physical_value_sha256,
                    displacement_values_sha256: summary.output_response_corrected_value_sha256,
                    displacement_sos_sha256: coefficients.map(|pair| pair.0),
                    input_correction_coefficients_sha256: coefficients.map(|pair| pair.1),
                    instrument_residual_delay_seconds: design
                        .map(|design| design.known_residual_delay_seconds),
                    availability: summary.availability.clone(),
                    validity: summary.validity.clone(),
                    peak_valid_absolute_metres: peak,
                }
            })
            .collect();
        Observation::Measured {
            available_at,
            channels,
        }
    }
}
