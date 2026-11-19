//! Bounded native-rate displacement diagnostics on the admitted station windows.

use std::collections::BTreeSet;

use eew_core::{
    CausalResponseCorrectionAnalyzer, CausalResponseCorrectionAvailability, CausalSpikeAssessment,
    Clock, ClockReading, DetectorInputFrame, DetectorInputPipelineConfig, DisplacementStartup,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    peak_end_exclusive_sample_index: Option<usize>,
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

    pub(super) fn require_prepared_responses(&mut self) {
        self.analyzer.require_prepared_displacement_responses();
    }

    pub(super) fn prepare_response(
        &mut self,
        epoch: &eew_ingest::AdmittedChannelEpoch,
        cache: Option<&mut eew_core::ResponsePreparationCache>,
    ) -> Result<eew_core::ResponseDesignPreparation, eew_core::CausalResponseCorrectionError> {
        match cache {
            Some(cache) => self.analyzer.prepare_epoch_with_cache(epoch, cache),
            None => self.analyzer.prepare_epoch(epoch),
        }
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
            .zip(&health.channels)
            .map(|(((channel, component), input_channel), channel_health)| {
                let summary = channel.summary();
                let (peak, peak_end_exclusive_sample_index) =
                    channel.corrected().map_or((None, None), |samples| {
                        let first = summary
                            .validity
                            .as_ref()
                            .and_then(|validity| validity.valid_from_sample_index);
                        displacement_peak(samples.values(), first, &channel_health.spikes)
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
                    peak_end_exclusive_sample_index,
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

fn displacement_peak(
    samples: &[f64],
    first: Option<usize>,
    spikes: &CausalSpikeAssessment,
) -> (Option<f64>, Option<usize>) {
    // Correction is causal. Samples before a pending tail cannot depend on it,
    // and a later confirmed spike resets correction through the health gate.
    let pending = spikes.pending_outlier_samples;
    let end = (pending > 0 && pending <= spikes.maximum_spike_samples)
        .then(|| samples.len().saturating_sub(pending));
    let peak = first
        .and_then(|first| samples.get(first..end.unwrap_or(samples.len())))
        .and_then(|valid| valid.iter().map(|value| value.abs()).reduce(f64::max));
    (peak, end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displacement_peak_excludes_pending_short_tail() {
        let mut spikes = CausalSpikeAssessment {
            unavailable_reason: None,
            window_samples: 41,
            maximum_spike_samples: 5,
            mad_multiplier: 10.0,
            baseline_ready: true,
            retained_baseline_samples: 41,
            confirmed_spikes: 0,
            boundary_confirmations: 0,
            extended_outlier_bursts: 0,
            pending_outlier_samples: 2,
            zero_mad_comparisons: 0,
            discarded_pending_run_on_reset: false,
        };
        let samples = [-12.0, 4.0, -2.0, 30.0, -100.0];
        assert_eq!(
            displacement_peak(&samples, Some(1), &spikes),
            (Some(4.0), Some(3))
        );
        assert_eq!(
            displacement_peak(&samples, Some(3), &spikes),
            (None, Some(3))
        );
        assert_eq!(displacement_peak(&samples, None, &spikes), (None, Some(3)));
        spikes.pending_outlier_samples = 5;
        assert_eq!(
            displacement_peak(&samples, Some(0), &spikes),
            (None, Some(0))
        );
        spikes.pending_outlier_samples = 6;
        assert_eq!(
            displacement_peak(&samples, Some(1), &spikes),
            (Some(100.0), None)
        );
        spikes.pending_outlier_samples = 0;
        assert_eq!(
            displacement_peak(&samples, Some(1), &spikes),
            (Some(100.0), None)
        );
    }
}
