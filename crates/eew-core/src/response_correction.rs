//! Stable bounded causal response correction for deliberately registered
//! StationXML response subsets.
//!
//! The input remains the separately retained scalar-sensitivity physical
//! series. The legacy two-origin-zero/two-pole family uses exact structural
//! cancellation. ADR-0038 adds bounded full-response correction for the
//! registered 0/4, 2/4, and 4/6 analog root families plus their measured
//! digital chains, using a stable SOS initializer and a registered real causal
//! FIR residual. Unsupported or unvalidated responses never fall back to
//! scalar sensitivity while claiming correction.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use eew_domain::{ContentHash, EndpointId, ProviderId};
use eew_ingest::{
    AdmittedChannelEpoch, AdmittedInstrumentResponse, AdmittedPoleZero,
    AdmittedResponseTransferFunction, CalibrationSupport, ResponsePoleZeroTransferFunction,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    AssembledComponentWindow, BoundedFullResponseCorrectionDesign,
    BoundedResponseCorrectionRejection, CausalPassbandConfig, CausalPassbandDesign,
    ComponentRecordSummary, HealthAssessedComponentWindowSummary, HealthUseRecommendation,
    InstrumentSensitivityBasis, MetadataContinuity, NonPhysicalReason, NormalizedWaveformRecord,
    PdrFixedResponseCorrectionDesign, PdrResponseCoefficients, PhysicalSampleState, PhysicalUnit,
    RateContinuity, ResponseContinuity, SampleContinuity, SecondOrderSectionCoefficients,
    SessionContinuity, WaveformHealthLevel,
    bounded_response_equalizer::{
        BoundedResponseDesignRequest, design_bounded_full_response,
        design_bounded_full_response_rpv_phase_slope, design_bounded_full_response_v2,
        design_bounded_full_response_v3, design_bounded_full_response_v4,
        design_bounded_full_response_v5, section_hash, validate_pdr_fixed_response,
        validate_transient_in_steps,
    },
};

const RPV_PHASE_SLOPE_SNAPSHOT_SHA256: &str =
    "db777c6c1f2edafb9b595a289b69a74db9a6f762bf16b97eb193c5ea07f211af";
const RPV_PHASE_SLOPE_RESPONSE_SHA256: &str =
    "0db973660658ef355d0d1693784507d7816e6f7bbf1427060d8c8f2a08160ac8";
pub const PDR_FIXED_SNAPSHOT_SHA256: &str =
    "83881ac0ae046760fafcbc0fa6ce8ad0765bb3d3f1e9e338e8d89788d4225ca6";
const PDR_FIXED_RESPONSE_SHA256: &str =
    "1f21585a5ded63d2e61109534955c0ee66dd24884bcd9a44857ddc7f0c5f5f7d";

fn registered_rpv_phase_slope_epoch(canonical_source: &str) -> Option<&'static str> {
    match canonical_source {
        "FDSN:CI_RPV__H_H_E" => {
            Some("9effbb562d935da188b6daf7feffac3a3975c15a238da9f2a492dce66de63c80")
        }
        "FDSN:CI_RPV__H_H_N" => {
            Some("36f5c780388361d34a9d05a6f6b027b3b687064a3f0de6e39dcfb118728395ca")
        }
        "FDSN:CI_RPV__H_H_Z" => {
            Some("2a5a75fc820a4254da623aa8dde472f7e953d65513c8ebd77a9daa22b84dff18")
        }
        _ => None,
    }
}

fn registered_pdr_fixed_epoch(canonical_source: &str) -> Option<&'static str> {
    match canonical_source {
        "FDSN:CI_PDR__H_H_E" => {
            Some("75e21e9574434e274bab04d87376ce35b8227ffa245ef0750780c68957a8877d")
        }
        "FDSN:CI_PDR__H_H_N" => {
            Some("d6015e6bfda131fac899b202e0ece565c012ec0debba0b16b360ad23262fcc52")
        }
        "FDSN:CI_PDR__H_H_Z" => {
            Some("55ab1b0d55200b02483a7e572a50eff493f0e35087aa108fa80a3b893978fe24")
        }
        _ => None,
    }
}

pub const CAUSAL_RESPONSE_CORRECTION_IDENTITY: &str =
    "eew-core/causal-sensitivity-anchored-pz-correction/3";
pub const CAUSAL_RESPONSE_CORRECTION_COMPLETE_ANCHOR_IDENTITY: &str =
    "eew-core/causal-sensitivity-anchored-pz-correction/4";
pub const CAUSAL_RESPONSE_CORRECTION_COMPENSATED_IDENTITY: &str =
    "eew-core/causal-sensitivity-anchored-pz-correction/5";
pub const CAUSAL_RESPONSE_CORRECTION_NYQUIST_REGULARIZED_IDENTITY: &str =
    "eew-core/causal-sensitivity-anchored-pz-correction/6";
pub const CAUSAL_RESPONSE_CORRECTION_DELAY_SEARCH_IDENTITY: &str =
    "eew-core/causal-sensitivity-anchored-pz-correction/7";

/// Explicit admission generation; existing constructors retain released v3.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseCorrectionProfile {
    #[default]
    LegacyV3,
    /// Finite positive sub-Nyquist sensitivity anchors and bounded 2/5 roots.
    CompleteAnchorV4,
    /// Complete anchors with compensated normal-system accumulation.
    CompensatedAnchorV5,
    /// Compensated fitting restricted to the bounded six-zero/eleven-pole subset.
    /// Requires two origin zeros; previous root families are refused.
    NyquistRegularizedV6,
    /// Experimental phase-slope correction for three exact archived RPV epochs.
    RpvPhaseSlopeDevelopment,
    /// Experimental fixed-response correction for three exact archived PDR epochs.
    PdrFixedDevelopment,
    /// Compensated complete-anchor fitting that may delay the equalized output
    /// by up to three more samples when the fixed delay cannot meet the
    /// unchanged limits. Each design records the delay it selected.
    CompensatedDelaySearchV7,
}

impl ResponseCorrectionProfile {
    #[must_use]
    pub fn is_registered_rpv_phase_slope_source(canonical_source: &str) -> bool {
        registered_rpv_phase_slope_epoch(canonical_source).is_some()
    }

    #[must_use]
    pub fn is_registered_pdr_fixed_source(canonical_source: &str) -> bool {
        registered_pdr_fixed_epoch(canonical_source).is_some()
    }

    /// Identifies the instrument of the registered archive response.
    #[must_use]
    pub fn is_registered_pdr_fixed_group(group: &crate::ComponentGroupKey) -> bool {
        group.network() == "CI"
            && group.station() == "PDR"
            && group.location().is_empty()
            && group.channel_family() == "HH"
    }

    #[must_use]
    pub const fn is_legacy(&self) -> bool {
        matches!(self, Self::LegacyV3)
    }

    #[must_use]
    pub const fn identity(self) -> &'static str {
        match self {
            Self::LegacyV3 => CAUSAL_RESPONSE_CORRECTION_IDENTITY,
            Self::CompleteAnchorV4 => CAUSAL_RESPONSE_CORRECTION_COMPLETE_ANCHOR_IDENTITY,
            Self::CompensatedAnchorV5 => CAUSAL_RESPONSE_CORRECTION_COMPENSATED_IDENTITY,
            Self::NyquistRegularizedV6 => CAUSAL_RESPONSE_CORRECTION_NYQUIST_REGULARIZED_IDENTITY,
            Self::RpvPhaseSlopeDevelopment => "eew-core/rpv-phase-slope-development/1",
            Self::PdrFixedDevelopment => "eew-core/pdr-fixed-development/1",
            Self::CompensatedDelaySearchV7 => CAUSAL_RESPONSE_CORRECTION_DELAY_SEARCH_IDENTITY,
        }
    }

    const fn channel_schema(self) -> &'static str {
        match self {
            Self::LegacyV3 => "eew.causal-response-correction-channel.summary/3",
            Self::CompleteAnchorV4 => "eew.causal-response-correction-channel.summary/4",
            Self::CompensatedAnchorV5 | Self::RpvPhaseSlopeDevelopment => {
                "eew.causal-response-correction-channel.summary/5"
            }
            Self::NyquistRegularizedV6 => "eew.causal-response-correction-channel.summary/6",
            Self::PdrFixedDevelopment => "eew.causal-response-correction-channel.summary/7",
            Self::CompensatedDelaySearchV7 => "eew.causal-response-correction-channel.summary/8",
        }
    }

    const fn window_schema(self) -> &'static str {
        match self {
            Self::LegacyV3 => "eew.causal-response-correction-component-window.summary/3",
            Self::CompleteAnchorV4 => "eew.causal-response-correction-component-window.summary/4",
            Self::CompensatedAnchorV5 | Self::RpvPhaseSlopeDevelopment => {
                "eew.causal-response-correction-component-window.summary/5"
            }
            Self::NyquistRegularizedV6 => {
                "eew.causal-response-correction-component-window.summary/6"
            }
            Self::PdrFixedDevelopment => {
                "eew.causal-response-correction-component-window.summary/7"
            }
            Self::CompensatedDelaySearchV7 => {
                "eew.causal-response-correction-component-window.summary/8"
            }
        }
    }
}
pub const CAUSAL_RESPONSE_CORRECTION_REFERENCE_IDENTITY: &str =
    "scipy.signal.butter+bilinear_zpk+zpk2sos+sosfilt+lfilter+sosfreqz/1.18.0";
pub const RESPONSE_CORRECTION_LOOKAHEAD_SAMPLES: usize = 0;
pub const MAX_CORRECTION_RESPONSE_STAGES: usize = 16;
pub const DEVELOPMENT_DISPLACEMENT_IDENTITY: &str =
    "eew-core/causal-pole-preserving-displacement-100hz/1";
pub const DEVELOPMENT_DISPLACEMENT_WARMUP_NANOS: u64 = 105_000_000_000;
const DEVELOPMENT_DISPLACEMENT_RATE_HZ: f64 = 100.0;
const DEVELOPMENT_DISPLACEMENT_WARMUP_SAMPLES: usize = 10_500;
const DEVELOPMENT_DISPLACEMENT_MINIMUM_STARTUP_SAMPLES: usize = 3_000;
const DEVELOPMENT_DISPLACEMENT_STARTUP_STEP_SAMPLES: usize = 100;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplacementStartup {
    #[default]
    Fixed,
    ResponseQualified,
}

impl DisplacementStartup {
    #[must_use]
    pub const fn identity(self) -> &'static str {
        match self {
            Self::Fixed => DEVELOPMENT_DISPLACEMENT_IDENTITY,
            Self::ResponseQualified => "eew-core/causal-pole-preserving-displacement-100hz/2",
        }
    }
}
const ROOT_PAIR_TOLERANCE: f64 = 1.0e-10;
const MIN_ANCHOR_MAGNITUDE: f64 = 1.0e-300;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct ResponseRoot {
    pub real: f64,
    pub imaginary: f64,
}

impl From<AdmittedPoleZero> for ResponseRoot {
    fn from(value: AdmittedPoleZero) -> Self {
        Self {
            real: value.real(),
            imaginary: value.imaginary(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "implementation", rename_all = "snake_case")]
pub enum ResponseCorrectionImplementation {
    LegacyNarrow {
        analog_zeros: [ResponseRoot; 2],
        analog_poles: [ResponseRoot; 2],
        correction_high_pass: SecondOrderSectionCoefficients,
        low_pass: SecondOrderSectionCoefficients,
    },
    BoundedFull {
        design: Box<BoundedFullResponseCorrectionDesign>,
    },
    PdrFixed {
        design: Box<PdrFixedResponseCorrectionDesign>,
    },
    BoundedDisplacement {
        input_correction: Box<BoundedFullResponseCorrectionDesign>,
        sos_sections: Vec<SecondOrderSectionCoefficients>,
        sos_sha256: ContentHash,
        integration_order: u8,
        transient_tail_mass_fraction: f64,
        transient_guard_mass_fraction: f64,
    },
}

impl ResponseCorrectionImplementation {
    fn sections(&self) -> Vec<SecondOrderSectionCoefficients> {
        match self {
            Self::LegacyNarrow {
                correction_high_pass,
                low_pass,
                ..
            } => vec![*correction_high_pass, *low_pass],
            Self::BoundedFull { design } => design.sos_sections.clone(),
            Self::PdrFixed { design } => design.sections().to_vec(),
            Self::BoundedDisplacement { sos_sections, .. } => sos_sections.clone(),
        }
    }

    fn residual_fir_taps(&self) -> &[f64] {
        match self {
            Self::LegacyNarrow { .. } => &[1.0],
            Self::BoundedFull { design } => &design.residual_fir_taps,
            Self::PdrFixed { design } => design.residual_fir_taps(),
            Self::BoundedDisplacement {
                input_correction, ..
            } => &input_correction.residual_fir_taps,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalResponseCorrectionDesign {
    /// The measured passband equivalence of everything after the sensor.
    ///
    /// ADR-0035. Retained in the design so it travels with every summary the
    /// design appears in: the verdict is only worth as much as the measurement
    /// behind it, and the measurement has to be readable after the fact.
    pub digital_chain: crate::DigitalChainProfile,
    pub sample_rate_hz: f64,
    pub high_pass_hz: f64,
    pub low_pass_hz: f64,
    pub sensitivity_frequency_hz: f64,
    pub response_stage_number: u32,
    pub response_stage_sha256: ContentHash,
    pub response_normalization_factor: f64,
    pub response_normalization_frequency_hz: f64,
    pub response_normalization_magnitude: f64,
    pub response_normalization_relative_error: f64,
    pub implementation: ResponseCorrectionImplementation,
    pub known_residual_delay_seconds: f64,
    pub minimum_startup_samples: usize,
    pub section_count: usize,
    pub residual_fir_tap_count: usize,
    pub discretization: &'static str,
    pub sensitivity_anchor: &'static str,
    pub direct_form: &'static str,
    pub stable: bool,
    pub lookahead_samples: usize,
    pub constant_group_delay_samples: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CausalResponseCorrectionFrequencyResponse {
    pub frequency_hz: f64,
    pub magnitude: f64,
    pub phase_radians: f64,
}

/// Failure to evaluate a response on a caller-supplied diagnostic grid.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum InstrumentResponseGridError {
    /// The admitted response is not the exact response used by this design.
    #[error("instrument response stage disagrees with the correction design")]
    ResponseStageMismatch,
    /// The retained response or requested grid could not be evaluated safely.
    #[error("instrument response grid evaluation was rejected: {detail:?}")]
    EvaluationRejected {
        detail: BoundedResponseCorrectionRejection,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ResponseCorrectionUnavailableReason {
    OutsideRegisteredRpvPhaseSlopeResponse,
    OutsideRegisteredPdrFixedResponse,
    MissingPdrFixedResponseCoefficients,
    DisplacementAmplitudeExcluded,
    DisplacementResponseNotPrepared,
    UnsupportedDisplacementBasis {
        unit: PhysicalUnit,
        sample_rate_hz: f64,
    },
    InsufficientDisplacementDcZeros {
        observed: usize,
        required: usize,
    },
    DisplacementTransientRejected {
        detail: BoundedResponseCorrectionRejection,
    },
    ComponentProcessingBasisUnavailable {
        reset_count: usize,
    },
    PhysicalInputUnavailable {
        detail: NonPhysicalReason,
    },
    /// The response's digital filter chain is not equivalent to pass-through.
    ///
    /// ADR-0035. The chain was measured across the detector's passband and the
    /// measurement fell outside the frozen tolerances, or could not be made at
    /// all. The rejection names the stage and the quantity.
    DigitalChainNotPassbandEquivalent {
        rejection: crate::DigitalChainRejection,
    },
    /// Some of the channel's contributing records carry no physical samples.
    ///
    /// A channel reaches a window through one or more records (ADR-0034). If
    /// any of them is non-physical the channel's window cannot be assembled,
    /// and a partly physical window must not be corrected as though it were
    /// whole. This is an ordinary unavailable outcome, not a structural fault:
    /// the window is refused and the stream carries on.
    PartialPhysicalCoverage,
    CalibrationNotComplete {
        observed: CalibrationSupport,
    },
    MissingResponseModel,
    MissingInstrumentSensitivity,
    InvalidSensitivityFrequency {
        observed_hz: f64,
    },
    SensitivityFrequencyAtOrAboveNyquist {
        sensitivity_frequency_hz: f64,
        sample_rate_hz: f64,
        nyquist_hz: f64,
    },
    SensitivityFrequencyOutsidePassband {
        sensitivity_frequency_hz: f64,
        passband_low_hz: f64,
        passband_high_hz: f64,
    },
    MissingResponseStages,
    TooManyResponseStages {
        observed: usize,
        maximum: usize,
    },
    MissingStageGain {
        stage_number: u32,
    },
    InvalidStageGain {
        stage_number: u32,
    },
    DecimationUnsupported {
        stage_number: u32,
        input_sample_rate_hz: f64,
        factor: u32,
        offset: u32,
        delay_seconds: f64,
        correction_seconds: f64,
    },
    MultipleShapedStages,
    MissingShapedStage,
    UnsupportedPoleZeroConvention {
        stage_number: u32,
        observed: ResponsePoleZeroTransferFunction,
    },
    UnsupportedRootCardinality {
        stage_number: u32,
        zero_count: usize,
        pole_count: usize,
    },
    NonOriginSensorZero {
        stage_number: u32,
    },
    InvalidNormalizationFactor {
        stage_number: u32,
    },
    InvalidNormalizationFrequency {
        stage_number: u32,
    },
    UnstableAnalogPole {
        stage_number: u32,
        pole: ResponseRoot,
    },
    NonConjugatePoleSet {
        stage_number: u32,
    },
    NonFiniteNormalizationResponse {
        stage_number: u32,
    },
    PassbandUnavailable(crate::PassbandUnavailableReason),
    NonRealDerivedCoefficients,
    NonFiniteDerivedCoefficients,
    UnstableDerivedCoefficients,
    NonFiniteAnchorResponse,
    ZeroAnchorResponse,
    BoundedFullResponseRejected {
        detail: BoundedResponseCorrectionRejection,
    },
}

impl CausalResponseCorrectionDesign {
    fn into_development_displacement(
        mut self,
        unit: PhysicalUnit,
        startup: DisplacementStartup,
    ) -> Result<Self, ResponseCorrectionUnavailableReason> {
        let unsupported = ResponseCorrectionUnavailableReason::UnsupportedDisplacementBasis {
            unit,
            sample_rate_hz: self.sample_rate_hz,
        };
        if self.sample_rate_hz.to_bits() != DEVELOPMENT_DISPLACEMENT_RATE_HZ.to_bits() {
            return Err(unsupported);
        }
        let integration_order = match unit {
            PhysicalUnit::MetresPerSecond => 1_u8,
            PhysicalUnit::MetresPerSecondSquared => 2,
            PhysicalUnit::Metres => return Err(unsupported),
        };
        let ResponseCorrectionImplementation::BoundedFull { design } = self.implementation else {
            return Err(unsupported);
        };
        let mut sos_sections = design.sos_sections.clone();
        let mut origin_sections = sos_sections.iter_mut().filter(|section| {
            section.b0 != 0.0
                && section.b0.to_bits() == section.b2.to_bits()
                && (-2.0 * section.b0).to_bits() == section.b1.to_bits()
        });
        let selected = origin_sections.next();
        let observed = 2 * (origin_sections.count() + usize::from(selected.is_some()));
        let required = usize::from(integration_order) + 1;
        let selected = selected.filter(|_| observed >= required).ok_or(
            ResponseCorrectionUnavailableReason::InsufficientDisplacementDcZeros {
                observed,
                required,
            },
        )?;

        // Cancel only exact numerator zeros at z=1. Trapezoidal integration
        // then replaces each cancelled (1-z^-1) by (1+z^-1)/(2 f_s).
        // At least one remaining zero rejects a constant offset.
        let gain = selected.b0 / (2.0 * self.sample_rate_hz).powi(i32::from(integration_order));
        selected.b0 = gain;
        (selected.b1, selected.b2) = if integration_order == 1 {
            (0.0, -gain)
        } else {
            (2.0 * gain, gain)
        };
        let minimum = match startup {
            DisplacementStartup::Fixed => DEVELOPMENT_DISPLACEMENT_WARMUP_SAMPLES,
            DisplacementStartup::ResponseQualified => {
                DEVELOPMENT_DISPLACEMENT_MINIMUM_STARTUP_SAMPLES
            }
        };
        let (startup, tail, guard) = validate_transient_in_steps(
            &sos_sections,
            &design.residual_fir_taps,
            minimum,
            DEVELOPMENT_DISPLACEMENT_WARMUP_SAMPLES,
            DEVELOPMENT_DISPLACEMENT_STARTUP_STEP_SAMPLES,
        )
        .map_err(|detail| {
            ResponseCorrectionUnavailableReason::DisplacementTransientRejected { detail }
        })?;
        self.minimum_startup_samples = startup;
        self.implementation = ResponseCorrectionImplementation::BoundedDisplacement {
            input_correction: design,
            sos_sha256: section_hash(&sos_sections),
            sos_sections,
            integration_order,
            transient_tail_mass_fraction: tail,
            transient_guard_mass_fraction: guard,
        };
        Ok(self)
    }

    pub fn for_response(
        config: CausalPassbandConfig,
        sample_rate_hz: f64,
        sensitivity_frequency_hz: f64,
        response: &AdmittedInstrumentResponse,
    ) -> Result<Self, ResponseCorrectionUnavailableReason> {
        Self::for_response_with_profile(
            config,
            sample_rate_hz,
            sensitivity_frequency_hz,
            response,
            ResponseCorrectionProfile::LegacyV3,
        )
    }

    pub fn for_response_with_profile(
        config: CausalPassbandConfig,
        sample_rate_hz: f64,
        sensitivity_frequency_hz: f64,
        response: &AdmittedInstrumentResponse,
        profile: ResponseCorrectionProfile,
    ) -> Result<Self, ResponseCorrectionUnavailableReason> {
        Self::for_response_with_coefficients(
            config,
            sample_rate_hz,
            sensitivity_frequency_hz,
            response,
            profile,
            None,
        )
    }

    fn for_response_with_coefficients(
        config: CausalPassbandConfig,
        sample_rate_hz: f64,
        sensitivity_frequency_hz: f64,
        response: &AdmittedInstrumentResponse,
        profile: ResponseCorrectionProfile,
        pdr_coefficients: Option<&PdrResponseCoefficients>,
    ) -> Result<Self, ResponseCorrectionUnavailableReason> {
        if profile == ResponseCorrectionProfile::RpvPhaseSlopeDevelopment
            && (response.decoded_response_sha256().to_hex() != RPV_PHASE_SLOPE_RESPONSE_SHA256
                || sample_rate_hz.to_bits() != 100.0_f64.to_bits()
                || sensitivity_frequency_hz.to_bits() != 1.0_f64.to_bits()
                || config.high_pass_hz().to_bits() != 0.5_f64.to_bits()
                || config.low_pass_hz().to_bits() != 20.0_f64.to_bits())
        {
            return Err(
                ResponseCorrectionUnavailableReason::OutsideRegisteredRpvPhaseSlopeResponse,
            );
        }
        let pdr_fixed = profile == ResponseCorrectionProfile::PdrFixedDevelopment;
        if pdr_fixed
            && (response.decoded_response_sha256().to_hex() != PDR_FIXED_RESPONSE_SHA256
                || response.stages().len() != 4
                || sample_rate_hz.to_bits() != 100.0_f64.to_bits()
                || sensitivity_frequency_hz.to_bits() != 1.0_f64.to_bits()
                || config.high_pass_hz().to_bits() != 0.5_f64.to_bits()
                || config.low_pass_hz().to_bits() != 20.0_f64.to_bits())
        {
            return Err(ResponseCorrectionUnavailableReason::OutsideRegisteredPdrFixedResponse);
        }
        let passband = CausalPassbandDesign::for_sample_rate(config, sample_rate_hz)
            .map_err(ResponseCorrectionUnavailableReason::PassbandUnavailable)?;
        if !sensitivity_frequency_hz.is_finite() || sensitivity_frequency_hz <= 0.0 {
            return Err(
                ResponseCorrectionUnavailableReason::InvalidSensitivityFrequency {
                    observed_hz: sensitivity_frequency_hz,
                },
            );
        }
        let nyquist_hz = sample_rate_hz / 2.0;
        if sensitivity_frequency_hz >= nyquist_hz {
            return Err(
                ResponseCorrectionUnavailableReason::SensitivityFrequencyAtOrAboveNyquist {
                    sensitivity_frequency_hz,
                    sample_rate_hz,
                    nyquist_hz,
                },
            );
        }
        if profile.is_legacy()
            && (sensitivity_frequency_hz < config.high_pass_hz()
                || sensitivity_frequency_hz > config.low_pass_hz())
        {
            return Err(
                ResponseCorrectionUnavailableReason::SensitivityFrequencyOutsidePassband {
                    sensitivity_frequency_hz,
                    passband_low_hz: config.high_pass_hz(),
                    passband_high_hz: config.low_pass_hz(),
                },
            );
        }
        if response.stages().is_empty() {
            return Err(ResponseCorrectionUnavailableReason::MissingResponseStages);
        }
        if response.stages().len() > MAX_CORRECTION_RESPONSE_STAGES {
            return Err(ResponseCorrectionUnavailableReason::TooManyResponseStages {
                observed: response.stages().len(),
                maximum: MAX_CORRECTION_RESPONSE_STAGES,
            });
        }

        let mut shaped_stage = None;
        for stage in response.stages() {
            // The analogue stage this correction removes must not also
            // decimate: it is modelled as a continuous-time transfer function,
            // and a decimation there would mean it is not. Every *other*
            // stage's decimation is measured by the digital-chain profile
            // below rather than refused outright (ADR-0035).
            if let Some(decimation) = stage.decimation()
                && matches!(
                    stage.transfer_function(),
                    AdmittedResponseTransferFunction::PolesZeros { zeros, poles, .. }
                        if !zeros.is_empty() || !poles.is_empty()
                )
            {
                return Err(ResponseCorrectionUnavailableReason::DecimationUnsupported {
                    stage_number: stage.number(),
                    input_sample_rate_hz: decimation.input_sample_rate_hz(),
                    factor: decimation.factor(),
                    offset: decimation.offset(),
                    delay_seconds: decimation.delay_seconds(),
                    correction_seconds: decimation.correction_seconds(),
                });
            }
            let Some(gain) = stage.stage_gain() else {
                return Err(ResponseCorrectionUnavailableReason::MissingStageGain {
                    stage_number: stage.number(),
                });
            };
            if !gain.value().is_finite()
                || gain.value() <= 0.0
                || !gain.frequency_hz().is_finite()
                || gain.frequency_hz() < 0.0
            {
                return Err(ResponseCorrectionUnavailableReason::InvalidStageGain {
                    stage_number: stage.number(),
                });
            }
            match stage.transfer_function() {
                AdmittedResponseTransferFunction::GainOnly => {}
                AdmittedResponseTransferFunction::PolesZeros { zeros, poles, .. }
                    if zeros.is_empty() && poles.is_empty() => {}
                // Digital stages -- an empty one that only relabels units, or
                // a real filter with coefficients in it -- are not refused
                // here. They are measured together, after this loop, and
                // admitted only if the chain they form is equivalent to a
                // pass-through across the detector's passband (ADR-0035).
                AdmittedResponseTransferFunction::Coefficients { .. }
                | AdmittedResponseTransferFunction::Fir { .. } => {}
                AdmittedResponseTransferFunction::PolesZeros {
                    transfer_function_type,
                    normalization_factor,
                    normalization_frequency_hz,
                    zeros,
                    poles,
                } => {
                    if shaped_stage.is_some() {
                        return Err(ResponseCorrectionUnavailableReason::MultipleShapedStages);
                    }
                    shaped_stage = Some((
                        stage,
                        *transfer_function_type,
                        *normalization_factor,
                        *normalization_frequency_hz,
                        zeros,
                        poles,
                    ));
                }
            }
        }

        let Some((
            stage,
            convention,
            normalization_factor,
            normalization_frequency_hz,
            zeros,
            poles,
        )) = shaped_stage
        else {
            return Err(ResponseCorrectionUnavailableReason::MissingShapedStage);
        };
        if convention != ResponsePoleZeroTransferFunction::LaplaceRadiansPerSecond {
            return Err(
                ResponseCorrectionUnavailableReason::UnsupportedPoleZeroConvention {
                    stage_number: stage.number(),
                    observed: convention,
                },
            );
        }
        let regularized = profile == ResponseCorrectionProfile::NyquistRegularizedV6;
        let legacy_narrow = !regularized
            && !pdr_fixed
            && zeros.len() == 2
            && poles.len() == 2
            && zeros
                .iter()
                .all(|root| root.real() == 0.0 && root.imaginary() == 0.0);
        let bounded_full = if pdr_fixed {
            stage.number() == 1 && zeros.len() == 2 && poles.len() == 5
        } else if regularized {
            zeros.len() == 6 && poles.len() == 11
        } else {
            matches!((zeros.len(), poles.len()), (0, 4) | (2, 4) | (4, 6))
                || (!profile.is_legacy() && zeros.len() == 2 && poles.len() == 5)
        };
        if !legacy_narrow && !bounded_full {
            if !regularized && zeros.len() == 2 && poles.len() == 2 {
                return Err(ResponseCorrectionUnavailableReason::NonOriginSensorZero {
                    stage_number: stage.number(),
                });
            }
            return Err(
                ResponseCorrectionUnavailableReason::UnsupportedRootCardinality {
                    stage_number: stage.number(),
                    zero_count: zeros.len(),
                    pole_count: poles.len(),
                },
            );
        }
        if !normalization_factor.is_finite() || normalization_factor <= 0.0 {
            return Err(
                ResponseCorrectionUnavailableReason::InvalidNormalizationFactor {
                    stage_number: stage.number(),
                },
            );
        }
        if !normalization_frequency_hz.is_finite() || normalization_frequency_hz <= 0.0 {
            return Err(
                ResponseCorrectionUnavailableReason::InvalidNormalizationFrequency {
                    stage_number: stage.number(),
                },
            );
        }

        if bounded_full {
            let mut analog_zeros = zeros
                .iter()
                .copied()
                .map(ResponseRoot::from)
                .collect::<Vec<_>>();
            let mut analog_poles = poles
                .iter()
                .copied()
                .map(ResponseRoot::from)
                .collect::<Vec<_>>();
            sort_response_roots(&mut analog_zeros);
            sort_response_roots(&mut analog_poles);
            let normalization_magnitude = analog_response_for_roots(
                &analog_zeros,
                &analog_poles,
                normalization_factor,
                normalization_frequency_hz,
            )
            .ok_or(
                ResponseCorrectionUnavailableReason::NonFiniteNormalizationResponse {
                    stage_number: stage.number(),
                },
            )?
            .magnitude();
            if !normalization_magnitude.is_finite() || normalization_magnitude <= 0.0 {
                return Err(
                    ResponseCorrectionUnavailableReason::NonFiniteNormalizationResponse {
                        stage_number: stage.number(),
                    },
                );
            }
            let digital_chain = crate::assess_digital_chain(
                response,
                stage.number(),
                sample_rate_hz,
                config.high_pass_hz(),
                config.low_pass_hz(),
                sensitivity_frequency_hz,
                crate::DigitalChainTolerances::frozen(),
            )
            .map_err(|rejection| {
                ResponseCorrectionUnavailableReason::DigitalChainNotPassbandEquivalent { rejection }
            })?;
            let request = BoundedResponseDesignRequest {
                config,
                sample_rate_hz,
                sensitivity_frequency_hz,
                response,
                shaped_stage_number: stage.number(),
                zeros,
                poles,
                normalization_factor,
                declared_correction_seconds: digital_chain.declared_correction_seconds,
            };
            let reject = |detail| {
                ResponseCorrectionUnavailableReason::BoundedFullResponseRejected { detail }
            };
            let (
                implementation,
                known_residual_delay_seconds,
                minimum_startup_samples,
                section_count,
                residual_fir_tap_count,
                discretization,
            ) = if let Some(coefficients) = pdr_coefficients.filter(|_| pdr_fixed) {
                let design =
                    Box::new(validate_pdr_fixed_response(request, coefficients).map_err(reject)?);
                let (delay, startup, sections, taps) = (
                    design.known_residual_delay_seconds,
                    design.minimum_startup_samples,
                    design.sections().len(),
                    design.residual_fir_taps().len(),
                );
                (
                    ResponseCorrectionImplementation::PdrFixed { design },
                    delay,
                    startup,
                    sections,
                    taps,
                    "direct_stationxml_response+archived_fixed_sos+archived_fixed_fir_residual",
                )
            } else {
                let design = match profile {
                    ResponseCorrectionProfile::LegacyV3 => design_bounded_full_response(request),
                    ResponseCorrectionProfile::CompleteAnchorV4 => {
                        design_bounded_full_response_v2(request)
                    }
                    ResponseCorrectionProfile::CompensatedAnchorV5 => {
                        design_bounded_full_response_v3(request)
                    }
                    ResponseCorrectionProfile::NyquistRegularizedV6 => {
                        design_bounded_full_response_v4(request)
                    }
                    ResponseCorrectionProfile::CompensatedDelaySearchV7 => {
                        design_bounded_full_response_v5(request)
                    }
                    ResponseCorrectionProfile::RpvPhaseSlopeDevelopment => {
                        design_bounded_full_response_rpv_phase_slope(request)
                    }
                    ResponseCorrectionProfile::PdrFixedDevelopment => {
                        return Err(ResponseCorrectionUnavailableReason::MissingPdrFixedResponseCoefficients);
                    }
                }.map_err(reject)?;
                let (delay, startup, sections, taps) = (
                    design.known_residual_delay_seconds,
                    design.minimum_startup_samples,
                    design.sos_sections.len(),
                    design.residual_fir_taps.len(),
                );
                (
                    ResponseCorrectionImplementation::BoundedFull {
                        design: Box::new(design),
                    },
                    delay,
                    startup,
                    sections,
                    taps,
                    if regularized {
                        "direct_stationxml_response+nyquist_averaged_tustin_initializer+registered_real_fir_residual"
                    } else {
                        "direct_stationxml_response+bounded_tustin_rational_initializer+registered_real_fir_residual"
                    },
                )
            };
            return Ok(Self {
                sample_rate_hz,
                high_pass_hz: config.high_pass_hz(),
                low_pass_hz: config.low_pass_hz(),
                sensitivity_frequency_hz,
                response_stage_number: stage.number(),
                response_stage_sha256: stage.decoded_stage_sha256(),
                response_normalization_factor: normalization_factor,
                response_normalization_frequency_hz: normalization_frequency_hz,
                response_normalization_magnitude: normalization_magnitude,
                response_normalization_relative_error: (normalization_magnitude - 1.0).abs(),
                known_residual_delay_seconds,
                minimum_startup_samples,
                section_count,
                residual_fir_tap_count,
                implementation,
                digital_chain,
                discretization,
                sensitivity_anchor: "complete_response_magnitude_at_instrument_sensitivity_frequency",
                direct_form: "sos_direct_form_ii_transposed+causal_fir",
                stable: true,
                lookahead_samples: RESPONSE_CORRECTION_LOOKAHEAD_SAMPLES,
                constant_group_delay_samples: None,
            });
        }

        let mut analog_poles = [ResponseRoot::from(poles[0]), ResponseRoot::from(poles[1])];
        analog_poles.sort_by(|left, right| {
            left.real
                .total_cmp(&right.real)
                .then_with(|| left.imaginary.total_cmp(&right.imaginary))
        });
        validate_analog_poles(stage.number(), analog_poles)?;
        let analog_zeros = [ResponseRoot::from(zeros[0]), ResponseRoot::from(zeros[1])];
        let normalization_magnitude = analog_sensor_response(
            analog_zeros,
            analog_poles,
            normalization_factor,
            normalization_frequency_hz,
        )
        .ok_or(
            ResponseCorrectionUnavailableReason::NonFiniteNormalizationResponse {
                stage_number: stage.number(),
            },
        )?
        .magnitude();
        if !normalization_magnitude.is_finite() || normalization_magnitude <= 0.0 {
            return Err(
                ResponseCorrectionUnavailableReason::NonFiniteNormalizationResponse {
                    stage_number: stage.number(),
                },
            );
        }

        let mapped_left = bilinear_root(analog_poles[0], sample_rate_hz)
            .ok_or(ResponseCorrectionUnavailableReason::NonFiniteDerivedCoefficients)?;
        let mapped_right = bilinear_root(analog_poles[1], sample_rate_hz)
            .ok_or(ResponseCorrectionUnavailableReason::NonFiniteDerivedCoefficients)?;
        let sum = mapped_left.add(mapped_right);
        let product = mapped_left.multiply(mapped_right);
        if !approximately_real(sum) || !approximately_real(product) {
            return Err(ResponseCorrectionUnavailableReason::NonRealDerivedCoefficients);
        }
        let mut correction_high_pass = SecondOrderSectionCoefficients {
            b0: 1.0,
            b1: -sum.real,
            b2: product.real,
            a0: 1.0,
            a1: passband.high_pass.a1,
            a2: passband.high_pass.a2,
        };
        let anchor_omega = 2.0 * core::f64::consts::PI * sensitivity_frequency_hz / sample_rate_hz;
        let anchor_z1 = Complex::new(anchor_omega.cos(), -anchor_omega.sin());
        let anchor_z2 = anchor_z1.multiply(anchor_z1);
        let raw_anchor = section_response(correction_high_pass, anchor_z1, anchor_z2)
            .ok_or(ResponseCorrectionUnavailableReason::NonFiniteAnchorResponse)?
            .magnitude();
        let target_anchor = section_response(passband.high_pass, anchor_z1, anchor_z2)
            .ok_or(ResponseCorrectionUnavailableReason::NonFiniteAnchorResponse)?
            .magnitude();
        if raw_anchor < MIN_ANCHOR_MAGNITUDE || target_anchor < MIN_ANCHOR_MAGNITUDE {
            return Err(ResponseCorrectionUnavailableReason::ZeroAnchorResponse);
        }
        let gain = target_anchor / raw_anchor;
        correction_high_pass.b0 *= gain;
        correction_high_pass.b1 *= gain;
        correction_high_pass.b2 *= gain;
        if !coefficients_are_finite(correction_high_pass)
            || !coefficients_are_finite(passband.low_pass)
        {
            return Err(ResponseCorrectionUnavailableReason::NonFiniteDerivedCoefficients);
        }
        let stable = coefficients_are_stable(correction_high_pass)
            && coefficients_are_stable(passband.low_pass);
        if !stable {
            return Err(ResponseCorrectionUnavailableReason::UnstableDerivedCoefficients);
        }

        // Everything after the sensor is measured rather than modelled: the
        // chain is admitted only if it is equivalent to a pass-through across
        // this detector's passband, to within the tolerances ADR-0035 froze.
        // The measurement is kept whole, so the admission can be re-derived.
        let digital_chain = crate::measure_digital_chain(
            response,
            stage.number(),
            sample_rate_hz,
            config.high_pass_hz(),
            config.low_pass_hz(),
            sensitivity_frequency_hz,
            crate::DigitalChainTolerances::frozen(),
        )
        .map_err(|rejection| {
            ResponseCorrectionUnavailableReason::DigitalChainNotPassbandEquivalent { rejection }
        })?;
        let known_residual_delay_seconds = digital_chain.residual_delay_seconds;

        Ok(Self {
            digital_chain,
            sample_rate_hz,
            high_pass_hz: config.high_pass_hz(),
            low_pass_hz: config.low_pass_hz(),
            sensitivity_frequency_hz,
            response_stage_number: stage.number(),
            response_stage_sha256: stage.decoded_stage_sha256(),
            response_normalization_factor: normalization_factor,
            response_normalization_frequency_hz: normalization_frequency_hz,
            response_normalization_magnitude: normalization_magnitude,
            response_normalization_relative_error: (normalization_magnitude - 1.0).abs(),
            implementation: ResponseCorrectionImplementation::LegacyNarrow {
                analog_zeros,
                analog_poles,
                correction_high_pass,
                low_pass: passband.low_pass,
            },
            known_residual_delay_seconds,
            minimum_startup_samples: 0,
            section_count: 2,
            residual_fir_tap_count: 1,
            discretization: "tustin_sensor_roots_without_prewarp+exact_digital_butterworth_passband",
            sensitivity_anchor: "match_high_pass_magnitude_at_instrument_sensitivity_frequency",
            direct_form: "direct_form_ii_transposed",
            stable,
            lookahead_samples: RESPONSE_CORRECTION_LOOKAHEAD_SAMPLES,
            constant_group_delay_samples: None,
        })
    }

    pub fn response_at(
        &self,
        frequency_hz: f64,
    ) -> Result<CausalResponseCorrectionFrequencyResponse, CausalResponseCorrectionError> {
        if !frequency_hz.is_finite()
            || frequency_hz < 0.0
            || frequency_hz > self.sample_rate_hz / 2.0
        {
            return Err(
                CausalResponseCorrectionError::InvalidFrequencyResponseQuery {
                    frequency_hz,
                    sample_rate_hz: self.sample_rate_hz,
                },
            );
        }
        let omega = 2.0 * core::f64::consts::PI * frequency_hz / self.sample_rate_hz;
        let z1 = Complex::new(omega.cos(), -omega.sin());
        let z2 = z1.multiply(z1);
        let mut response = Complex::new(1.0, 0.0);
        for section in self.implementation.sections() {
            response = response.multiply(
                section_response(section, z1, z2)
                    .ok_or(CausalResponseCorrectionError::NonFiniteFrequencyResponse)?,
            );
        }
        let mut residual = Complex::new(0.0, 0.0);
        for (index, tap) in self
            .implementation
            .residual_fir_taps()
            .iter()
            .copied()
            .enumerate()
        {
            let angle = -omega * f64::from(u32::try_from(index).unwrap_or(u32::MAX));
            residual = residual.add(Complex::new(tap * angle.cos(), tap * angle.sin()));
        }
        response = response.multiply(residual);
        Ok(CausalResponseCorrectionFrequencyResponse {
            frequency_hz,
            magnitude: response.magnitude(),
            phase_radians: response.imaginary.atan2(response.real),
        })
    }

    /// Evaluate the exact admitted instrument response, normalized at an
    /// explicit diagnostic anchor, without applying the inverse.
    ///
    /// # Errors
    ///
    /// Returns [`InstrumentResponseGridError`] when `response` is not the exact
    /// stage bound into this design or a frequency cannot be evaluated within
    /// the admitted response domain.
    pub fn normalized_instrument_response_grid(
        &self,
        response: &AdmittedInstrumentResponse,
        anchor_frequency_hz: f64,
        frequencies_hz: &[f64],
    ) -> Result<Vec<CausalResponseCorrectionFrequencyResponse>, InstrumentResponseGridError> {
        let stage = response
            .stages()
            .iter()
            .find(|stage| stage.number() == self.response_stage_number)
            .ok_or(InstrumentResponseGridError::ResponseStageMismatch)?;
        if stage.decoded_stage_sha256() != self.response_stage_sha256 {
            return Err(InstrumentResponseGridError::ResponseStageMismatch);
        }
        let (zeros, poles) = match &self.implementation {
            ResponseCorrectionImplementation::LegacyNarrow {
                analog_zeros,
                analog_poles,
                ..
            } => (analog_zeros.to_vec(), analog_poles.to_vec()),
            ResponseCorrectionImplementation::BoundedFull { design }
            | ResponseCorrectionImplementation::BoundedDisplacement {
                input_correction: design,
                ..
            } => (design.analog_zeros.clone(), design.analog_poles.clone()),
            ResponseCorrectionImplementation::PdrFixed { design } => {
                if response.decoded_response_sha256().to_hex() != PDR_FIXED_RESPONSE_SHA256 {
                    return Err(InstrumentResponseGridError::ResponseStageMismatch);
                }
                (design.analog_zeros.clone(), design.analog_poles.clone())
            }
        };
        crate::bounded_response_equalizer::normalized_instrument_response_grid(
            crate::bounded_response_equalizer::InstrumentResponseGridRequest {
                response,
                shaped_stage_number: self.response_stage_number,
                sample_rate_hz: self.sample_rate_hz,
                anchor_frequency_hz,
                normalization_factor: self.response_normalization_factor,
                zeros: &zeros,
                poles: &poles,
            },
            frequencies_hz,
        )
        .map_err(|detail| InstrumentResponseGridError::EvaluationRejected { detail })
        .map(|values| {
            frequencies_hz
                .iter()
                .copied()
                .zip(values)
                .map(|(frequency_hz, (real, imaginary))| {
                    CausalResponseCorrectionFrequencyResponse {
                        frequency_hz,
                        magnitude: real.hypot(imaginary),
                        phase_radians: imaginary.atan2(real),
                    }
                })
                .collect()
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum ResponseCorrectionResetReason {
    AssemblerFirstObservation,
    CorrectionStateMissing,
    Gap { duration_nanos: u64 },
    Overlap { duration_nanos: u64 },
    ConflictingDuplicateSource,
    MetadataEpochChanged,
    MetadataSnapshotChanged,
    ResponseChanged,
    SampleRateChanged,
    ExactDesignChanged,
    TransportSessionChanged,
    PhysicalInputUnavailable,
    CorrectionUnavailable,
    ComponentProcessingBasisReset,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ResponseCorrectionContinuity {
    FirstObserved,
    Continuous,
    Reset {
        reasons: Vec<ResponseCorrectionResetReason>,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ResponseCorrectionValidity {
    pub required_warmup_samples: usize,
    pub samples_before_record: usize,
    pub samples_after_record: usize,
    pub valid_from_sample_index: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalResponseCorrectionBasis {
    pub method_identity: &'static str,
    pub independent_reference_identity: &'static str,
    pub config: CausalPassbandConfig,
    pub design: CausalResponseCorrectionDesign,
    pub input_basis: InstrumentSensitivityBasis,
    pub metadata_epoch_sha256: ContentHash,
    pub response_sha256: ContentHash,
    pub retained_response_model_sha256: ContentHash,
    pub response_removed: bool,
    pub passband_limited: bool,
    pub causal: bool,
    pub lookahead_samples: usize,
    pub constant_group_delay_samples: Option<usize>,
    pub phase_semantics: &'static str,
    pub initialization: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CausalResponseCorrectionSamples {
    unit: PhysicalUnit,
    values: Vec<f64>,
    basis: CausalResponseCorrectionBasis,
}

impl CausalResponseCorrectionSamples {
    #[must_use]
    pub const fn unit(&self) -> PhysicalUnit {
        self.unit
    }

    #[must_use]
    pub fn values(&self) -> &[f64] {
        &self.values
    }

    #[must_use]
    pub const fn basis(&self) -> &CausalResponseCorrectionBasis {
        &self.basis
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CausalResponseCorrectionAvailability {
    Available {
        unit: PhysicalUnit,
    },
    Unavailable {
        reason: ResponseCorrectionUnavailableReason,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalResponseCorrectionChannelSummary {
    pub schema_version: &'static str,
    pub correction_identity: &'static str,
    pub capture_record_id: String,
    pub canonical_source: String,
    pub continuity: ResponseCorrectionContinuity,
    pub health_level: WaveformHealthLevel,
    pub detection_recommendation: HealthUseRecommendation,
    pub amplitude_recommendation: HealthUseRecommendation,
    pub availability: CausalResponseCorrectionAvailability,
    pub design: Option<CausalResponseCorrectionDesign>,
    pub validity: Option<ResponseCorrectionValidity>,
    pub input_sample_count: usize,
    pub output_sample_count: usize,
    pub input_scalar_physical_value_sha256: Option<ContentHash>,
    pub output_response_corrected_value_sha256: Option<ContentHash>,
    pub original_record_retained: bool,
    pub scalar_sensitivity_values_retained: bool,
    pub corrected_values_retained: bool,
    pub sample_values_displayed: bool,
    pub response_removed: bool,
    pub passband_limited: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CausalResponseCorrectionChannel {
    summary: CausalResponseCorrectionChannelSummary,
    corrected: Option<CausalResponseCorrectionSamples>,
}

impl CausalResponseCorrectionChannel {
    #[must_use]
    pub const fn summary(&self) -> &CausalResponseCorrectionChannelSummary {
        &self.summary
    }

    #[must_use]
    pub const fn corrected(&self) -> Option<&CausalResponseCorrectionSamples> {
        self.corrected.as_ref()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CausalResponseCorrectionComponentWindowSummary {
    pub schema_version: &'static str,
    pub correction_identity: &'static str,
    pub config: CausalPassbandConfig,
    pub health_assessed_window: HealthAssessedComponentWindowSummary,
    pub channels: Vec<CausalResponseCorrectionChannelSummary>,
    pub corrected_channels: usize,
    pub unavailable_channels: usize,
    pub channels_without_valid_samples: usize,
    pub channels_with_valid_samples: usize,
    pub original_records_retained: bool,
    pub scalar_sensitivity_values_retained: bool,
    pub corrected_values_retained: bool,
    pub sample_values_displayed: bool,
    pub all_channels_response_removed: bool,
    pub passband_limited: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CausalResponseCorrectionComponentWindow {
    channels: Vec<CausalResponseCorrectionChannel>,
    summary: CausalResponseCorrectionComponentWindowSummary,
}

impl CausalResponseCorrectionComponentWindow {
    #[must_use]
    pub fn channels(&self) -> &[CausalResponseCorrectionChannel] {
        &self.channels
    }

    #[must_use]
    pub const fn summary(&self) -> &CausalResponseCorrectionComponentWindowSummary {
        &self.summary
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CausalResponseCorrectionStatistics {
    pub schema_version: &'static str,
    pub input_windows: u64,
    pub input_records: u64,
    pub corrected_records: u64,
    pub unavailable_records: u64,
    pub records_without_valid_samples: u64,
    pub records_with_valid_samples: u64,
    pub state_resets: u64,
    pub explicit_resets: u64,
    pub overload_rejections: u64,
    pub corrected_samples: u64,
    /// Actual model-derivation attempts, excluding retained immutable results.
    pub design_derivations: u64,
    /// Supported designs reused; cached refusals still count as unavailable records.
    pub design_reuses: u64,
    pub tracked_streams: usize,
}

impl CausalResponseCorrectionStatistics {
    pub(crate) fn include(&mut self, other: Self) {
        self.input_windows = self.input_windows.saturating_add(other.input_windows);
        self.input_records = self.input_records.saturating_add(other.input_records);
        self.corrected_records = self
            .corrected_records
            .saturating_add(other.corrected_records);
        self.unavailable_records = self
            .unavailable_records
            .saturating_add(other.unavailable_records);
        self.records_without_valid_samples = self
            .records_without_valid_samples
            .saturating_add(other.records_without_valid_samples);
        self.records_with_valid_samples = self
            .records_with_valid_samples
            .saturating_add(other.records_with_valid_samples);
        self.state_resets = self.state_resets.saturating_add(other.state_resets);
        self.explicit_resets = self.explicit_resets.saturating_add(other.explicit_resets);
        self.overload_rejections = self
            .overload_rejections
            .saturating_add(other.overload_rejections);
        self.corrected_samples = self
            .corrected_samples
            .saturating_add(other.corrected_samples);
        self.design_derivations = self
            .design_derivations
            .saturating_add(other.design_derivations);
        self.design_reuses = self.design_reuses.saturating_add(other.design_reuses);
        self.tracked_streams = self.tracked_streams.saturating_add(other.tracked_streams);
    }
}

#[derive(Clone, Debug, Default)]
struct Counters {
    input_windows: u64,
    input_records: u64,
    corrected_records: u64,
    unavailable_records: u64,
    records_without_valid_samples: u64,
    records_with_valid_samples: u64,
    state_resets: u64,
    explicit_resets: u64,
    overload_rejections: u64,
    corrected_samples: u64,
    design_derivations: u64,
    design_reuses: u64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct StreamKey {
    provider: ProviderId,
    endpoint: EndpointId,
    canonical_source: String,
}

/// Immutable model results are independent of the signal history. Keep only
/// the latest exact request per source, including unavailable results; an
/// incomplete-window barrier must still discard every filter sample.
#[derive(Clone, Debug)]
struct RetainedDesignResult {
    epoch: Arc<AdmittedChannelEpoch>,
    sample_rate_bits: u64,
    sensitivity_frequency_bits: u64,
    unit: PhysicalUnit,
    result: ResponseDesignResult,
}

type ResponseDesignResult =
    Result<Arc<CausalResponseCorrectionDesign>, ResponseCorrectionUnavailableReason>;

#[derive(Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ResponsePreparationKey {
    response_sha256: ContentHash,
    response_schema: &'static str,
    response_parser: &'static str,
    profile: &'static str,
    displacement_startup: Option<&'static str>,
    unit: &'static str,
    sample_rate_bits: u64,
    sensitivity_frequency_bits: u64,
    high_pass_bits: u64,
    low_pass_bits: u64,
    warmup_nanos: u64,
    max_tracked_streams: usize,
    max_samples_per_record: usize,
}

/// Shares identical design calculations during a bounded preparation pass.
/// Each analyzer still binds the result to its own original channel epoch.
#[derive(Debug)]
pub struct ResponsePreparationCache {
    capacity: usize,
    reused_designs: u64,
    results: BTreeMap<ResponsePreparationKey, ResponseDesignResult>,
}

impl ResponsePreparationCache {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            reused_designs: 0,
            results: BTreeMap::new(),
        }
    }

    #[must_use]
    pub const fn reused_designs(&self) -> u64 {
        self.reused_designs
    }
}

impl RetainedDesignResult {
    fn matches(
        &self,
        epoch: &AdmittedChannelEpoch,
        rate: f64,
        frequency: f64,
        unit: PhysicalUnit,
    ) -> bool {
        self.epoch.as_ref() == epoch
            && self.sample_rate_bits == rate.to_bits()
            && self.sensitivity_frequency_bits == frequency.to_bits()
            && self.unit == unit
    }
}

/// Outcome of preparing a response design from pinned metadata.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", content = "detail", rename_all = "snake_case")]
pub enum ResponseDesignPreparation {
    Ready,
    NonPhysical(NonPhysicalReason),
    Unavailable(ResponseCorrectionUnavailableReason),
    Capacity,
}

#[derive(Clone, Copy, Debug, Default)]
struct SectionState {
    s1: f64,
    s2: f64,
}

impl SectionState {
    fn run(&mut self, coefficients: SecondOrderSectionCoefficients, input: f64) -> f64 {
        let output = self.s1 + coefficients.b0 * input;
        self.s1 = self.s2 + coefficients.b1 * input - coefficients.a1 * output;
        self.s2 = coefficients.b2 * input - coefficients.a2 * output;
        output
    }
}

#[derive(Clone, Debug)]
struct FirState {
    history: Vec<f64>,
    next: usize,
}

impl FirState {
    fn new(tap_count: usize) -> Self {
        Self {
            history: vec![0.0; tap_count],
            next: 0,
        }
    }

    fn run(&mut self, taps: &[f64], input: f64) -> f64 {
        self.history[self.next] = input;
        let mut output = 0.0_f64;
        for (tap_index, tap) in taps.iter().copied().enumerate() {
            let history_index = (self.next + taps.len() - tap_index) % taps.len();
            output = tap.mul_add(self.history[history_index], output);
        }
        self.next = (self.next + 1) % taps.len();
        output
    }
}

#[derive(Clone, Debug)]
struct StreamCorrectionState {
    design: Arc<CausalResponseCorrectionDesign>,
    sections: Vec<SectionState>,
    residual_fir: FirState,
    processed_samples: usize,
}

impl StreamCorrectionState {
    fn new(design: Arc<CausalResponseCorrectionDesign>) -> Self {
        let section_count = design.section_count;
        let tap_count = design.residual_fir_tap_count;
        Self {
            design,
            sections: vec![SectionState::default(); section_count],
            residual_fir: FirState::new(tap_count),
            processed_samples: 0,
        }
    }
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum CausalResponseCorrectionError {
    #[error("component, health, and retained-record summaries disagree")]
    WindowSummaryMismatch,
    #[error("tracked response-correction stream capacity {capacity} is full")]
    TrackedStreamCapacityExceeded { capacity: usize },
    #[error("record has {actual} samples; response-correction maximum is {maximum}")]
    SampleCapacityExceeded { actual: usize, maximum: usize },
    #[error("non-finite response-correction input at sample {sample_index}")]
    NonFiniteInput { sample_index: usize },
    #[error("non-finite response-correction {stage} output at sample {sample_index}")]
    NonFiniteOutput {
        stage: &'static str,
        sample_index: usize,
    },
    #[error("response-correction sample arithmetic overflow")]
    SampleArithmeticOverflow,
    #[error("response-correction time arithmetic overflow")]
    TimeArithmeticOverflow,
    #[error("response-correction statistics counter overflow")]
    CounterOverflow,
    #[error(
        "invalid response-correction frequency query {frequency_hz} Hz for {sample_rate_hz} Hz sampling"
    )]
    InvalidFrequencyResponseQuery {
        frequency_hz: f64,
        sample_rate_hz: f64,
    },
    #[error("non-finite response-correction frequency response")]
    NonFiniteFrequencyResponse,
}

#[derive(Clone, Debug)]
pub struct CausalResponseCorrectionAnalyzer {
    config: CausalPassbandConfig,
    profile: ResponseCorrectionProfile,
    pdr_response_coefficients: Option<PdrResponseCoefficients>,
    displacement: Option<DisplacementStartup>,
    displacement_prepared_only: bool,
    streams: BTreeMap<StreamKey, StreamCorrectionState>,
    design_results: BTreeMap<String, Arc<RetainedDesignResult>>,
    counters: Counters,
}

impl CausalResponseCorrectionAnalyzer {
    #[must_use]
    pub fn new(config: CausalPassbandConfig) -> Self {
        Self::with_profile(config, ResponseCorrectionProfile::LegacyV3)
    }

    #[must_use]
    pub fn with_profile(config: CausalPassbandConfig, profile: ResponseCorrectionProfile) -> Self {
        Self {
            config,
            profile,
            pdr_response_coefficients: None,
            displacement: None,
            displacement_prepared_only: false,
            streams: BTreeMap::new(),
            design_results: BTreeMap::new(),
            counters: Counters::default(),
        }
    }

    #[must_use]
    pub const fn config(&self) -> CausalPassbandConfig {
        self.config
    }

    pub(crate) fn set_pdr_response_coefficients(&mut self, coefficients: PdrResponseCoefficients) {
        if self.profile == ResponseCorrectionProfile::PdrFixedDevelopment {
            self.pdr_response_coefficients = Some(coefficients);
        }
    }

    /// Separate native-rate physical measurement on the fixed development band.
    pub fn development_displacement(
        limits: CausalPassbandConfig,
        profile: ResponseCorrectionProfile,
    ) -> Result<Self, crate::CausalPassbandError> {
        Self::development_displacement_with_startup(limits, profile, DisplacementStartup::Fixed)
    }

    /// Measures displacement using the selected startup rule for the fused response.
    pub fn development_displacement_with_startup(
        limits: CausalPassbandConfig,
        profile: ResponseCorrectionProfile,
        startup: DisplacementStartup,
    ) -> Result<Self, crate::CausalPassbandError> {
        let config = CausalPassbandConfig::new(
            0.075,
            20.0,
            DEVELOPMENT_DISPLACEMENT_WARMUP_NANOS,
            limits.max_tracked_streams(),
            limits.max_samples_per_record(),
        )?;
        let mut analyzer = Self::with_profile(config, profile);
        analyzer.displacement = Some(startup);
        Ok(analyzer)
    }

    /// Restricts displacement intake to immutable designs from the preparation path.
    pub fn require_prepared_displacement_responses(&mut self) {
        self.displacement_prepared_only = self.displacement.is_some();
    }

    const fn identity(&self) -> &'static str {
        if let Some(startup) = self.displacement {
            startup.identity()
        } else {
            self.profile.identity()
        }
    }

    const fn channel_schema(&self) -> &'static str {
        if self.displacement.is_some() {
            "eew.causal-displacement-channel.summary/1"
        } else {
            self.profile.channel_schema()
        }
    }

    const fn window_schema(&self) -> &'static str {
        if self.displacement.is_some() {
            "eew.causal-displacement-window.summary/1"
        } else {
            self.profile.window_schema()
        }
    }

    /// Derives an immutable design at the declared metadata sample rate.
    /// Stream admission still checks the record's exact epoch and inputs.
    pub fn prepare_epoch(
        &mut self,
        epoch: &AdmittedChannelEpoch,
    ) -> Result<ResponseDesignPreparation, CausalResponseCorrectionError> {
        self.prepare(epoch, None)
    }

    /// Prepares the original epoch, reusing a design only when its inputs match.
    pub fn prepare_epoch_with_cache(
        &mut self,
        epoch: &AdmittedChannelEpoch,
        cache: &mut ResponsePreparationCache,
    ) -> Result<ResponseDesignPreparation, CausalResponseCorrectionError> {
        self.prepare(epoch, Some(cache))
    }

    fn prepare(
        &mut self,
        epoch: &AdmittedChannelEpoch,
        cache: Option<&mut ResponsePreparationCache>,
    ) -> Result<ResponseDesignPreparation, CausalResponseCorrectionError> {
        let (unit, basis) = match crate::normalization::physical_sensitivity_basis(epoch) {
            Ok(basis) => basis,
            Err(reason) => return Ok(ResponseDesignPreparation::NonPhysical(reason)),
        };
        if let Some(reason) = self.registered_response_refusal(epoch, unit) {
            return Ok(ResponseDesignPreparation::Unavailable(reason));
        }
        let source = epoch.source().canonical();
        let rate = epoch.sample_rate_hz();
        let frequency = basis.sensitivity_frequency_hz();
        let result = if let Some(retained) = self
            .design_results
            .get(source)
            .filter(|retained| retained.matches(epoch, rate, frequency, unit))
        {
            retained.result.clone()
        } else if self.can_retain_design(source) {
            self.derive_design(source, epoch, rate, frequency, unit, cache)?
        } else {
            return Ok(ResponseDesignPreparation::Capacity);
        };
        Ok(match result {
            Ok(_) => ResponseDesignPreparation::Ready,
            Err(reason) => ResponseDesignPreparation::Unavailable(reason),
        })
    }

    fn can_retain_design(&self, source: &str) -> bool {
        self.design_results.contains_key(source)
            || self.design_results.len() < self.config.max_tracked_streams()
    }

    fn registered_response_refusal(
        &self,
        epoch: &AdmittedChannelEpoch,
        unit: PhysicalUnit,
    ) -> Option<ResponseCorrectionUnavailableReason> {
        let source = epoch.source().canonical();
        let (snapshot, response, expected_epoch, refusal) = match self.profile {
            ResponseCorrectionProfile::RpvPhaseSlopeDevelopment => (
                RPV_PHASE_SLOPE_SNAPSHOT_SHA256,
                RPV_PHASE_SLOPE_RESPONSE_SHA256,
                registered_rpv_phase_slope_epoch(source),
                ResponseCorrectionUnavailableReason::OutsideRegisteredRpvPhaseSlopeResponse,
            ),
            ResponseCorrectionProfile::PdrFixedDevelopment => (
                PDR_FIXED_SNAPSHOT_SHA256,
                PDR_FIXED_RESPONSE_SHA256,
                registered_pdr_fixed_epoch(source),
                ResponseCorrectionUnavailableReason::OutsideRegisteredPdrFixedResponse,
            ),
            _ => return None,
        };
        if self.displacement.is_some()
            || unit != PhysicalUnit::MetresPerSecond
            || !expected_epoch.is_some_and(|expected| epoch.epoch_sha256().to_hex() == expected)
            || epoch.snapshot_sha256().to_hex() != snapshot
            || !epoch
                .response_sha256()
                .is_some_and(|hash| hash.to_hex() == response)
        {
            return Some(refusal);
        }
        // The shared cache only stores a PDR design after verifying the fixed
        // immutable artifacts. Repeat the possession check before cache lookup.
        if self.profile == ResponseCorrectionProfile::PdrFixedDevelopment
            && self.pdr_response_coefficients.is_none()
        {
            return Some(ResponseCorrectionUnavailableReason::MissingPdrFixedResponseCoefficients);
        }
        None
    }

    fn derive_design(
        &mut self,
        source: &str,
        epoch: &AdmittedChannelEpoch,
        sample_rate_hz: f64,
        frequency: f64,
        unit: PhysicalUnit,
        cache: Option<&mut ResponsePreparationCache>,
    ) -> Result<ResponseDesignResult, CausalResponseCorrectionError> {
        let request = cache.and_then(|cache| {
            let response = epoch.instrument_response()?;
            if epoch.calibration_support() != &CalibrationSupport::CompleteResponse {
                return None;
            }
            // The decoded response identifies the full response independently of
            // the snapshot. Its parser generation identifies how it was admitted.
            let key = ResponsePreparationKey {
                response_sha256: response.decoded_response_sha256(),
                response_schema: response.schema_version(),
                response_parser: response.parser_identity(),
                profile: self.profile.identity(),
                displacement_startup: self.displacement.map(DisplacementStartup::identity),
                unit: unit.stationxml_symbol(),
                sample_rate_bits: sample_rate_hz.to_bits(),
                sensitivity_frequency_bits: frequency.to_bits(),
                high_pass_bits: self.config.high_pass_hz().to_bits(),
                low_pass_bits: self.config.low_pass_hz().to_bits(),
                warmup_nanos: self.config.warmup_duration_nanos(),
                max_tracked_streams: self.config.max_tracked_streams(),
                max_samples_per_record: self.config.max_samples_per_record(),
            };
            Some((cache, key))
        });
        let result = if let Some((cache, key)) = request {
            if let Some(result) = cache.results.get(&key) {
                cache.reused_designs = cache.reused_designs.saturating_add(1);
                result.clone()
            } else {
                let result = self.compute_design(epoch, sample_rate_hz, frequency, unit)?;
                if cache.results.len() < cache.capacity {
                    cache.results.insert(key, result.clone());
                }
                result
            }
        } else {
            self.compute_design(epoch, sample_rate_hz, frequency, unit)?
        };

        // Design requests are separate from per-delivery-path filter history.
        if self.can_retain_design(source) {
            self.design_results.insert(
                source.to_owned(),
                Arc::new(RetainedDesignResult {
                    epoch: Arc::new(epoch.clone()),
                    sample_rate_bits: sample_rate_hz.to_bits(),
                    sensitivity_frequency_bits: frequency.to_bits(),
                    unit,
                    result: result.clone(),
                }),
            );
        }
        Ok(result)
    }

    fn compute_design(
        &mut self,
        epoch: &AdmittedChannelEpoch,
        sample_rate_hz: f64,
        frequency: f64,
        unit: PhysicalUnit,
    ) -> Result<ResponseDesignResult, CausalResponseCorrectionError> {
        bump(&mut self.counters.design_derivations)?;
        let result = if epoch.calibration_support() != &CalibrationSupport::CompleteResponse {
            Err(
                ResponseCorrectionUnavailableReason::CalibrationNotComplete {
                    observed: epoch.calibration_support().clone(),
                },
            )
        } else if let Some(response) = epoch.instrument_response() {
            if response.sensitivity().is_none() {
                Err(ResponseCorrectionUnavailableReason::MissingInstrumentSensitivity)
            } else {
                CausalResponseCorrectionDesign::for_response_with_coefficients(
                    self.config,
                    sample_rate_hz,
                    frequency,
                    response,
                    self.profile,
                    self.pdr_response_coefficients.as_ref(),
                )
            }
        } else {
            Err(ResponseCorrectionUnavailableReason::MissingResponseModel)
        }
        .and_then(|design| {
            if let Some(startup) = self.displacement {
                design.into_development_displacement(unit, startup)
            } else {
                Ok(design)
            }
        })
        .map(Arc::new);
        Ok(result)
    }

    pub fn process_window(
        &mut self,
        window: &AssembledComponentWindow,
        health: &HealthAssessedComponentWindowSummary,
    ) -> Result<CausalResponseCorrectionComponentWindow, CausalResponseCorrectionError> {
        let mut prior_states = BTreeMap::new();
        let mut prior_design_results = BTreeMap::new();
        for record in window.records() {
            let key = stream_key(record);
            prior_states
                .entry(key.clone())
                .or_insert_with(|| self.streams.get(&key).cloned());
            prior_design_results
                .entry(key.canonical_source)
                .or_insert_with_key(|source| self.design_results.get(source).cloned());
        }
        let prior_counters = self.counters.clone();
        match self.process_window_inner(window, health) {
            Ok(processed) => Ok(processed),
            Err(error) => {
                for (key, state) in prior_states {
                    if let Some(state) = state {
                        self.streams.insert(key, state);
                    } else {
                        self.streams.remove(&key);
                    }
                }
                for (key, result) in prior_design_results {
                    if let Some(result) = result {
                        self.design_results.insert(key, result);
                    } else {
                        self.design_results.remove(&key);
                    }
                }
                self.counters = prior_counters;
                if matches!(
                    error,
                    CausalResponseCorrectionError::TrackedStreamCapacityExceeded { .. }
                        | CausalResponseCorrectionError::SampleCapacityExceeded { .. }
                ) {
                    bump(&mut self.counters.overload_rejections)?;
                }
                Err(error)
            }
        }
    }

    /// Discards the causal history of exactly these canonical sources.
    ///
    /// The station-local half of the incomplete-window barrier. Every stateful
    /// stage of the product path exposes this shape so one incomplete station
    /// window clears that station and nothing else: a global reset would make
    /// every station's science depend on the least reliable station in the
    /// network.
    ///
    /// Returns how many streams were forgotten, which is zero when none of the
    /// named sources had history yet.
    /// Immutable design results remain bounded and reusable; no samples survive.
    pub fn reset_sources(
        &mut self,
        sources: &std::collections::BTreeSet<String>,
    ) -> Result<usize, CausalResponseCorrectionError> {
        let matched: Vec<_> = self
            .streams
            .keys()
            .filter(|key| sources.contains(&key.canonical_source))
            .cloned()
            .collect();
        for key in &matched {
            self.streams.remove(key);
        }
        if !matched.is_empty() {
            bump(&mut self.counters.explicit_resets)?;
        }
        Ok(matched.len())
    }

    /// Discards all signal history while retaining bounded immutable model results.
    pub fn reset(&mut self) -> Result<(), CausalResponseCorrectionError> {
        let next = self
            .counters
            .explicit_resets
            .checked_add(1)
            .ok_or(CausalResponseCorrectionError::CounterOverflow)?;
        self.streams.clear();
        self.counters.explicit_resets = next;
        Ok(())
    }

    #[must_use]
    pub fn statistics(&self) -> CausalResponseCorrectionStatistics {
        CausalResponseCorrectionStatistics {
            schema_version: "eew.causal-response-correction.statistics/2",
            input_windows: self.counters.input_windows,
            input_records: self.counters.input_records,
            corrected_records: self.counters.corrected_records,
            unavailable_records: self.counters.unavailable_records,
            records_without_valid_samples: self.counters.records_without_valid_samples,
            records_with_valid_samples: self.counters.records_with_valid_samples,
            state_resets: self.counters.state_resets,
            explicit_resets: self.counters.explicit_resets,
            overload_rejections: self.counters.overload_rejections,
            corrected_samples: self.counters.corrected_samples,
            design_derivations: self.counters.design_derivations,
            design_reuses: self.counters.design_reuses,
            tracked_streams: self.streams.len(),
        }
    }

    fn process_window_inner(
        &mut self,
        window: &AssembledComponentWindow,
        health: &HealthAssessedComponentWindowSummary,
    ) -> Result<CausalResponseCorrectionComponentWindow, CausalResponseCorrectionError> {
        if window.summary() != &health.component_window
            || window.channels().len() != window.summary().components.len()
            || window.channels().len() != health.channels.len()
        {
            return Err(CausalResponseCorrectionError::WindowSummaryMismatch);
        }
        let mut channels = Vec::with_capacity(window.channels().len());
        for ((channel, component), channel_health) in window
            .channels()
            .iter()
            .zip(&window.summary().components)
            .zip(&health.channels)
        {
            // ADR-0034: one pass per channel per window, not per record.
            let record = channel
                .representative()
                .ok_or(CausalResponseCorrectionError::WindowSummaryMismatch)?;
            if component.normalization.capture_record_id != record.input_record_id()
                || channel_health.capture_record_id != record.input_record_id()
                || component.normalization.canonical_source != canonical_source(record)
                || channel_health.canonical_source != canonical_source(record)
            {
                return Err(CausalResponseCorrectionError::WindowSummaryMismatch);
            }
            channels.push(self.process_channel(channel, component, channel_health)?);
        }
        let corrected_channels = channels
            .iter()
            .filter(|channel| channel.corrected.is_some())
            .count();
        let unavailable_channels = channels.len().saturating_sub(corrected_channels);
        let channels_without_valid_samples = channels
            .iter()
            .filter(|channel| {
                channel
                    .summary
                    .validity
                    .as_ref()
                    .is_some_and(|validity| validity.valid_from_sample_index.is_none())
            })
            .count();
        let channels_with_valid_samples = channels
            .iter()
            .filter(|channel| {
                channel
                    .summary
                    .validity
                    .as_ref()
                    .is_some_and(|validity| validity.valid_from_sample_index.is_some())
            })
            .count();
        let scalar_sensitivity_values_retained = channels
            .iter()
            .any(|channel| channel.summary.scalar_sensitivity_values_retained);
        let channel_summaries = channels
            .iter()
            .map(|channel| channel.summary.clone())
            .collect();
        bump(&mut self.counters.input_windows)?;
        let summary = CausalResponseCorrectionComponentWindowSummary {
            schema_version: self.window_schema(),
            correction_identity: self.identity(),
            config: self.config,
            health_assessed_window: health.clone(),
            channels: channel_summaries,
            corrected_channels,
            unavailable_channels,
            channels_without_valid_samples,
            channels_with_valid_samples,
            original_records_retained: true,
            scalar_sensitivity_values_retained,
            corrected_values_retained: corrected_channels > 0,
            sample_values_displayed: false,
            all_channels_response_removed: !channels.is_empty() && unavailable_channels == 0,
            passband_limited: true,
            experimental: true,
            warning_capability: false,
            qualification: if self.profile.is_legacy() {
                "bounded causal passband-limited correction for registered legacy two-zero/two-pole and ADR-0038 full-response subsets only; not generic evalresp equivalence, scientific accuracy, or operational qualification"
            } else if self.profile == ResponseCorrectionProfile::NyquistRegularizedV6 {
                "versioned complete-anchor correction restricted to the explicitly Nyquist-regularized two-origin-zero/six-zero/eleven-pole subset; previous root families are refused; unchanged fitted target, causal residual and transient limits; not generic evalresp equivalence, scientific accuracy, or operational qualification"
            } else if self.profile == ResponseCorrectionProfile::CompensatedDelaySearchV7 {
                "versioned complete-anchor correction including bounded two-zero/five-pole responses; each channel selects the smallest registered equalization delay of seven to fifty samples that meets the unchanged causal residual and transient limits; not generic evalresp equivalence, scientific accuracy, or operational qualification"
            } else {
                "versioned complete-anchor correction including bounded two-zero/five-pole responses; unchanged causal residual and transient limits; not generic evalresp equivalence, scientific accuracy, or operational qualification"
            },
        };
        Ok(CausalResponseCorrectionComponentWindow { channels, summary })
    }

    fn process_channel(
        &mut self,
        channel: &crate::ComponentChannelWindow,
        component: &ComponentRecordSummary,
        health: &crate::ChannelWaveformHealthSummary,
    ) -> Result<CausalResponseCorrectionChannel, CausalResponseCorrectionError> {
        let record = channel
            .representative()
            .ok_or(CausalResponseCorrectionError::WindowSummaryMismatch)?;
        let key = stream_key(record);
        let sample_rate_hz = record.admitted_miniseed().effective_sample_rate_hz();
        let had_state = self.streams.contains_key(&key);
        let (mut continuity, reset_existing) =
            correction_continuity(component, self.streams.get(&key), sample_rate_hz);

        let unavailable = if !channel.continuous_processing_eligible() {
            Some((
                ResponseCorrectionUnavailableReason::ComponentProcessingBasisUnavailable {
                    reset_count: channel.processing().reset_reasons.len(),
                },
                ResponseCorrectionResetReason::ComponentProcessingBasisReset,
            ))
        } else if self.displacement.is_some()
            && health.amplitude_recommendation == HealthUseRecommendation::Exclude
        {
            Some((
                ResponseCorrectionUnavailableReason::DisplacementAmplitudeExcluded,
                ResponseCorrectionResetReason::PhysicalInputUnavailable,
            ))
        } else {
            None
        };
        if let Some((reason, reset)) = unavailable {
            if had_state {
                self.clear_unavailable_state(&key, true, &mut continuity, reset)?;
            } else {
                continuity = append_reset_reason(continuity, reset);
            }
            bump(&mut self.counters.input_records)?;
            bump(&mut self.counters.unavailable_records)?;
            return Ok(unavailable_channel(
                self, record, health, continuity, reason, None, None,
            ));
        }

        // The channel's samples for *this window*, across however many records
        // contributed to it. Component assembly has already proven that every
        // contributor shares one continuous timing and response basis. A channel whose
        // representative is physical but one of whose later records is not has
        // no window to correct, and that is an unavailable window rather than a
        // disagreement between summaries: on a real archive it happens whenever
        // a channel's response coverage ends partway through a second, and
        // raising it as a fault poisoned the pipeline for every later window.
        let window_values = channel.physical_values();
        let physical = match (record.physical(), &window_values) {
            (PhysicalSampleState::Available(samples), Some(_)) => samples,
            (PhysicalSampleState::Available(_), None) => {
                self.clear_unavailable_state(
                    &key,
                    had_state,
                    &mut continuity,
                    ResponseCorrectionResetReason::PhysicalInputUnavailable,
                )?;
                bump(&mut self.counters.input_records)?;
                bump(&mut self.counters.unavailable_records)?;
                return Ok(unavailable_channel(
                    self,
                    record,
                    health,
                    continuity,
                    ResponseCorrectionUnavailableReason::PartialPhysicalCoverage,
                    None,
                    None,
                ));
            }
            (PhysicalSampleState::Unavailable { reason }, _) => {
                self.clear_unavailable_state(
                    &key,
                    had_state,
                    &mut continuity,
                    ResponseCorrectionResetReason::PhysicalInputUnavailable,
                )?;
                bump(&mut self.counters.input_records)?;
                bump(&mut self.counters.unavailable_records)?;
                return Ok(unavailable_channel(
                    self,
                    record,
                    health,
                    continuity,
                    ResponseCorrectionUnavailableReason::PhysicalInputUnavailable {
                        detail: reason.clone(),
                    },
                    None,
                    None,
                ));
            }
        };
        let values: &[f64] = window_values
            .as_deref()
            .ok_or(CausalResponseCorrectionError::WindowSummaryMismatch)?;
        let sample_count = values.len();
        if sample_count > self.config.max_samples_per_record() {
            return Err(CausalResponseCorrectionError::SampleCapacityExceeded {
                actual: sample_count,
                maximum: self.config.max_samples_per_record(),
            });
        }
        let input_hash = value_hash(
            b"eew-response-correction-input-scalar-sample-bits-v1\0",
            physical.unit(),
            values,
            None,
        );
        let epoch = record.metadata().epoch();
        let reusable_design = self.streams.get(&key).and_then(|state| {
            (matches!(component.metadata_continuity, MetadataContinuity::Unchanged)
                && matches!(component.rate_continuity, RateContinuity::Unchanged)
                && matches!(component.response_continuity, ResponseContinuity::Unchanged)
                && state.design.sample_rate_hz.to_bits() == sample_rate_hz.to_bits())
            .then(|| state.design.clone())
        });
        let frequency = physical.basis().sensitivity_frequency_hz();
        let source = &key.canonical_source;
        let retained = self
            .design_results
            .get(source)
            .filter(|retained| retained.matches(epoch, sample_rate_hz, frequency, physical.unit()));
        // The shared preparation cache is keyed by decoded response. The
        // registered profile also requires the exact original channel epoch.
        let design_result =
            if let Some(reason) = self.registered_response_refusal(epoch, physical.unit()) {
                Err(reason)
            } else if let Some(retained) = retained {
                if retained.result.is_ok() {
                    bump(&mut self.counters.design_reuses)?;
                }
                retained.result.clone()
            } else if let Some(design) = reusable_design {
                // Preserve state-local reuse when the independent result cache is
                // full. Cache pressure never changes scientific admission.
                bump(&mut self.counters.design_reuses)?;
                Ok(design)
            } else if self.displacement_prepared_only {
                Err(ResponseCorrectionUnavailableReason::DisplacementResponseNotPrepared)
            } else {
                self.derive_design(
                    source,
                    epoch,
                    sample_rate_hz,
                    frequency,
                    physical.unit(),
                    None,
                )?
            };
        let design = match design_result {
            Ok(design) => design,
            Err(reason) => {
                self.clear_unavailable_state(
                    &key,
                    had_state,
                    &mut continuity,
                    ResponseCorrectionResetReason::CorrectionUnavailable,
                )?;
                bump(&mut self.counters.input_records)?;
                bump(&mut self.counters.unavailable_records)?;
                return Ok(unavailable_channel(
                    self,
                    record,
                    health,
                    continuity,
                    reason,
                    Some(input_hash),
                    None,
                ));
            }
        };

        if !had_state && self.streams.len() >= self.config.max_tracked_streams() {
            return Err(
                CausalResponseCorrectionError::TrackedStreamCapacityExceeded {
                    capacity: self.config.max_tracked_streams(),
                },
            );
        }
        if reset_existing {
            self.streams
                .insert(key.clone(), StreamCorrectionState::new(design.clone()));
            bump(&mut self.counters.state_resets)?;
        } else if !had_state {
            self.streams
                .insert(key.clone(), StreamCorrectionState::new(design.clone()));
        }
        let state = self
            .streams
            .get_mut(&key)
            .ok_or(CausalResponseCorrectionError::WindowSummaryMismatch)?;
        if state.design != design {
            return Err(CausalResponseCorrectionError::WindowSummaryMismatch);
        }
        let samples_before_record = state.processed_samples;
        let mut output = Vec::with_capacity(sample_count);
        let sections = design.implementation.sections();
        let residual_fir_taps = design.implementation.residual_fir_taps();
        for (sample_index, input) in values.iter().copied().enumerate() {
            if !input.is_finite() {
                return Err(CausalResponseCorrectionError::NonFiniteInput { sample_index });
            }
            let mut corrected_value = input;
            for (section, section_state) in sections.iter().copied().zip(&mut state.sections) {
                corrected_value = section_state.run(section, corrected_value);
                if !corrected_value.is_finite() {
                    return Err(CausalResponseCorrectionError::NonFiniteOutput {
                        stage: "response_correction_sos",
                        sample_index,
                    });
                }
            }
            corrected_value = state.residual_fir.run(residual_fir_taps, corrected_value);
            if !corrected_value.is_finite() {
                return Err(CausalResponseCorrectionError::NonFiniteOutput {
                    stage: "response_correction_residual_fir",
                    sample_index,
                });
            }
            output.push(corrected_value);
        }
        state.processed_samples = state
            .processed_samples
            .checked_add(sample_count)
            .ok_or(CausalResponseCorrectionError::SampleArithmeticOverflow)?;
        let samples_after_record = state.processed_samples;
        let required_warmup_samples = if self.displacement.is_some() {
            design.minimum_startup_samples
        } else {
            duration_samples(self.config.warmup_duration_nanos(), sample_rate_hz)?
                .max(design.minimum_startup_samples)
        };
        let valid_from_sample_index =
            valid_from_sample_index(required_warmup_samples, samples_before_record, sample_count);
        let validity = ResponseCorrectionValidity {
            required_warmup_samples,
            samples_before_record,
            samples_after_record,
            valid_from_sample_index,
        };
        let output_unit = if self.displacement.is_some() {
            PhysicalUnit::Metres
        } else {
            physical.unit()
        };
        let output_hash = value_hash(
            b"eew-response-correction-output-sample-bits-v1\0",
            output_unit,
            &output,
            Some(&design),
        );
        let response = epoch
            .instrument_response()
            .ok_or(CausalResponseCorrectionError::WindowSummaryMismatch)?;
        let response_sha256 = epoch
            .response_sha256()
            .ok_or(CausalResponseCorrectionError::WindowSummaryMismatch)?;
        let corrected = CausalResponseCorrectionSamples {
            unit: output_unit,
            values: output,
            basis: CausalResponseCorrectionBasis {
                method_identity: self.identity(),
                independent_reference_identity: CAUSAL_RESPONSE_CORRECTION_REFERENCE_IDENTITY,
                config: self.config,
                design: design.as_ref().clone(),
                input_basis: physical.basis().clone(),
                metadata_epoch_sha256: epoch.epoch_sha256(),
                response_sha256,
                retained_response_model_sha256: response.retained_model_sha256(),
                response_removed: true,
                passband_limited: true,
                causal: true,
                lookahead_samples: RESPONSE_CORRECTION_LOOKAHEAD_SAMPLES,
                constant_group_delay_samples: None,
                phase_semantics: match &design.implementation {
                    ResponseCorrectionImplementation::LegacyNarrow { .. } => {
                        "frequency_dependent_causal_iir_no_constant_group_delay_claim"
                    }
                    ResponseCorrectionImplementation::BoundedFull { .. }
                        if self.profile == ResponseCorrectionProfile::CompensatedDelaySearchV7 =>
                    {
                        "fourth_order_highpass+fourth_order_lowpass_frequency_dependent_phase_plus_declared_seven_to_fifty_sample_equalization_delay_with_bounded_residual"
                    }
                    ResponseCorrectionImplementation::BoundedFull { .. }
                    | ResponseCorrectionImplementation::PdrFixed { .. } => {
                        "fourth_order_highpass+fourth_order_lowpass_frequency_dependent_phase_plus_seven_sample_equalization_delay_with_bounded_residual"
                    }
                    ResponseCorrectionImplementation::BoundedDisplacement { .. } => {
                        "causal_band_limited_displacement_with_frequency_dependent_phase_and_original_equalization_delay"
                    }
                },
                initialization: "zero_state_after_visible_reset_with_post_reset_warmup",
            },
        };
        bump(&mut self.counters.input_records)?;
        bump(&mut self.counters.corrected_records)?;
        if valid_from_sample_index.is_some() {
            bump(&mut self.counters.records_with_valid_samples)?;
        } else {
            bump(&mut self.counters.records_without_valid_samples)?;
        }
        bump_by(
            &mut self.counters.corrected_samples,
            u64::try_from(sample_count)
                .map_err(|_| CausalResponseCorrectionError::SampleArithmeticOverflow)?,
        )?;
        let summary = CausalResponseCorrectionChannelSummary {
            schema_version: self.channel_schema(),
            correction_identity: self.identity(),
            capture_record_id: record.input_record_id().to_owned(),
            canonical_source: canonical_source(record).to_owned(),
            continuity,
            health_level: health.level,
            detection_recommendation: health.detection_recommendation,
            amplitude_recommendation: health.amplitude_recommendation,
            availability: CausalResponseCorrectionAvailability::Available { unit: output_unit },
            design: Some(design.as_ref().clone()),
            validity: Some(validity),
            input_sample_count: sample_count,
            output_sample_count: corrected.values.len(),
            input_scalar_physical_value_sha256: Some(input_hash),
            output_response_corrected_value_sha256: Some(output_hash),
            original_record_retained: true,
            scalar_sensitivity_values_retained: true,
            corrected_values_retained: true,
            sample_values_displayed: false,
            response_removed: true,
            passband_limited: true,
            experimental: true,
            warning_capability: false,
            qualification: if self.profile.is_legacy() {
                "causal sensitivity-anchored response correction for a registered legacy narrow or ADR-0038 bounded full-response subset; passband limited and experimental"
            } else {
                "versioned complete-anchor causal correction with a bounded two-zero/five-pole extension; passband limited and experimental"
            },
        };
        Ok(CausalResponseCorrectionChannel {
            summary,
            corrected: Some(corrected),
        })
    }

    fn clear_unavailable_state(
        &mut self,
        key: &StreamKey,
        had_state: bool,
        continuity: &mut ResponseCorrectionContinuity,
        reason: ResponseCorrectionResetReason,
    ) -> Result<(), CausalResponseCorrectionError> {
        if had_state {
            self.streams.remove(key);
            *continuity = append_reset_reason(continuity.clone(), reason);
            bump(&mut self.counters.state_resets)?;
        }
        Ok(())
    }
}

fn unavailable_channel(
    analyzer: &CausalResponseCorrectionAnalyzer,
    record: &NormalizedWaveformRecord,
    health: &crate::ChannelWaveformHealthSummary,
    continuity: ResponseCorrectionContinuity,
    reason: ResponseCorrectionUnavailableReason,
    input_hash: Option<ContentHash>,
    design: Option<CausalResponseCorrectionDesign>,
) -> CausalResponseCorrectionChannel {
    CausalResponseCorrectionChannel {
        summary: CausalResponseCorrectionChannelSummary {
            schema_version: analyzer.channel_schema(),
            correction_identity: analyzer.identity(),
            capture_record_id: record.input_record_id().to_owned(),
            canonical_source: canonical_source(record).to_owned(),
            continuity,
            health_level: health.level,
            detection_recommendation: health.detection_recommendation,
            amplitude_recommendation: health.amplitude_recommendation,
            availability: CausalResponseCorrectionAvailability::Unavailable { reason },
            design,
            validity: None,
            input_sample_count: record.original_samples().len(),
            output_sample_count: 0,
            input_scalar_physical_value_sha256: input_hash,
            output_response_corrected_value_sha256: None,
            original_record_retained: true,
            scalar_sensitivity_values_retained: matches!(
                record.physical(),
                PhysicalSampleState::Available(_)
            ),
            corrected_values_retained: false,
            sample_values_displayed: false,
            response_removed: false,
            passband_limited: true,
            experimental: true,
            warning_capability: false,
            qualification: "causal response correction unavailable; original and any scalar-sensitivity values retained without corrected fallback",
        },
        corrected: None,
    }
}

fn validate_analog_poles(
    stage_number: u32,
    poles: [ResponseRoot; 2],
) -> Result<(), ResponseCorrectionUnavailableReason> {
    for pole in poles {
        if !pole.real.is_finite() || !pole.imaginary.is_finite() || pole.real >= 0.0 {
            return Err(ResponseCorrectionUnavailableReason::UnstableAnalogPole {
                stage_number,
                pole,
            });
        }
    }
    let both_real =
        approximately_zero(poles[0].imaginary) && approximately_zero(poles[1].imaginary);
    let conjugate = approximately_equal(poles[0].real, poles[1].real)
        && approximately_equal(poles[0].imaginary, -poles[1].imaginary);
    if !both_real && !conjugate {
        return Err(ResponseCorrectionUnavailableReason::NonConjugatePoleSet { stage_number });
    }
    Ok(())
}

fn analog_sensor_response(
    zeros: [ResponseRoot; 2],
    poles: [ResponseRoot; 2],
    normalization_factor: f64,
    frequency_hz: f64,
) -> Option<Complex> {
    analog_response_for_roots(&zeros, &poles, normalization_factor, frequency_hz)
}

fn analog_response_for_roots(
    zeros: &[ResponseRoot],
    poles: &[ResponseRoot],
    normalization_factor: f64,
    frequency_hz: f64,
) -> Option<Complex> {
    let s = Complex::new(0.0, 2.0 * core::f64::consts::PI * frequency_hz);
    let mut response = Complex::new(normalization_factor, 0.0);
    for zero in zeros {
        response = response.multiply(s.subtract(Complex::from(*zero)));
    }
    for pole in poles {
        response = response.divide(s.subtract(Complex::from(*pole)))?;
    }
    (response.real.is_finite() && response.imaginary.is_finite()).then_some(response)
}

fn sort_response_roots(roots: &mut [ResponseRoot]) {
    roots.sort_by(|left, right| {
        left.real
            .total_cmp(&right.real)
            .then_with(|| left.imaginary.total_cmp(&right.imaginary))
    });
}

fn bilinear_root(root: ResponseRoot, sample_rate_hz: f64) -> Option<Complex> {
    let scale = 2.0 * sample_rate_hz;
    Complex::new(scale + root.real, root.imaginary)
        .divide(Complex::new(scale - root.real, -root.imaginary))
}

fn coefficients_are_finite(coefficients: SecondOrderSectionCoefficients) -> bool {
    coefficients.as_sos_row().into_iter().all(f64::is_finite)
}

fn coefficients_are_stable(coefficients: SecondOrderSectionCoefficients) -> bool {
    coefficients.a0.to_bits() == 1.0_f64.to_bits()
        && coefficients.a2.abs() < 1.0
        && 1.0 + coefficients.a1 + coefficients.a2 > 0.0
        && 1.0 - coefficients.a1 + coefficients.a2 > 0.0
}

#[derive(Clone, Copy, Debug)]
struct Complex {
    real: f64,
    imaginary: f64,
}

impl Complex {
    const fn new(real: f64, imaginary: f64) -> Self {
        Self { real, imaginary }
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.real + other.real, self.imaginary + other.imaginary)
    }

    fn subtract(self, other: Self) -> Self {
        Self::new(self.real - other.real, self.imaginary - other.imaginary)
    }

    fn multiply(self, other: Self) -> Self {
        Self::new(
            self.real * other.real - self.imaginary * other.imaginary,
            self.real * other.imaginary + self.imaginary * other.real,
        )
    }

    fn scale(self, value: f64) -> Self {
        Self::new(self.real * value, self.imaginary * value)
    }

    fn divide(self, denominator: Self) -> Option<Self> {
        let norm =
            denominator.real * denominator.real + denominator.imaginary * denominator.imaginary;
        if !norm.is_finite() || norm == 0.0 {
            return None;
        }
        let value = Self::new(
            (self.real * denominator.real + self.imaginary * denominator.imaginary) / norm,
            (self.imaginary * denominator.real - self.real * denominator.imaginary) / norm,
        );
        (value.real.is_finite() && value.imaginary.is_finite()).then_some(value)
    }

    fn magnitude(self) -> f64 {
        self.real.hypot(self.imaginary)
    }
}

impl From<ResponseRoot> for Complex {
    fn from(value: ResponseRoot) -> Self {
        Self::new(value.real, value.imaginary)
    }
}

fn section_response(
    coefficients: SecondOrderSectionCoefficients,
    z1: Complex,
    z2: Complex,
) -> Option<Complex> {
    let numerator = Complex::new(coefficients.b0, 0.0)
        .add(z1.scale(coefficients.b1))
        .add(z2.scale(coefficients.b2));
    let denominator = Complex::new(coefficients.a0, 0.0)
        .add(z1.scale(coefficients.a1))
        .add(z2.scale(coefficients.a2));
    numerator.divide(denominator)
}

fn approximately_zero(value: f64) -> bool {
    value.abs() <= ROOT_PAIR_TOLERANCE
}

fn approximately_equal(left: f64, right: f64) -> bool {
    (left - right).abs() <= ROOT_PAIR_TOLERANCE * (1.0 + left.abs().max(right.abs()))
}

fn approximately_real(value: Complex) -> bool {
    value.imaginary.abs() <= ROOT_PAIR_TOLERANCE * (1.0 + value.real.abs())
}

fn stream_key(record: &NormalizedWaveformRecord) -> StreamKey {
    let identity = record.raw_transport().identity();
    StreamKey {
        provider: identity.provider().clone(),
        endpoint: identity.endpoint().clone(),
        canonical_source: canonical_source(record).to_owned(),
    }
}

fn canonical_source(record: &NormalizedWaveformRecord) -> &str {
    record.admitted_miniseed().source().source().canonical()
}

fn correction_continuity(
    component: &ComponentRecordSummary,
    state: Option<&StreamCorrectionState>,
    current_rate_hz: f64,
) -> (ResponseCorrectionContinuity, bool) {
    let Some(previous) = state else {
        let first = matches!(component.sample_continuity, SampleContinuity::FirstObserved)
            && matches!(
                component.metadata_continuity,
                MetadataContinuity::FirstObserved
            )
            && matches!(component.rate_continuity, RateContinuity::FirstObserved)
            && matches!(
                component.response_continuity,
                ResponseContinuity::FirstObserved
            )
            && matches!(
                component.session_continuity,
                SessionContinuity::FirstObserved
            );
        return if first {
            (ResponseCorrectionContinuity::FirstObserved, false)
        } else {
            (
                ResponseCorrectionContinuity::Reset {
                    reasons: vec![ResponseCorrectionResetReason::CorrectionStateMissing],
                },
                false,
            )
        };
    };
    let mut reasons = Vec::new();
    match component.sample_continuity {
        SampleContinuity::FirstObserved => {
            reasons.push(ResponseCorrectionResetReason::AssemblerFirstObservation);
        }
        SampleContinuity::Contiguous => {}
        // Representational jitter is not a discontinuity, so the response
        // correction state is preserved across the boundary.
        SampleContinuity::ContiguousWithinPrecision { .. } => {}
        SampleContinuity::Gap { duration_nanos, .. } => {
            reasons.push(ResponseCorrectionResetReason::Gap { duration_nanos });
        }
        SampleContinuity::Overlap { duration_nanos, .. } => {
            reasons.push(ResponseCorrectionResetReason::Overlap { duration_nanos });
        }
        SampleContinuity::ConflictingDuplicateSource => {
            reasons.push(ResponseCorrectionResetReason::ConflictingDuplicateSource);
        }
    }
    match component.metadata_continuity {
        MetadataContinuity::FirstObserved => {
            reasons.push(ResponseCorrectionResetReason::AssemblerFirstObservation);
        }
        MetadataContinuity::Unchanged => {}
        MetadataContinuity::EpochChanged { .. } => {
            reasons.push(ResponseCorrectionResetReason::MetadataEpochChanged);
        }
        MetadataContinuity::SnapshotChanged { .. } => {
            reasons.push(ResponseCorrectionResetReason::MetadataSnapshotChanged);
        }
    }
    match component.rate_continuity {
        RateContinuity::FirstObserved => {
            reasons.push(ResponseCorrectionResetReason::AssemblerFirstObservation);
        }
        RateContinuity::Unchanged => {}
        RateContinuity::Changed { .. } => {
            reasons.push(ResponseCorrectionResetReason::SampleRateChanged);
        }
    }
    match component.response_continuity {
        ResponseContinuity::FirstObserved => {
            reasons.push(ResponseCorrectionResetReason::AssemblerFirstObservation);
        }
        ResponseContinuity::Unchanged => {}
        ResponseContinuity::Changed { .. } => {
            reasons.push(ResponseCorrectionResetReason::ResponseChanged);
        }
    }
    if previous.design.sample_rate_hz.to_bits() != current_rate_hz.to_bits() {
        reasons.push(ResponseCorrectionResetReason::ExactDesignChanged);
    }
    match component.session_continuity {
        SessionContinuity::FirstObserved => {
            reasons.push(ResponseCorrectionResetReason::AssemblerFirstObservation);
        }
        SessionContinuity::Changed { .. } if component.verified_capture_handoff.is_none() => {
            reasons.push(ResponseCorrectionResetReason::TransportSessionChanged);
        }
        SessionContinuity::Unchanged | SessionContinuity::Changed { .. } => {}
    }
    reasons.sort_by_key(reset_reason_order);
    reasons.dedup();
    if reasons.is_empty() {
        (ResponseCorrectionContinuity::Continuous, false)
    } else {
        (ResponseCorrectionContinuity::Reset { reasons }, true)
    }
}

fn append_reset_reason(
    continuity: ResponseCorrectionContinuity,
    reason: ResponseCorrectionResetReason,
) -> ResponseCorrectionContinuity {
    match continuity {
        ResponseCorrectionContinuity::Reset { mut reasons } => {
            reasons.push(reason);
            reasons.sort_by_key(reset_reason_order);
            reasons.dedup();
            ResponseCorrectionContinuity::Reset { reasons }
        }
        ResponseCorrectionContinuity::FirstObserved | ResponseCorrectionContinuity::Continuous => {
            ResponseCorrectionContinuity::Reset {
                reasons: vec![reason],
            }
        }
    }
}

fn reset_reason_order(reason: &ResponseCorrectionResetReason) -> u8 {
    match reason {
        ResponseCorrectionResetReason::AssemblerFirstObservation => 0,
        ResponseCorrectionResetReason::CorrectionStateMissing => 1,
        ResponseCorrectionResetReason::Gap { .. } => 2,
        ResponseCorrectionResetReason::Overlap { .. } => 3,
        ResponseCorrectionResetReason::ConflictingDuplicateSource => 4,
        ResponseCorrectionResetReason::MetadataEpochChanged => 5,
        ResponseCorrectionResetReason::MetadataSnapshotChanged => 6,
        ResponseCorrectionResetReason::ResponseChanged => 7,
        ResponseCorrectionResetReason::SampleRateChanged => 8,
        ResponseCorrectionResetReason::ExactDesignChanged => 9,
        ResponseCorrectionResetReason::TransportSessionChanged => 10,
        ResponseCorrectionResetReason::PhysicalInputUnavailable => 11,
        ResponseCorrectionResetReason::CorrectionUnavailable => 12,
        ResponseCorrectionResetReason::ComponentProcessingBasisReset => 13,
    }
}

fn duration_samples(
    duration_nanos: u64,
    sample_rate_hz: f64,
) -> Result<usize, CausalResponseCorrectionError> {
    let samples = Duration::from_nanos(duration_nanos).as_secs_f64() * sample_rate_hz;
    if !samples.is_finite() || samples < 0.0 {
        return Err(CausalResponseCorrectionError::TimeArithmeticOverflow);
    }
    format!("{:.0}", samples.ceil())
        .parse::<usize>()
        .map_err(|_| CausalResponseCorrectionError::TimeArithmeticOverflow)
}

fn valid_from_sample_index(
    required_warmup_samples: usize,
    samples_before_record: usize,
    record_samples: usize,
) -> Option<usize> {
    if samples_before_record >= required_warmup_samples {
        return (record_samples > 0).then_some(0);
    }
    let remaining = required_warmup_samples - samples_before_record;
    (remaining < record_samples).then_some(remaining)
}

fn value_hash(
    domain: &[u8],
    unit: PhysicalUnit,
    values: &[f64],
    design: Option<&CausalResponseCorrectionDesign>,
) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(unit.stationxml_symbol().as_bytes());
    hasher.update([0]);
    if let Some(design) = design {
        hasher.update(design.sample_rate_hz.to_bits().to_be_bytes());
        hasher.update(design.high_pass_hz.to_bits().to_be_bytes());
        hasher.update(design.low_pass_hz.to_bits().to_be_bytes());
        hasher.update(design.sensitivity_frequency_hz.to_bits().to_be_bytes());
        hasher.update(design.response_stage_sha256.as_bytes());
        for section in design.implementation.sections() {
            for coefficient in section.as_sos_row() {
                hasher.update(coefficient.to_bits().to_be_bytes());
            }
        }
        for tap in design.implementation.residual_fir_taps() {
            hasher.update(tap.to_bits().to_be_bytes());
        }
    }
    for value in values {
        hasher.update(value.to_bits().to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn bump(value: &mut u64) -> Result<(), CausalResponseCorrectionError> {
    bump_by(value, 1)
}

fn bump_by(value: &mut u64, amount: u64) -> Result<(), CausalResponseCorrectionError> {
    *value = value
        .checked_add(amount)
        .ok_or(CausalResponseCorrectionError::CounterOverflow)?;
    Ok(())
}

#[cfg(test)]
pub(crate) use tests::odd_full_response_stationxml as odd_response_test_fixture;

#[cfg(test)]
pub(crate) fn nyquist_response_test_fixture() -> String {
    tests::nyquist::document(false).expect("authored degree-five fixture")
}

/// The authored four-zero/six-pole response with its digital filter delayed
/// three samples: /5 refuses it and /7 selects an eight-sample delay.
#[cfg(test)]
pub(crate) fn delay_search_response_test_fixture() -> String {
    tests::delay_search::shifted(&tests::bounded_full_response_stationxml(), 3)
}

#[cfg(test)]
mod tests {
    pub(super) mod delay_search;
    pub(super) mod nyquist;
    mod pdr_fixed;
    use std::sync::Arc;

    use std::error::Error;

    use eew_capture::CaptureReceipt;
    use eew_domain::{
        EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
        RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity, TransportSessionId,
        UtcTimestamp,
    };
    use eew_ingest::{
        MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance, admit_miniseed,
        admit_stationxml,
    };
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
    use serde::Deserialize;

    use super::*;
    use crate::{
        CanonicalOrientationConfig, CanonicalOrientationDesign, CausalResamplingConfig,
        CausalResamplingDesign, ComponentAssembler, ComponentAssemblyConfig, ResponseRootKind,
        WaveformHealthAnalyzer, normalization::normalize_admitted_waveform,
    };

    const SCIPY_REFERENCE: &str =
        include_str!("../../../tests/fixtures/scipy-response-correction/v1/reference.json");
    const SCIPY_BOUNDED_REFERENCE: &str =
        include_str!("../../../tests/fixtures/scipy-response-correction/v2/reference.json");
    const ADR0050_CONTRACT_AUDIT: &str =
        include_str!("../../../tests/fixtures/gate-a-contract-audit/v1/reference.json");
    const EXP0011_TARGET_AUDIT: &str =
        include_str!("../../../tests/fixtures/gate-a-bounded-target-reference/v3/reference.json");

    #[derive(Debug, Deserialize)]
    struct ReferenceCorpus {
        schema: String,
        reference: ReferenceIdentity,
        configuration: ReferenceConfiguration,
        sos: Vec<[f64; 6]>,
        input: Vec<f64>,
        output: Vec<f64>,
        split: ReferenceSplit,
        frequency_response: Vec<ReferenceFrequencyResponse>,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceIdentity {
        implementation: String,
        scipy_version: String,
        numpy_version: String,
        generator: String,
        input_definition: String,
        initial_state: String,
        section_order: Vec<String>,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceConfiguration {
        sample_rate_hz: f64,
        high_pass_hz: f64,
        low_pass_hz: f64,
        sensitivity_frequency_hz: f64,
        normalization_frequency_hz: f64,
        normalization_factor: f64,
        sensor_zeros: Vec<[f64; 2]>,
        sensor_poles: Vec<[f64; 2]>,
        anchor_high_pass_magnitude: f64,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceSplit {
        index: usize,
        first_final_state: Vec<[f64; 2]>,
        second_final_state: Vec<[f64; 2]>,
    }

    #[derive(Debug, Deserialize)]
    struct ReferenceFrequencyResponse {
        frequency_hz: f64,
        magnitude: f64,
        phase_radians: f64,
    }

    #[derive(Debug, Deserialize)]
    struct BoundedReferenceCorpus {
        schema: String,
        reference: BoundedReferenceIdentity,
        configuration: BoundedReferenceConfiguration,
        selection: BoundedReferenceSelection,
        correction_frequency_response: Vec<BoundedReferenceFrequencyResponse>,
        validation: BoundedReferenceValidation,
        input: Vec<f64>,
        output: Vec<f64>,
        split: BoundedReferenceSplit,
    }

    #[derive(Debug, Deserialize)]
    struct BoundedReferenceIdentity {
        implementation: String,
        scipy_version: String,
        numpy_version: String,
        generator: String,
        evidence_class: String,
    }

    #[derive(Debug, Deserialize)]
    struct BoundedReferenceConfiguration {
        sample_rate_hz: f64,
        high_pass_hz: f64,
        low_pass_hz: f64,
        sensitivity_frequency_hz: f64,
        normalization_frequency_hz: f64,
        normalization_factor: f64,
        declared_correction_seconds: f64,
        target_delay_samples: usize,
        sensor_zeros: Vec<[f64; 2]>,
        sensor_poles: Vec<[f64; 2]>,
        digital_fir: Vec<f64>,
    }

    #[derive(Debug, Deserialize)]
    struct BoundedReferenceSelection {
        tap_count: usize,
        ridge_exponent: u32,
        ridge: f64,
        residual_fir_taps: Vec<f64>,
    }

    #[derive(Debug, Deserialize)]
    struct BoundedReferenceFrequencyResponse {
        frequency_hz: f64,
        magnitude: f64,
        phase_radians: f64,
    }

    #[derive(Debug, Deserialize)]
    struct BoundedReferenceValidation {
        fine: BoundedReferenceSweep,
        resolution: BoundedReferenceResolution,
        residual_fir_l1_norm: f64,
        transient_tail_mass_fraction: f64,
        transient_guard_mass_fraction: f64,
    }

    #[derive(Debug, Deserialize)]
    struct BoundedReferenceSweep {
        maximum_magnitude_error: f64,
        rms_magnitude_error: f64,
        mean_delay_seconds: f64,
        delay_spread_seconds: f64,
        residual_fir_maximum_gain: f64,
    }

    #[derive(Debug, Deserialize)]
    struct BoundedReferenceResolution {
        maximum_magnitude_error_delta: f64,
        rms_magnitude_error_delta: f64,
        mean_delay_seconds_delta: f64,
        delay_spread_seconds_delta: f64,
    }

    #[derive(Debug, Deserialize)]
    struct BoundedReferenceSplit {
        index: usize,
        one_shot_maximum_absolute_delta: f64,
        first_output: Vec<f64>,
        second_output: Vec<f64>,
    }

    #[derive(Debug, Deserialize)]
    struct ContractAuditReference {
        schema_version: String,
        audit_identity: String,
        families: Vec<ContractAuditFamily>,
        orientation_contract: ContractOrientation,
    }

    #[derive(Debug, Deserialize)]
    struct ContractAuditFamily {
        family: String,
        selected_tap_count: usize,
        selected_ridge_exponent: u32,
        base_sos: Vec<[f64; 6]>,
        residual_fir_taps: Vec<f64>,
        cross_language_vector: ContractAuditVector,
        segment_state_contract: ContractSegmentState,
    }

    #[derive(Debug, Deserialize)]
    struct ContractAuditVector {
        input: Vec<f64>,
        correction_output: Vec<f64>,
        resampled_output: Vec<f64>,
    }

    #[derive(Debug, Deserialize)]
    struct ContractSegmentState {
        split_native_index: usize,
        transport_record_boundary: ContractTransportBoundary,
        discontinuities: Vec<ContractDiscontinuity>,
        reset_suffix_vector: ContractAuditVector,
        validity_edges: ContractValidityEdges,
    }

    #[derive(Debug, Deserialize)]
    struct ContractTransportBoundary {
        state_action: String,
        correction_maximum_absolute_delta_from_one_shot: f64,
        resampling_maximum_absolute_delta_from_one_shot: f64,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct ContractDiscontinuity {
        cause: String,
        state_action: String,
    }

    #[derive(Debug, Deserialize)]
    struct ContractValidityEdges {
        response_required_native_samples_after_reset: usize,
        response_first_valid_native_index_after_reset: usize,
        resampling_required_consecutive_valid_native_samples: usize,
        combined_first_valid_target_output_index_after_reset: usize,
    }

    #[derive(Debug, Deserialize)]
    struct ContractOrientation {
        identity: String,
        source_response_families_by_canonical_axis: Vec<ContractOrientationSource>,
        stationxml_azimuth_dip_degrees: [[f64; 2]; 3],
        direction_cosine_rows_zne: [[f64; 3]; 3],
        inverse_zne_from_sensor_rows: [[f64; 3]; 3],
        sensor_vectors: Vec<[f64; 3]>,
        canonical_zne_output: Vec<[f64; 3]>,
        maximum_absolute_reconstruction_delta: f64,
    }

    #[derive(Debug, Deserialize, PartialEq)]
    struct ContractOrientationSource {
        axis: String,
        family: String,
    }

    fn test_config() -> Result<CausalPassbandConfig, Box<dyn Error>> {
        Ok(CausalPassbandConfig::new(0.5, 20.0, 100_000_000, 8, 512)?)
    }

    fn provenance() -> Result<StationXmlSnapshotProvenance, Box<dyn Error>> {
        Ok(StationXmlSnapshotProvenance::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("metadata-endpoint")?,
            TransportSessionId::new("metadata-session")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_672_800_000_000_000)?),
            "https://metadata.invalid/response.xml",
        )?)
    }

    fn supported_stationxml(configuration: &ReferenceConfiguration) -> String {
        let zeros = configuration
            .sensor_zeros
            .iter()
            .enumerate()
            .map(|(index, root)| {
                let number = index + 2;
                format!(
                    "<Zero number=\"{number}\"><Real>{}</Real><Imaginary>{}</Imaginary></Zero>",
                    root[0], root[1]
                )
            })
            .collect::<String>();
        let poles = configuration
            .sensor_poles
            .iter()
            .enumerate()
            .map(|(number, root)| {
                format!(
                    "<Pole number=\"{number}\"><Real>{}</Real><Imaginary>{}</Imaginary></Pole>",
                    root[0], root[1]
                )
            })
            .collect::<String>();
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>response-correction-fixture</Source><Created>2026-08-14T02:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="DIF01" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2026-08-14T01:02:03Z">
        <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
        <Depth>1</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>{sample_rate}</SampleRate>
        <Response>
          <InstrumentSensitivity><Value>2000</Value><Frequency>{sensitivity_frequency}</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
          <Stage number="1"><PolesZeros>
            <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits>
            <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
            <NormalizationFactor>{normalization_factor}</NormalizationFactor>
            <NormalizationFrequency>{normalization_frequency}</NormalizationFrequency>
            {zeros}{poles}
          </PolesZeros><StageGain><Value>2</Value><Frequency>{sensitivity_frequency}</Frequency></StageGain></Stage>
          <Stage number="2"><PolesZeros>
            <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
            <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
            <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency>
          </PolesZeros><StageGain><Value>1000</Value><Frequency>{sensitivity_frequency}</Frequency></StageGain></Stage>
        </Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#,
            sample_rate = configuration.sample_rate_hz,
            sensitivity_frequency = configuration.sensitivity_frequency_hz,
            normalization_factor = configuration.normalization_factor,
            normalization_frequency = configuration.normalization_frequency_hz,
        )
    }

    fn sensitivity_only_stationxml(configuration: &ReferenceConfiguration) -> String {
        let mut document = supported_stationxml(configuration);
        let start = document.find("<Stage number=\"1\">").expect("stage one");
        let end = document.rfind("</Stage>").expect("last stage") + "</Stage>".len();
        document.replace_range(start..end, "");
        document
    }

    pub(super) fn bounded_full_response_stationxml() -> String {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>project-authored-bounded-response-fixture</Source><Created>2026-08-20T00:00:00Z</Created>
  <Network code="XF" startDate="2020-01-01T00:00:00Z">
    <Station code="DIF01" startDate="2020-01-01T00:00:00Z">
      <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
      <Site><Name>Fixture</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2026-08-14T01:02:03Z">
        <Latitude>48</Latitude><Longitude>2</Longitude><Elevation>100</Elevation>
        <Depth>1</Depth><Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response>
          <InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
          <Stage number="1"><PolesZeros>
            <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits>
            <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
            <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency>
            <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
            <Zero number="1"><Real>0</Real><Imaginary>0</Imaginary></Zero>
            <Zero number="2"><Real>-0.02</Real><Imaginary>0</Imaginary></Zero>
            <Zero number="3"><Real>-0.02</Real><Imaginary>0</Imaginary></Zero>
            <Pole number="0"><Real>-0.015</Real><Imaginary>-0.015</Imaginary></Pole>
            <Pole number="1"><Real>-0.015</Real><Imaginary>0.015</Imaginary></Pole>
            <Pole number="2"><Real>-0.02</Real><Imaginary>0</Imaginary></Pole>
            <Pole number="3"><Real>-0.03</Real><Imaginary>0</Imaginary></Pole>
            <Pole number="4"><Real>-35</Real><Imaginary>-70</Imaginary></Pole>
            <Pole number="5"><Real>-35</Real><Imaginary>70</Imaginary></Pole>
          </PolesZeros><StageGain><Value>2</Value><Frequency>1</Frequency></StageGain></Stage>
          <Stage number="2"><FIR>
            <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
            <Symmetry>NONE</Symmetry>
            <NumeratorCoefficient i="0">0.02</NumeratorCoefficient>
            <NumeratorCoefficient i="1">-0.03</NumeratorCoefficient>
            <NumeratorCoefficient i="2">0.05</NumeratorCoefficient>
            <NumeratorCoefficient i="3">0.78</NumeratorCoefficient>
            <NumeratorCoefficient i="4">0.25</NumeratorCoefficient>
            <NumeratorCoefficient i="5">-0.10</NumeratorCoefficient>
            <NumeratorCoefficient i="6">0.04</NumeratorCoefficient>
            <NumeratorCoefficient i="7">-0.02</NumeratorCoefficient>
            <NumeratorCoefficient i="8">0.01</NumeratorCoefficient>
          </FIR><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0.03</Delay><Correction>0.02</Correction></Decimation>
          <StageGain><Value>1000</Value><Frequency>1</Frequency></StageGain></Stage>
        </Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#
            .to_owned()
    }

    fn bounded_root_family_stationxmls() -> Vec<(&'static str, String, usize, usize)> {
        let full = bounded_full_response_stationxml();
        let two_four = full
            .replace(
                "<Zero number=\"2\"><Real>-0.02</Real><Imaginary>0</Imaginary></Zero>",
                "",
            )
            .replace(
                "<Zero number=\"3\"><Real>-0.02</Real><Imaginary>0</Imaginary></Zero>",
                "",
            )
            .replace(
                "<Pole number=\"2\"><Real>-0.02</Real><Imaginary>0</Imaginary></Pole>",
                "",
            )
            .replace(
                "<Pole number=\"3\"><Real>-0.03</Real><Imaginary>0</Imaginary></Pole>",
                "",
            );
        let zero_four = two_four
            .replace(
                "<Zero number=\"0\"><Real>0</Real><Imaginary>0</Imaginary></Zero>",
                "",
            )
            .replace(
                "<Zero number=\"1\"><Real>0</Real><Imaginary>0</Imaginary></Zero>",
                "",
            );
        vec![
            ("0/4", zero_four, 0, 4),
            ("2/4", two_four, 2, 4),
            ("4/6", full, 4, 6),
        ]
    }

    fn replace_stage(document: &str, stage_number: u32, replacement: &str) -> String {
        let marker = format!("<Stage number=\"{stage_number}\">");
        let start = document.find(&marker).expect("requested response stage");
        let relative_end = document[start..]
            .find("</Stage>")
            .expect("response stage close");
        let end = start + relative_end + "</Stage>".len();
        let mut replaced = document.to_owned();
        replaced.replace_range(start..end, replacement);
        replaced
    }

    fn admitted_response(
        document: &str,
    ) -> Result<eew_ingest::AdmittedStationXmlSnapshot, Box<dyn Error>> {
        Ok(admit_stationxml(
            document.as_bytes(),
            provenance()?,
            StationXmlLimits::default(),
        )?)
    }

    fn normalized_record(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        nanosecond: u32,
        samples: Vec<f64>,
        sequence: u64,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        normalized_record_at(metadata, 3, nanosecond, samples, sequence)
    }

    /// A record starting at a chosen second, for fixtures spanning windows.
    fn normalized_record_at(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        second: u8,
        nanosecond: u32,
        samples: Vec<f64>,
        sequence: u64,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        normalized_record_with_channel(
            metadata, second, nanosecond, samples, sequence, "HHZ", 100.0,
        )
    }

    fn normalized_record_with_channel(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        second: u8,
        nanosecond: u32,
        samples: Vec<f64>,
        sequence: u64,
        channel: &str,
        sample_rate_hz: f64,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let subscription = "SEEDLINK:XF_DIF01:00HH?.D";
        let delivery = RecordIdentity::new(
            ProviderId::new("waveform-provider")?,
            EndpointId::new("waveform-endpoint")?,
            TransportSessionId::new("waveform-session")?,
            SourceIdentity::new(subscription, subscription)?,
            RecordSequence::new(sequence)?,
        );
        normalized_record_from_delivery(
            metadata,
            second,
            nanosecond,
            samples,
            channel,
            sample_rate_hz,
            delivery,
        )
    }

    fn normalized_record_from_delivery(
        metadata: &eew_ingest::AdmittedStationXmlSnapshot,
        second: u8,
        nanosecond: u32,
        samples: Vec<f64>,
        channel: &str,
        sample_rate_hz: f64,
        delivery: RecordIdentity,
    ) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
        let record = MseedRecord::new_v3()
            .with_nslc("XF", "DIF01", "00", channel)
            .with_start_time(NanoTime {
                year: 2026,
                day: 226,
                hour: 1,
                minute: 2,
                second,
                nanosecond,
            })
            .with_sample_rate(sample_rate_hz)
            .with_encoding(EncodingFormat::Float64)
            .with_samples(Samples::Double(samples));
        let bytes = encode(&record)?;
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default())?;
        let sequence = delivery.sequence().get();
        let raw_transport = RawRecordMetadata::new(
            delivery,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                1_786_669_324_000_000_000 + i64::try_from(sequence)?,
            )?),
            MonotonicTimestamp::from_nanos(sequence),
            EvidenceClass::SyntheticFaultInjection,
        );
        let receipt = CaptureReceipt {
            result_schema_version: "eew.capture.result/1",
            evidence_class: "synthetic_fault_injection",
            record_id: format!("{sequence:064x}"),
            chunk_id: format!("{:064x}", sequence + 10_000),
            payload_sha256: format!("{:064x}", sequence + 20_000),
            manifest_sha256: format!("{:064x}", sequence + 30_000),
            chunk_file: format!("{sequence}.eewc"),
            manifest_file: format!("{sequence}.eewm.json"),
            payload_size_bytes: u64::try_from(bytes.len())?,
        };
        Ok(Arc::new(normalize_admitted_waveform(
            admitted,
            raw_transport,
            receipt,
            &[metadata],
        )?))
    }

    fn assembler() -> Result<ComponentAssembler, Box<dyn Error>> {
        Ok(ComponentAssembler::new(ComponentAssemblyConfig::new(
            0, 24, 64, 16, 16, 48, 128,
        )?))
    }

    fn emit_one(
        assembler: &mut ComponentAssembler,
        record: &Arc<NormalizedWaveformRecord>,
        clock_nanos: u64,
    ) -> Result<AssembledComponentWindow, Box<dyn Error>> {
        let mut emitted = assembler
            .ingest(record, MonotonicTimestamp::from_nanos(clock_nanos))?
            .into_emitted();
        assert_eq!(emitted.len(), 1);
        Ok(emitted.remove(0))
    }

    fn physical_values(record: &NormalizedWaveformRecord) -> Result<&[f64], Box<dyn Error>> {
        match record.physical() {
            PhysicalSampleState::Available(samples) => Ok(samples.values()),
            PhysicalSampleState::Unavailable { reason } => {
                Err(format!("missing physical values: {reason:?}").into())
            }
        }
    }

    fn process_reference_chunks(
        design: &CausalResponseCorrectionDesign,
        chunks: &[&[f64]],
    ) -> Vec<f64> {
        let sections = design.implementation.sections();
        let mut states = vec![SectionState::default(); sections.len()];
        let mut fir = FirState::new(design.residual_fir_tap_count);
        let mut values = Vec::new();
        for chunk in chunks {
            for value in *chunk {
                let mut output = *value;
                for (section, state) in sections.iter().copied().zip(&mut states) {
                    output = state.run(section, output);
                }
                values.push(fir.run(design.implementation.residual_fir_taps(), output));
            }
        }
        values
    }

    fn process_reference(design: &CausalResponseCorrectionDesign, input: &[f64]) -> Vec<f64> {
        process_reference_chunks(design, &[input])
    }

    fn causal_fir_and_decimate(input: &[f64], taps: &[f64], factor: usize) -> Vec<f64> {
        input
            .iter()
            .enumerate()
            .filter(|(index, _)| index.is_multiple_of(factor))
            .map(|(index, _)| {
                taps.iter()
                    .enumerate()
                    .take(index + 1)
                    .map(|(lag, tap)| *tap * input[index - lag])
                    .sum()
            })
            .collect()
    }

    fn sos_cascade_response(
        sections: impl IntoIterator<Item = [f64; 6]>,
        frequency_hz: f64,
    ) -> (f64, f64) {
        let omega = std::f64::consts::TAU * frequency_hz / 100.0;
        let (sine, cosine) = omega.sin_cos();
        let (sine_two, cosine_two) = (2.0 * omega).sin_cos();
        sections
            .into_iter()
            .fold((1.0, 0.0), |(real, imaginary), section| {
                let numerator = (
                    section[0] + section[1] * cosine + section[2] * cosine_two,
                    -(section[1] * sine + section[2] * sine_two),
                );
                let denominator = (
                    section[3] + section[4] * cosine + section[5] * cosine_two,
                    -(section[4] * sine + section[5] * sine_two),
                );
                let norm = denominator
                    .0
                    .mul_add(denominator.0, denominator.1 * denominator.1);
                let quotient = (
                    numerator
                        .0
                        .mul_add(denominator.0, numerator.1 * denominator.1)
                        / norm,
                    numerator
                        .1
                        .mul_add(denominator.0, -(numerator.0 * denominator.1))
                        / norm,
                );
                (
                    real.mul_add(quotient.0, -(imaginary * quotient.1)),
                    real.mul_add(quotient.1, imaginary * quotient.0),
                )
            })
    }

    fn assert_relative_close(actual: f64, expected: f64, absolute: f64, relative: f64) {
        let tolerance = absolute.max(relative * expected.abs());
        assert_close(actual, expected, tolerance);
    }

    fn assert_close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "actual {actual:.17e}, expected {expected:.17e}, tolerance {tolerance:.3e}"
        );
    }

    #[test]
    fn coefficients_streaming_state_and_response_match_scipy_1_18() -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        assert_eq!(
            reference.schema,
            "eew.scipy-response-correction-reference/1"
        );
        assert_eq!(
            reference.reference.implementation,
            "scipy.signal.butter+bilinear_zpk+zpk2sos+sosfilt+sosfreqz"
        );
        assert_eq!(reference.reference.scipy_version, "1.18.0");
        assert_eq!(reference.reference.numpy_version, "2.5.2");
        assert_eq!(reference.reference.generator, "generate_reference.py/1");
        assert_eq!(
            reference.reference.input_definition,
            "three_tones+impulse+step/1"
        );
        assert_eq!(reference.reference.initial_state, "zeros");
        assert_eq!(
            reference.reference.section_order,
            ["response_correction_high_pass", "low_pass"]
        );
        assert_eq!(reference.configuration.sensor_zeros.len(), 2);
        assert_eq!(reference.configuration.sensor_poles.len(), 2);
        assert_eq!(reference.configuration.high_pass_hz, 0.5);
        assert_eq!(reference.configuration.low_pass_hz, 20.0);

        let snapshot = admitted_response(&supported_stationxml(&reference.configuration))?;
        let epoch = &snapshot.catalog().epochs()[0];
        assert_eq!(
            epoch.calibration_support(),
            &CalibrationSupport::CompleteResponse
        );
        let response = epoch
            .instrument_response()
            .ok_or("missing retained response")?;
        let design = CausalResponseCorrectionDesign::for_response(
            test_config()?,
            reference.configuration.sample_rate_hz,
            reference.configuration.sensitivity_frequency_hz,
            response,
        )
        .map_err(|error| format!("unexpected correction design rejection: {error:?}"))?;
        assert!(design.stable);
        assert_eq!(design.lookahead_samples, 0);
        assert!(matches!(
            design.implementation,
            ResponseCorrectionImplementation::LegacyNarrow { .. }
        ));
        assert_close(design.response_normalization_magnitude, 1.0, 5.0e-15);
        assert_close(design.response_normalization_relative_error, 0.0, 5.0e-15);

        let sections = design.implementation.sections();
        let actual_sos = sections
            .iter()
            .map(|section| section.as_sos_row())
            .collect::<Vec<_>>();
        assert_eq!(reference.sos.len(), actual_sos.len());
        let mut coefficient_max_abs_error = 0.0_f64;
        for (actual, expected) in actual_sos.iter().zip(&reference.sos) {
            for (actual, expected) in actual.iter().zip(expected) {
                coefficient_max_abs_error =
                    coefficient_max_abs_error.max((*actual - *expected).abs());
            }
        }
        assert_close(coefficient_max_abs_error, 0.0, 8.0e-13);

        let mut states = vec![SectionState::default(); sections.len()];
        let mut observed = Vec::with_capacity(reference.input.len());
        for input in &reference.input[..reference.split.index] {
            let mut output = *input;
            for (section, state) in sections.iter().copied().zip(&mut states) {
                output = state.run(section, output);
            }
            observed.push(output);
        }
        let mut state_max_abs_error = 0.0_f64;
        for (actual, expected) in states.iter().zip(&reference.split.first_final_state) {
            state_max_abs_error = state_max_abs_error
                .max((actual.s1 - expected[0]).abs())
                .max((actual.s2 - expected[1]).abs());
        }
        for input in &reference.input[reference.split.index..] {
            let mut output = *input;
            for (section, state) in sections.iter().copied().zip(&mut states) {
                output = state.run(section, output);
            }
            observed.push(output);
        }
        for (actual, expected) in states.iter().zip(&reference.split.second_final_state) {
            state_max_abs_error = state_max_abs_error
                .max((actual.s1 - expected[0]).abs())
                .max((actual.s2 - expected[1]).abs());
        }
        assert_close(state_max_abs_error, 0.0, 2.0e-12);
        assert_eq!(observed.len(), reference.output.len());
        let output_max_abs_error = observed
            .iter()
            .zip(&reference.output)
            .map(|(actual, expected)| (*actual - *expected).abs())
            .fold(0.0_f64, f64::max);
        assert_close(output_max_abs_error, 0.0, 3.0e-12);

        let mut response_magnitude_max_abs_error = 0.0_f64;
        let mut response_phase_max_abs_error = 0.0_f64;
        for expected in reference.frequency_response {
            let actual = design.response_at(expected.frequency_hz)?;
            response_magnitude_max_abs_error =
                response_magnitude_max_abs_error.max((actual.magnitude - expected.magnitude).abs());
            response_phase_max_abs_error = response_phase_max_abs_error
                .max((actual.phase_radians - expected.phase_radians).abs());
        }
        assert_close(response_magnitude_max_abs_error, 0.0, 2.0e-12);
        assert_close(response_phase_max_abs_error, 0.0, 2.0e-12);
        let passband = CausalPassbandDesign::for_sample_rate(
            test_config()?,
            reference.configuration.sample_rate_hz,
        )
        .map_err(|error| format!("unexpected passband design rejection: {error:?}"))?;
        let omega = 2.0 * core::f64::consts::PI * reference.configuration.sensitivity_frequency_hz
            / reference.configuration.sample_rate_hz;
        let z1 = Complex::new(omega.cos(), -omega.sin());
        let z2 = z1.multiply(z1);
        let high_pass_magnitude = section_response(passband.high_pass, z1, z2)
            .ok_or("non-finite high-pass anchor")?
            .magnitude();
        assert_close(
            high_pass_magnitude,
            reference.configuration.anchor_high_pass_magnitude,
            5.0e-15,
        );
        Ok(())
    }

    pub(crate) fn odd_full_response_stationxml() -> String {
        bounded_full_response_stationxml()
            .replace("<Frequency>1</Frequency>", "<Frequency>0.03</Frequency>")
            .replace(
                "<Zero number=\"2\"><Real>-0.02</Real><Imaginary>0</Imaginary></Zero>",
                "",
            )
            .replace(
                "<Zero number=\"3\"><Real>-0.02</Real><Imaginary>0</Imaginary></Zero>",
                "",
            )
            .replace(
                "<Pole number=\"3\"><Real>-0.03</Real><Imaginary>0</Imaginary></Pole>",
                "",
            )
            .replace(
                "<Pole number=\"2\"><Real>-0.02</Real>",
                "<Pole number=\"2\"><Real>-20</Real>",
            )
    }

    #[test]
    fn pdr_fixed_refuses_authored_metadata_even_for_registered_source() -> Result<(), Box<dyn Error>>
    {
        let document = odd_full_response_stationxml()
            .replace(r#"code="XF""#, r#"code="CI""#)
            .replace(r#"code="DIF01""#, r#"code="PDR""#)
            .replace(r#"locationCode="00""#, r#"locationCode="""#);
        let snapshot = admitted_response(&document)?;
        let epoch = &snapshot.catalog().epochs()[0];
        assert_eq!(epoch.source().canonical(), "FDSN:CI_PDR__H_H_Z");
        assert!(ResponseCorrectionProfile::is_registered_pdr_fixed_source(
            epoch.source().canonical()
        ));
        assert!(!ResponseCorrectionProfile::is_registered_pdr_fixed_source(
            "FDSN:CI_PDR_00_H_H_Z",
        ));
        assert!(!ResponseCorrectionProfile::is_registered_pdr_fixed_source(
            "FDSN:CI_RPV__H_H_Z",
        ));
        let mut analyzer = CausalResponseCorrectionAnalyzer::with_profile(
            test_config()?,
            ResponseCorrectionProfile::PdrFixedDevelopment,
        );
        let mut cache = ResponsePreparationCache::new(1);
        assert_eq!(
            analyzer.prepare_epoch_with_cache(epoch, &mut cache)?,
            ResponseDesignPreparation::Unavailable(
                ResponseCorrectionUnavailableReason::OutsideRegisteredPdrFixedResponse
            )
        );
        assert_eq!(analyzer.statistics().design_derivations, 0);
        assert_eq!(cache.reused_designs(), 0);
        Ok(())
    }

    #[test]
    fn rpv_phase_slope_refuses_an_unregistered_response_for_the_same_channel()
    -> Result<(), Box<dyn Error>> {
        let document = odd_full_response_stationxml()
            .replace(r#"code="XF""#, r#"code="CI""#)
            .replace(r#"code="DIF01""#, r#"code="RPV""#)
            .replace(r#"locationCode="00""#, r#"locationCode="""#);
        let snapshot = admitted_response(&document)?;
        let epoch = &snapshot.catalog().epochs()[0];
        assert_eq!(epoch.source().canonical(), "FDSN:CI_RPV__H_H_Z");
        let config = test_config()?;
        let mut analyzer = CausalResponseCorrectionAnalyzer::with_profile(
            config,
            ResponseCorrectionProfile::RpvPhaseSlopeDevelopment,
        );
        let mut cache = ResponsePreparationCache::new(1);
        assert_eq!(
            analyzer.prepare_epoch_with_cache(epoch, &mut cache)?,
            ResponseDesignPreparation::Unavailable(
                ResponseCorrectionUnavailableReason::OutsideRegisteredRpvPhaseSlopeResponse
            )
        );
        assert_eq!(analyzer.statistics().design_derivations, 0);
        assert_eq!(cache.reused_designs(), 0);
        let response = epoch
            .instrument_response()
            .ok_or("authored two-zero response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response_with_profile(
                config,
                100.0,
                1.0,
                response,
                ResponseCorrectionProfile::RpvPhaseSlopeDevelopment,
            ),
            Err(ResponseCorrectionUnavailableReason::OutsideRegisteredRpvPhaseSlopeResponse)
        ));
        Ok(())
    }

    #[test]
    fn complete_anchor_v4_supports_odd_roots_and_preserves_legacy_refusals()
    -> Result<(), Box<dyn Error>> {
        let document = odd_full_response_stationxml();
        let snapshot = admitted_response(&document)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 0.03, response),
            Err(ResponseCorrectionUnavailableReason::SensitivityFrequencyOutsidePassband { .. })
        ));
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 1.0, response),
            Err(ResponseCorrectionUnavailableReason::UnsupportedRootCardinality { .. })
        ));
        let design = CausalResponseCorrectionDesign::for_response_with_profile(
            test_config()?,
            100.0,
            0.03,
            response,
            ResponseCorrectionProfile::CompleteAnchorV4,
        )
        .map_err(|reason| format!("odd fixture rejected: {reason:?}"))?;
        let ResponseCorrectionImplementation::BoundedFull { design: full } = design.implementation
        else {
            return Err("odd fixture did not use full correction".into());
        };
        assert_eq!(
            full.identity,
            "eew-core/bounded-rational-fir-full-response-correction/2"
        );
        assert_eq!(full.analog_poles.len(), 5);
        assert_eq!(full.analog_zeros.len(), 2);
        assert_eq!(full.sos_sections.len(), 4);
        for frequency in [0.0, -1.0, f64::NAN, 50.0, 51.0] {
            assert!(
                CausalResponseCorrectionDesign::for_response_with_profile(
                    test_config()?,
                    100.0,
                    frequency,
                    response,
                    ResponseCorrectionProfile::CompleteAnchorV4
                )
                .is_err()
            );
        }
        let invalid_pair =
            document.replace("<Imaginary>70</Imaginary>", "<Imaginary>71</Imaginary>");
        let snapshot = admitted_response(&invalid_pair)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response_with_profile(
                test_config()?,
                100.0,
                0.03,
                response,
                ResponseCorrectionProfile::CompleteAnchorV4
            ),
            Err(
                ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                    detail: BoundedResponseCorrectionRejection::NonConjugateRoots { .. }
                }
            )
        ));
        let invalid = document.replace("<Real>-20</Real>", "<Real>20</Real>");
        let snapshot = admitted_response(&invalid)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response_with_profile(
                test_config()?,
                100.0,
                0.03,
                response,
                ResponseCorrectionProfile::CompleteAnchorV4
            ),
            Err(
                ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                    detail: BoundedResponseCorrectionRejection::InvalidRoot { .. }
                }
            )
        ));
        Ok(())
    }

    #[test]
    fn bounded_full_response_selects_registered_candidate_for_project_fixture()
    -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_response(&bounded_full_response_stationxml())?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing full response")?;
        let design =
            CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 1.0, response)
                .map_err(|error| format!("bounded fixture rejected: {error:?}"))?;
        let ResponseCorrectionImplementation::BoundedFull { design: full } = &design.implementation
        else {
            return Err("fixture did not select bounded full correction".into());
        };
        assert_eq!(full.analog_zeros.len(), 4);
        assert_eq!(full.analog_poles.len(), 6);
        assert!(matches!(full.selected_tap_count, 9 | 17 | 33 | 65));
        assert!(full.sos_sections.len() <= crate::FULL_RESPONSE_MAX_SOS);
        assert!(
            full.validation.maximum_magnitude_error
                + full.validation.resolution.maximum_magnitude_error_delta
                <= crate::FULL_RESPONSE_MAX_MAGNITUDE_ERROR
        );
        assert!(
            full.validation.rms_magnitude_error
                + full.validation.resolution.rms_magnitude_error_delta
                <= crate::FULL_RESPONSE_RMS_MAGNITUDE_ERROR
        );
        assert!(
            full.validation.delay_spread_seconds
                + full.validation.resolution.delay_spread_seconds_delta
                <= crate::FULL_RESPONSE_MAX_DELAY_SPREAD_SECONDS
        );
        assert_eq!(full.target_delay_samples, 7);
        assert_close(full.known_residual_delay_seconds, 0.05, 1.0e-15);
        assert!(
            full.validation.transient_tail_mass_fraction
                <= crate::FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION
        );
        assert!(
            full.validation.transient_guard_mass_fraction
                <= crate::FULL_RESPONSE_MAX_TRANSIENT_GUARD_FRACTION
        );
        let repeated =
            CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 1.0, response)
                .map_err(|error| format!("repeated bounded fixture rejected: {error:?}"))?;
        assert_eq!(design, repeated);
        assert_eq!(serde_json::to_vec(&design)?, serde_json::to_vec(&repeated)?);
        Ok(())
    }

    #[test]
    fn normalized_instrument_grid_is_stable_and_anchored() -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_response(&bounded_full_response_stationxml())?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing full response")?;
        let design =
            CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 1.0, response)
                .map_err(|error| format!("bounded fixture rejected: {error:?}"))?;
        let frequencies = [0.5, 1.0, 3.0, 10.0, 20.0];
        let first = design.normalized_instrument_response_grid(response, 1.0, &frequencies)?;
        let repeated = design.normalized_instrument_response_grid(response, 1.0, &frequencies)?;

        assert_eq!(first, repeated);
        assert_eq!(first.len(), frequencies.len());
        assert_close(first[1].magnitude, 1.0, 2.0e-15);
        for (observed, expected_frequency) in first.iter().zip(frequencies) {
            assert_close(observed.frequency_hz, expected_frequency, 0.0);
            assert!(observed.magnitude.is_finite());
            assert!(observed.phase_radians.is_finite());
        }
        Ok(())
    }

    #[test]
    fn normalized_instrument_grid_anchor_is_independent_of_sensitivity_frequency()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        assert_close(reference.configuration.sensitivity_frequency_hz, 10.0, 0.0);
        let snapshot = admitted_response(&supported_stationxml(&reference.configuration))?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        let design = CausalResponseCorrectionDesign::for_response(
            test_config()?,
            100.0,
            reference.configuration.sensitivity_frequency_hz,
            response,
        )
        .map_err(|error| format!("reference fixture rejected: {error:?}"))?;
        let frequencies = [1.0, 10.0];
        let one_hz = design.normalized_instrument_response_grid(response, 1.0, &frequencies)?;
        let sensitivity =
            design.normalized_instrument_response_grid(response, 10.0, &frequencies)?;

        assert_close(one_hz[0].magnitude, 1.0, 2.0e-15);
        assert_close(sensitivity[1].magnitude, 1.0, 2.0e-15);
        assert!((one_hz[1].magnitude - sensitivity[1].magnitude).abs() > 1.0e-3);
        Ok(())
    }

    #[test]
    fn normalized_instrument_grid_rejects_mismatched_stage_and_invalid_frequency()
    -> Result<(), Box<dyn Error>> {
        let original = bounded_full_response_stationxml();
        let snapshot = admitted_response(&original)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing full response")?;
        let design =
            CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 1.0, response)
                .map_err(|error| format!("bounded fixture rejected: {error:?}"))?;

        let changed = original.replacen(
            "<Zero number=\"2\"><Real>-0.02</Real>",
            "<Zero number=\"2\"><Real>-0.021</Real>",
            1,
        );
        let changed_snapshot = admitted_response(&changed)?;
        let changed_response = changed_snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing changed response")?;
        assert_eq!(
            design
                .normalized_instrument_response_grid(changed_response, 1.0, &[1.0])
                .expect_err("a different response stage must be rejected"),
            InstrumentResponseGridError::ResponseStageMismatch
        );
        assert!(matches!(
            design
                .normalized_instrument_response_grid(response, 1.0, &[f64::NAN])
                .expect_err("a non-finite grid must be rejected"),
            InstrumentResponseGridError::EvaluationRejected { .. }
        ));
        assert!(matches!(
            design
                .normalized_instrument_response_grid(response, f64::NAN, &[1.0])
                .expect_err("a non-finite anchor must be rejected"),
            InstrumentResponseGridError::EvaluationRejected { .. }
        ));
        Ok(())
    }

    #[test]
    fn bounded_full_response_matches_independent_scipy_1_18_reference() -> Result<(), Box<dyn Error>>
    {
        let reference: BoundedReferenceCorpus = serde_json::from_str(SCIPY_BOUNDED_REFERENCE)?;
        assert_eq!(
            reference.schema,
            "eew.scipy-bounded-full-response-reference/2"
        );
        assert_eq!(reference.reference.scipy_version, "1.18.0");
        assert_eq!(reference.reference.numpy_version, "2.5.2");
        assert_eq!(reference.reference.generator, "generate_reference.py/2");
        assert_eq!(
            reference.reference.implementation,
            "scipy.signal.butter+bilinear_zpk+zpk2sos+sosfreqz+freqz+sosfilt+lfilter"
        );
        assert_eq!(
            reference.reference.evidence_class,
            "registered_synthetic_fault_injection"
        );
        let configuration = &reference.configuration;
        assert_close(configuration.sample_rate_hz, 100.0, 0.0);
        assert_close(configuration.high_pass_hz, 0.5, 0.0);
        assert_close(configuration.low_pass_hz, 20.0, 0.0);
        assert_close(configuration.sensitivity_frequency_hz, 1.0, 0.0);
        assert_close(configuration.normalization_frequency_hz, 1.0, 0.0);
        assert_close(configuration.normalization_factor, 1.0, 0.0);
        assert_close(configuration.declared_correction_seconds, 0.02, 0.0);
        assert_eq!(configuration.target_delay_samples, 7);
        assert_eq!(configuration.sensor_zeros.len(), 4);
        assert_eq!(configuration.sensor_poles.len(), 6);
        assert_eq!(
            configuration.digital_fir,
            vec![0.02, -0.03, 0.05, 0.78, 0.25, -0.10, 0.04, -0.02, 0.01]
        );

        let snapshot = admitted_response(&bounded_full_response_stationxml())?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing full response")?;
        let design = CausalResponseCorrectionDesign::for_response(
            CausalPassbandConfig::new(
                configuration.high_pass_hz,
                configuration.low_pass_hz,
                100_000_000,
                8,
                512,
            )?,
            configuration.sample_rate_hz,
            configuration.sensitivity_frequency_hz,
            response,
        )
        .map_err(|error| format!("bounded fixture rejected: {error:?}"))?;
        let ResponseCorrectionImplementation::BoundedFull { design: full } = &design.implementation
        else {
            return Err("fixture did not select bounded full correction".into());
        };
        assert_eq!(full.identity, crate::BOUNDED_FULL_RESPONSE_IDENTITY);
        assert_eq!(
            full.reference_identity,
            crate::BOUNDED_FULL_RESPONSE_REFERENCE_IDENTITY
        );
        assert_eq!(full.analog_zeros.len(), configuration.sensor_zeros.len());
        assert_eq!(full.analog_poles.len(), configuration.sensor_poles.len());
        let mut expected_zeros = configuration.sensor_zeros.clone();
        let mut expected_poles = configuration.sensor_poles.clone();
        for roots in [&mut expected_zeros, &mut expected_poles] {
            roots.sort_by(|left, right| {
                left[0]
                    .total_cmp(&right[0])
                    .then_with(|| left[1].total_cmp(&right[1]))
            });
        }
        for (actual, expected) in full.analog_zeros.iter().zip(&expected_zeros) {
            assert_close(actual.real, expected[0], 0.0);
            assert_close(actual.imaginary, expected[1], 0.0);
        }
        for (actual, expected) in full.analog_poles.iter().zip(&expected_poles) {
            assert_close(actual.real, expected[0], 0.0);
            assert_close(actual.imaginary, expected[1], 0.0);
        }
        assert_eq!(full.selected_tap_count, reference.selection.tap_count);
        assert_eq!(
            full.selected_ridge_exponent,
            reference.selection.ridge_exponent
        );
        assert_close(full.selected_ridge, reference.selection.ridge, 0.0);
        assert_eq!(
            full.residual_fir_taps.len(),
            reference.selection.residual_fir_taps.len()
        );
        for (actual, expected) in full
            .residual_fir_taps
            .iter()
            .zip(&reference.selection.residual_fir_taps)
        {
            assert_close(*actual, *expected, 1.0e-8);
        }

        for expected in &reference.correction_frequency_response {
            let actual = design.response_at(expected.frequency_hz)?;
            assert_close(actual.magnitude, expected.magnitude, 1.0e-7);
            let phase_delta = (actual.phase_radians - expected.phase_radians)
                .sin()
                .atan2((actual.phase_radians - expected.phase_radians).cos());
            assert_close(phase_delta, 0.0, 1.0e-7);
        }

        let validation = &full.validation;
        let expected_fine = &reference.validation.fine;
        assert_close(
            validation.maximum_magnitude_error,
            expected_fine.maximum_magnitude_error,
            2.0e-8,
        );
        assert_close(
            validation.rms_magnitude_error,
            expected_fine.rms_magnitude_error,
            2.0e-8,
        );
        assert_close(
            validation.mean_delay_seconds,
            expected_fine.mean_delay_seconds,
            2.0e-8,
        );
        assert_close(
            validation.delay_spread_seconds,
            expected_fine.delay_spread_seconds,
            2.0e-8,
        );
        assert_close(
            validation.residual_fir_maximum_gain,
            expected_fine.residual_fir_maximum_gain,
            2.0e-8,
        );
        let expected_resolution = &reference.validation.resolution;
        assert_close(
            validation.resolution.maximum_magnitude_error_delta,
            expected_resolution.maximum_magnitude_error_delta,
            2.0e-8,
        );
        assert_close(
            validation.resolution.rms_magnitude_error_delta,
            expected_resolution.rms_magnitude_error_delta,
            2.0e-8,
        );
        assert_close(
            validation.resolution.mean_delay_seconds_delta,
            expected_resolution.mean_delay_seconds_delta,
            2.0e-8,
        );
        assert_close(
            validation.resolution.delay_spread_seconds_delta,
            expected_resolution.delay_spread_seconds_delta,
            2.0e-8,
        );
        assert_close(
            validation.residual_fir_l1_norm,
            reference.validation.residual_fir_l1_norm,
            2.0e-8,
        );
        assert!(
            validation.transient_tail_mass_fraction
                <= crate::FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION
        );
        assert!(
            reference.validation.transient_tail_mass_fraction
                <= crate::FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION
        );
        assert!(
            validation.transient_guard_mass_fraction
                <= crate::FULL_RESPONSE_MAX_TRANSIENT_GUARD_FRACTION
        );
        assert!(
            reference.validation.transient_guard_mass_fraction
                <= crate::FULL_RESPONSE_MAX_TRANSIENT_GUARD_FRACTION
        );

        assert_eq!(reference.split.index, reference.split.first_output.len());
        assert_eq!(
            reference.output.len() - reference.split.index,
            reference.split.second_output.len()
        );
        assert!(reference.split.one_shot_maximum_absolute_delta <= 2.0e-14);
        let sections = design.implementation.sections();
        let mut states = vec![SectionState::default(); sections.len()];
        let mut fir = FirState::new(design.residual_fir_tap_count);
        let mut observed = Vec::with_capacity(reference.input.len());
        for (chunk, expected_chunk) in [
            (
                &reference.input[..reference.split.index],
                &reference.split.first_output,
            ),
            (
                &reference.input[reference.split.index..],
                &reference.split.second_output,
            ),
        ] {
            for (input, expected) in chunk.iter().zip(expected_chunk) {
                let mut output = *input;
                for (section, state) in sections.iter().copied().zip(&mut states) {
                    output = state.run(section, output);
                }
                output = fir.run(design.implementation.residual_fir_taps(), output);
                assert_close(output, *expected, 2.0e-8);
                observed.push(output);
            }
        }
        assert_eq!(observed.len(), reference.output.len());
        for (actual, expected) in observed.iter().zip(&reference.output) {
            assert_close(*actual, *expected, 2.0e-8);
        }
        assert_eq!(observed, process_reference(&design, &reference.input));
        Ok(())
    }

    #[test]
    fn bounded_full_response_invalid_roots_fail_closed_with_typed_reasons()
    -> Result<(), Box<dyn Error>> {
        let source = bounded_full_response_stationxml();
        let cases = [
            (
                source.replacen(
                    "<Real>-35</Real><Imaginary>-70</Imaginary>",
                    "<Real>35</Real><Imaginary>-70</Imaginary>",
                    1,
                ),
                ResponseRootKind::Pole,
                false,
            ),
            (
                source.replacen(
                    "<Real>-0.02</Real><Imaginary>0</Imaginary>",
                    "<Real>0.02</Real><Imaginary>0</Imaginary>",
                    1,
                ),
                ResponseRootKind::Zero,
                false,
            ),
            (
                source.replacen(
                    "<Real>-35</Real><Imaginary>70</Imaginary>",
                    "<Real>-35</Real><Imaginary>71</Imaginary>",
                    1,
                ),
                ResponseRootKind::Pole,
                true,
            ),
        ];
        for (document, expected_kind, non_conjugate) in cases {
            let snapshot = admitted_response(&document)?;
            let response = snapshot.catalog().epochs()[0]
                .instrument_response()
                .ok_or("missing full response")?;
            let result =
                CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 1.0, response);
            if non_conjugate {
                assert!(matches!(
                    result,
                    Err(ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                        detail: BoundedResponseCorrectionRejection::NonConjugateRoots { kind },
                    }) if kind == expected_kind
                ));
            } else {
                assert!(matches!(
                    result,
                    Err(ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                        detail: BoundedResponseCorrectionRejection::InvalidRoot { kind, .. },
                    }) if kind == expected_kind
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn every_registered_synthetic_root_family_is_finite_and_prefix_causal()
    -> Result<(), Box<dyn Error>> {
        for (_, document, expected_zeros, expected_poles) in bounded_root_family_stationxmls() {
            let snapshot = admitted_response(&document)?;
            let response = snapshot.catalog().epochs()[0]
                .instrument_response()
                .ok_or("missing full response")?;
            let design =
                CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 1.0, response)
                    .map_err(|error| {
                        format!("synthetic {expected_zeros}/{expected_poles}: {error:?}")
                    })?;
            let ResponseCorrectionImplementation::BoundedFull { design: bounded } =
                &design.implementation
            else {
                return Err("synthetic family did not select bounded correction".into());
            };
            assert_eq!(bounded.analog_zeros.len(), expected_zeros);
            assert_eq!(bounded.analog_poles.len(), expected_poles);
            assert!(matches!(bounded.selected_tap_count, 9 | 17 | 33 | 65));

            let mut input = vec![1.0_f64; 4_096];
            for value in &mut input[..256] {
                *value = 0.0;
            }
            for (index, value) in input.iter_mut().enumerate() {
                let sample = f64::from(
                    u32::try_from(index).expect("bounded synthetic sample index fits u32"),
                );
                *value += 0.5 * (std::f64::consts::TAU * 3.0 * sample / 100.0).sin()
                    + 0.1 * (std::f64::consts::TAU * 27.0 * sample / 100.0).sin();
            }
            let output = process_reference(&design, &input);
            assert!(output.iter().all(|value| value.is_finite()));
            let prefix = process_reference(&design, &input[..3_072]);
            assert_eq!(prefix, output[..prefix.len()]);
        }
        Ok(())
    }

    #[test]
    fn adr0050_public_contract_vectors_bind_every_registered_rust_family()
    -> Result<(), Box<dyn Error>> {
        let reference: ContractAuditReference = serde_json::from_str(ADR0050_CONTRACT_AUDIT)?;
        assert_eq!(
            reference.schema_version,
            "eew.adr0050-natural-signal-contract-audit/1"
        );
        assert_eq!(
            reference.audit_identity,
            "eew-reference/adr0050-public-stage-contract-audit/1"
        );
        assert_eq!(reference.families.len(), 3);

        let resampling = CausalResamplingDesign::for_input_rate(
            CausalResamplingConfig::new(50, 16, 8, 512, 512)?,
            100.0,
        )
        .map_err(|error| format!("registered resampling design unavailable: {error:?}"))?;
        assert_eq!(resampling.summary().decimation_factor, 2);
        assert_eq!(resampling.coefficients().len(), 65);

        for (family, document, expected_zeros, expected_poles) in bounded_root_family_stationxmls()
        {
            let expected = reference
                .families
                .iter()
                .find(|candidate| candidate.family == family)
                .ok_or_else(|| format!("missing ADR-0050 family {family}"))?;
            let snapshot = admitted_response(&document)?;
            let response = snapshot.catalog().epochs()[0]
                .instrument_response()
                .ok_or("missing full response")?;
            let design =
                CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 1.0, response)
                    .map_err(|error| format!("synthetic {family}: {error:?}"))?;
            let ResponseCorrectionImplementation::BoundedFull { design: bounded } =
                &design.implementation
            else {
                return Err(format!("synthetic {family} did not select bounded correction").into());
            };

            assert_eq!(bounded.analog_zeros.len(), expected_zeros);
            assert_eq!(bounded.analog_poles.len(), expected_poles);
            assert_eq!(bounded.selected_tap_count, expected.selected_tap_count);
            assert_eq!(
                bounded.selected_ridge_exponent,
                expected.selected_ridge_exponent
            );
            assert_eq!(bounded.sos_sections.len(), expected.base_sos.len());
            for frequency_hz in [0.5, 1.0, 4.0, 10.0, 20.0, 24.0] {
                let actual = sos_cascade_response(
                    bounded
                        .sos_sections
                        .iter()
                        .map(|section| section.as_sos_row()),
                    frequency_hz,
                );
                let expected =
                    sos_cascade_response(expected.base_sos.iter().copied(), frequency_hz);
                assert_relative_close(actual.0, expected.0, 2.0e-10, 2.0e-11);
                assert_relative_close(actual.1, expected.1, 2.0e-10, 2.0e-11);
            }
            assert_eq!(
                bounded.residual_fir_taps.len(),
                expected.residual_fir_taps.len()
            );
            let residual_maximum_delta = bounded
                .residual_fir_taps
                .iter()
                .zip(&expected.residual_fir_taps)
                .map(|(actual, expected)| (actual - expected).abs())
                .fold(0.0_f64, f64::max);
            assert!(
                residual_maximum_delta <= 1.0e-8,
                "{family} residual FIR delta {residual_maximum_delta:.17e} exceeds 1e-8"
            );

            let correction = process_reference(&design, &expected.cross_language_vector.input);
            assert_eq!(
                correction.len(),
                expected.cross_language_vector.correction_output.len()
            );
            let correction_maximum_delta = correction
                .iter()
                .zip(&expected.cross_language_vector.correction_output)
                .map(|(actual, expected)| (actual - expected).abs())
                .fold(0.0_f64, f64::max);
            let correction_scale = expected
                .cross_language_vector
                .correction_output
                .iter()
                .map(|value| value.abs())
                .fold(1.0_f64, f64::max);

            let resampled = causal_fir_and_decimate(
                &correction,
                resampling.coefficients(),
                usize::try_from(resampling.summary().decimation_factor)?,
            );
            assert_eq!(
                resampled.len(),
                expected.cross_language_vector.resampled_output.len()
            );
            let resampling_maximum_delta = resampled
                .iter()
                .zip(&expected.cross_language_vector.resampled_output)
                .map(|(actual, expected)| (actual - expected).abs())
                .fold(0.0_f64, f64::max);
            let resampling_scale = expected
                .cross_language_vector
                .resampled_output
                .iter()
                .map(|value| value.abs())
                .fold(1.0_f64, f64::max);
            assert!(
                correction_maximum_delta <= 5.0e-8 * correction_scale,
                "{family} correction delta {correction_maximum_delta:.17e} exceeds its cross-runtime tolerance"
            );
            assert!(
                resampling_maximum_delta <= 5.0e-11 * resampling_scale,
                "{family} resampling delta {resampling_maximum_delta:.17e} exceeds its cross-runtime tolerance"
            );

            let state = &expected.segment_state_contract;
            assert_eq!(state.transport_record_boundary.state_action, "preserve");
            assert!(
                state
                    .transport_record_boundary
                    .correction_maximum_absolute_delta_from_one_shot
                    <= 5.0e-14
            );
            assert!(
                state
                    .transport_record_boundary
                    .resampling_maximum_absolute_delta_from_one_shot
                    <= 5.0e-14
            );
            let (first, second) = expected
                .cross_language_vector
                .input
                .split_at(state.split_native_index);
            let streamed = process_reference_chunks(&design, &[first, second]);
            assert_eq!(streamed, correction);
            let streamed_resampled = causal_fir_and_decimate(
                &streamed,
                resampling.coefficients(),
                usize::try_from(resampling.summary().decimation_factor)?,
            );
            assert_eq!(streamed_resampled, resampled);
            assert_eq!(
                state.discontinuities,
                [
                    ContractDiscontinuity {
                        cause: "gap".to_owned(),
                        state_action: "reset_to_zero".to_owned(),
                    },
                    ContractDiscontinuity {
                        cause: "overlap".to_owned(),
                        state_action: "reset_to_zero".to_owned(),
                    },
                ]
            );

            let reset = &state.reset_suffix_vector;
            assert_eq!(reset.input, second);
            let reset_correction = process_reference(&design, &reset.input);
            let reset_correction_scale = reset
                .correction_output
                .iter()
                .map(|value| value.abs())
                .fold(1.0_f64, f64::max);
            let reset_correction_delta = reset_correction
                .iter()
                .zip(&reset.correction_output)
                .map(|(actual, expected)| (actual - expected).abs())
                .fold(0.0_f64, f64::max);
            assert!(
                reset_correction_delta <= 5.0e-8 * reset_correction_scale,
                "{family} reset correction delta {reset_correction_delta:.17e} exceeds its cross-runtime tolerance"
            );
            let reset_resampled = causal_fir_and_decimate(
                &reset_correction,
                resampling.coefficients(),
                usize::try_from(resampling.summary().decimation_factor)?,
            );
            let reset_resampling_scale = reset
                .resampled_output
                .iter()
                .map(|value| value.abs())
                .fold(1.0_f64, f64::max);
            let reset_resampling_delta = reset_resampled
                .iter()
                .zip(&reset.resampled_output)
                .map(|(actual, expected)| (actual - expected).abs())
                .fold(0.0_f64, f64::max);
            assert!(
                reset_resampling_delta <= 5.0e-11 * reset_resampling_scale,
                "{family} reset resampling delta {reset_resampling_delta:.17e} exceeds its cross-runtime tolerance"
            );

            let validity = &state.validity_edges;
            assert_eq!(
                bounded.minimum_startup_samples,
                validity.response_required_native_samples_after_reset
            );
            assert_eq!(
                validity.response_first_valid_native_index_after_reset,
                bounded.minimum_startup_samples
            );
            assert_eq!(
                resampling
                    .summary()
                    .required_consecutive_valid_input_samples,
                validity.resampling_required_consecutive_valid_native_samples
            );
            let first_resampling_valid_native_index = bounded.minimum_startup_samples
                + resampling
                    .summary()
                    .required_consecutive_valid_input_samples
                - 1;
            let first_valid_output_index = first_resampling_valid_native_index
                .div_ceil(usize::try_from(resampling.summary().decimation_factor)?);
            assert_eq!(
                first_valid_output_index,
                validity.combined_first_valid_target_output_index_after_reset
            );
        }

        let expected = &reference.orientation_contract;
        assert_eq!(expected.identity, "adr0050-oblique-zne-stage-oracle/1");
        assert_eq!(
            expected.source_response_families_by_canonical_axis,
            [
                ContractOrientationSource {
                    axis: "z_up".to_owned(),
                    family: "0/4".to_owned(),
                },
                ContractOrientationSource {
                    axis: "north".to_owned(),
                    family: "2/4".to_owned(),
                },
                ContractOrientationSource {
                    axis: "east".to_owned(),
                    family: "4/6".to_owned(),
                },
            ]
        );
        assert!(expected.maximum_absolute_reconstruction_delta <= 2.0e-13);
        let orientation = CanonicalOrientationDesign::for_stationxml(
            CanonicalOrientationConfig::bounded(),
            expected
                .stationxml_azimuth_dip_degrees
                .map(|value| (value[0], value[1])),
        )
        .map_err(|error| format!("orientation oracle geometry unavailable: {error:?}"))?;
        for (actual, expected) in orientation
            .summary()
            .direction_cosine_rows_zne
            .into_iter()
            .flatten()
            .zip(expected.direction_cosine_rows_zne.into_iter().flatten())
        {
            assert_close(actual, expected, 2.0e-15);
        }
        for (actual, expected) in orientation
            .summary()
            .inverse_zne_from_sensor_rows
            .into_iter()
            .flatten()
            .zip(expected.inverse_zne_from_sensor_rows.into_iter().flatten())
        {
            assert_close(actual, expected, 5.0e-15);
        }
        assert_eq!(
            expected.sensor_vectors.len(),
            expected.canonical_zne_output.len()
        );
        for (sensor, expected) in expected
            .sensor_vectors
            .iter()
            .zip(&expected.canonical_zne_output)
        {
            let actual = orientation.transform_vector(*sensor)?;
            assert_close(actual.z_up, expected[0], 2.0e-12);
            assert_close(actual.north, expected[1], 2.0e-12);
            assert_close(actual.east, expected[2], 2.0e-12);
        }
        Ok(())
    }

    #[test]
    fn exp0011_target_audit_retains_the_rust_bound_production_lineage() -> Result<(), Box<dyn Error>>
    {
        let predecessor: serde_json::Value = serde_json::from_str(ADR0050_CONTRACT_AUDIT)?;
        let successor: serde_json::Value = serde_json::from_str(EXP0011_TARGET_AUDIT)?;
        assert_eq!(
            successor["schema_version"],
            "eew.exp0011-public-bounded-target-contract/3"
        );
        assert_eq!(
            successor["audit_identity"],
            "eew-reference/exp0011-public-bounded-target-audit/3"
        );
        assert_eq!(
            successor["registration_correction"]["sha256"],
            "999154881a155fde430fa93be71df0952857c5c495c1acd66cd295e436306e17"
        );
        assert_eq!(
            successor["aggregate"]["even_fft_grid_correction_bound"],
            true
        );
        assert_eq!(
            successor["registration_correction_2"]["sha256"],
            "2adc3deb7770f9cd0e820527933d292474acfb138fd582eb8935f08400e5c09e"
        );
        assert_eq!(
            successor["aggregate"]["exact_frequency_array_correction_bound"],
            true
        );
        assert_eq!(
            successor["source_contracts"]["rust_stage_contract"]["schema_version"],
            predecessor["schema_version"]
        );
        assert_eq!(
            successor["source_contracts"]["rust_stage_contract"]["audit_identity"],
            predecessor["audit_identity"]
        );
        assert_eq!(
            successor["source_contracts"]["rust_stage_contract"]["deterministic_summary_sha256"],
            predecessor["deterministic_summary_sha256"]
        );

        let predecessor_families = predecessor["families"]
            .as_array()
            .ok_or("ADR-0050 families are not an array")?;
        let successor_families = successor["families"]
            .as_array()
            .ok_or("EXP-0011 families are not an array")?;
        assert_eq!(successor_families.len(), 3);
        for successor_family in successor_families {
            let family = successor_family["family"]
                .as_str()
                .ok_or("EXP-0011 family identity is not text")?;
            let predecessor_family = predecessor_families
                .iter()
                .find(|candidate| candidate["family"] == family)
                .ok_or_else(|| format!("ADR-0050 omits family {family}"))?;
            for (successor_signal, predecessor_signal) in [
                ("passband_multitone", "passband"),
                ("low_transition", "low_transition"),
                ("high_transition", "high_transition"),
                ("deterministic_broadband", "broadband"),
            ] {
                assert_eq!(
                    successor_family["cases"][successor_signal]["rust_bound_production_output_sha256"],
                    predecessor_family["cases"][predecessor_signal]["production_output_sha256"],
                    "{family} {successor_signal} lost its Rust-bound source vector"
                );
            }
        }
        assert_eq!(
            successor["aggregate"]["all_combined_target_comparisons_pass"],
            true
        );
        assert_eq!(successor["aggregate"]["rust_stage_contract_bound"], true);
        assert_eq!(successor["aggregate"]["scientific_gate_result"], false);
        Ok(())
    }

    #[test]
    fn bounded_full_response_has_no_fallback_when_registry_cannot_equalize_chain()
    -> Result<(), Box<dyn Error>> {
        let numerators = (0..33)
            .map(|index| {
                let value = usize::from(index == 32);
                format!("<NumeratorCoefficient i=\"{index}\">{value}</NumeratorCoefficient>")
            })
            .collect::<String>();
        let stage = format!(
            r#"<Stage number="2"><FIR>
              <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
              <Symmetry>NONE</Symmetry>{numerators}
            </FIR><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0.32</Delay><Correction>0.02</Correction></Decimation>
            <StageGain><Value>1000</Value><Frequency>1</Frequency></StageGain></Stage>"#
        );
        let document = replace_stage(&bounded_full_response_stationxml(), 2, &stage);
        let snapshot = admitted_response(&document)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing full response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 1.0, response),
            Err(
                ResponseCorrectionUnavailableReason::BoundedFullResponseRejected {
                    detail: BoundedResponseCorrectionRejection::NoRegisteredCandidate,
                }
            )
        ));
        Ok(())
    }

    #[test]
    fn bounded_full_response_streams_reuses_design_and_resets_sample_state()
    -> Result<(), Box<dyn Error>> {
        full_response_streaming_check(
            &bounded_full_response_stationxml(),
            ResponseCorrectionProfile::LegacyV3,
        )
    }

    #[test]
    fn complete_anchor_v4_streams_reuses_design_and_resets_sample_state()
    -> Result<(), Box<dyn Error>> {
        full_response_streaming_check(
            &odd_full_response_stationxml(),
            ResponseCorrectionProfile::CompleteAnchorV4,
        )
    }

    #[test]
    fn compensated_anchor_v5_matches_augmented_qr_reference() -> Result<(), Box<dyn Error>> {
        #[derive(serde::Deserialize)]
        struct Reference {
            absolute_coefficient_tolerance: f64,
            families: Vec<Family>,
        }
        #[derive(serde::Deserialize)]
        struct Family {
            family: String,
            selected_tap_count: usize,
            selected_ridge_exponent: u32,
            qr_coefficients: Vec<f64>,
        }
        let reference: Reference = serde_json::from_str(include_str!(
            "../../../tests/fixtures/compensated-response-reference/v1/reference.json"
        ))?;
        assert_eq!(reference.absolute_coefficient_tolerance, 1.0e-8);
        for (family, document, _, _) in bounded_root_family_stationxmls() {
            let expected = reference
                .families
                .iter()
                .find(|row| row.family == family)
                .ok_or("missing QR reference family")?;
            let snapshot = admitted_response(&document)?;
            let response = snapshot.catalog().epochs()[0]
                .instrument_response()
                .ok_or("missing fixture response")?;
            let design = CausalResponseCorrectionDesign::for_response_with_profile(
                test_config()?,
                100.0,
                1.0,
                response,
                ResponseCorrectionProfile::CompensatedAnchorV5,
            )
            .map_err(|reason| format!("compensated fixture rejected: {reason:?}"))?;
            let ResponseCorrectionImplementation::BoundedFull { design: full } =
                design.implementation
            else {
                return Err("fixture did not select bounded correction".into());
            };
            assert_eq!(
                full.identity,
                "eew-core/bounded-rational-fir-full-response-correction/3"
            );
            assert_eq!(full.selected_tap_count, expected.selected_tap_count);
            assert_eq!(
                full.selected_ridge_exponent,
                expected.selected_ridge_exponent
            );
            assert_eq!(full.residual_fir_taps.len(), expected.qr_coefficients.len());
            let maximum = full
                .residual_fir_taps
                .iter()
                .zip(&expected.qr_coefficients)
                .map(|(actual, expected)| (actual - expected).abs())
                .fold(0.0_f64, f64::max);
            assert!(
                maximum <= reference.absolute_coefficient_tolerance,
                "{family} compensated coefficients differ from QR by {maximum:.17e}"
            );
        }
        Ok(())
    }

    #[test]
    fn compensated_anchor_v5_streams_reuses_design_and_resets_sample_state()
    -> Result<(), Box<dyn Error>> {
        full_response_streaming_check(
            &odd_full_response_stationxml(),
            ResponseCorrectionProfile::CompensatedAnchorV5,
        )
    }

    #[test]
    fn development_displacement_cancels_integrator_poles_and_keeps_startup_visible()
    -> Result<(), Box<dyn Error>> {
        let mut tested = 0;
        let mut shortened = false;
        for (family, document, _, _) in bounded_root_family_stationxmls() {
            let (unit, order) = match family {
                "0/4" => (PhysicalUnit::MetresPerSecondSquared, 2),
                "2/4" => (PhysicalUnit::MetresPerSecond, 1),
                _ => continue,
            };
            let snapshot = admitted_response(&document)?;
            let response = snapshot.catalog().epochs()[0]
                .instrument_response()
                .ok_or("missing fixture response")?;
            let analyzer = CausalResponseCorrectionAnalyzer::development_displacement(
                test_config()?,
                ResponseCorrectionProfile::CompensatedAnchorV5,
            )?;
            let original = CausalResponseCorrectionDesign::for_response_with_profile(
                analyzer.config(),
                100.0,
                1.0,
                response,
                ResponseCorrectionProfile::CompensatedAnchorV5,
            )
            .map_err(|reason| format!("original fixture rejected: {reason:?}"))?;
            let converted = original
                .clone()
                .into_development_displacement(unit, DisplacementStartup::Fixed)
                .map_err(|reason| format!("displacement fixture rejected: {reason:?}"))?;
            assert_eq!(
                converted.minimum_startup_samples,
                DEVELOPMENT_DISPLACEMENT_WARMUP_SAMPLES
            );
            let qualified = original
                .clone()
                .into_development_displacement(unit, DisplacementStartup::ResponseQualified)
                .map_err(|reason| format!("response-qualified fixture rejected: {reason:?}"))?;
            let startup = qualified.minimum_startup_samples;
            assert!(
                (DEVELOPMENT_DISPLACEMENT_MINIMUM_STARTUP_SAMPLES
                    ..=DEVELOPMENT_DISPLACEMENT_WARMUP_SAMPLES)
                    .contains(&startup)
            );
            assert_eq!(startup % DEVELOPMENT_DISPLACEMENT_STARTUP_STEP_SAMPLES, 0);
            shortened |= startup < converted.minimum_startup_samples;
            let before = original.implementation.sections();
            let after = converted.implementation.sections();
            assert_eq!(after, qualified.implementation.sections());
            assert_eq!(
                converted.implementation.residual_fir_taps(),
                qualified.implementation.residual_fir_taps()
            );
            if startup > DEVELOPMENT_DISPLACEMENT_MINIMUM_STARTUP_SAMPLES {
                let previous = startup - DEVELOPMENT_DISPLACEMENT_STARTUP_STEP_SAMPLES;
                assert!(matches!(
                    crate::bounded_response_equalizer::validate_transient(
                        &after,
                        qualified.implementation.residual_fir_taps(),
                        previous,
                        previous,
                    ),
                    Err(BoundedResponseCorrectionRejection::TransientValidationFailed { .. })
                ));
            }
            assert_eq!(before.len(), after.len());
            for (original, converted) in before.iter().zip(&after) {
                assert_eq!(original.a0.to_bits(), converted.a0.to_bits());
                assert_eq!(original.a1.to_bits(), converted.a1.to_bits());
                assert_eq!(original.a2.to_bits(), converted.a2.to_bits());
            }
            assert_close(converted.response_at(0.0)?.magnitude, 0.0, 0.0);
            for frequency in [0.075, 0.2, 1.0, 3.0, 20.0] {
                let input = original.response_at(frequency)?;
                let output = converted.response_at(frequency)?;
                let trapezoidal =
                    (200.0 * (std::f64::consts::PI * frequency / 100.0).tan()).powi(-order);
                assert_close(output.magnitude / input.magnitude, trapezoidal, 1.0e-9);
                let phase = output.phase_radians - input.phase_radians
                    + std::f64::consts::FRAC_PI_2 * f64::from(order);
                assert_close(phase.sin(), 0.0, 1.0e-9);
                assert!(phase.cos() > 0.0);
            }
            if order == 1 {
                assert!(matches!(
                    original.into_development_displacement(
                        PhysicalUnit::MetresPerSecondSquared,
                        DisplacementStartup::Fixed,
                    ),
                    Err(
                        ResponseCorrectionUnavailableReason::InsufficientDisplacementDcZeros {
                            observed: 2,
                            required: 3
                        }
                    )
                ));
            }
            tested += 1;
        }
        assert_eq!(tested, 2);
        assert!(shortened);
        Ok(())
    }

    fn full_response_streaming_check(
        document: &str,
        profile: ResponseCorrectionProfile,
    ) -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_response(document)?;
        let input = |offset: usize| {
            (0..100)
                .map(|index| {
                    let sample = f64::from(
                        u32::try_from(offset + index).expect("bounded fixture index fits u32"),
                    );
                    2_000.0
                        * (0.7 * (std::f64::consts::TAU * 4.0 * sample / 100.0).sin()
                            + 0.2 * (std::f64::consts::TAU * 17.0 * sample / 100.0).sin())
                })
                .collect::<Vec<_>>()
        };
        let first = normalized_record_at(&snapshot, 3, 0, input(0), 1)?;
        let second = normalized_record_at(&snapshot, 4, 0, input(100), 2)?;
        let after_gap = normalized_record_at(&snapshot, 6, 0, input(200), 3)?;
        let mut assembler = assembler()?;
        let first_window = emit_one(&mut assembler, &first, 1)?;
        let second_window = emit_one(&mut assembler, &second, 2)?;
        let gap_window = emit_one(&mut assembler, &after_gap, 3)?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let first_health = health.assess_window(&first_window)?;
        let second_health = health.assess_window(&second_window)?;
        let gap_health = health.assess_window(&gap_window)?;
        let mut analyzer = CausalResponseCorrectionAnalyzer::with_profile(test_config()?, profile);
        let first_corrected = analyzer.process_window(&first_window, &first_health)?;
        let second_corrected = analyzer.process_window(&second_window, &second_health)?;
        let gap_corrected = analyzer.process_window(&gap_window, &gap_health)?;
        assert_eq!(analyzer.statistics().design_derivations, 1);
        assert_eq!(analyzer.statistics().design_reuses, 2);
        let first_channel = &first_corrected.channels()[0];
        let second_channel = &second_corrected.channels()[0];
        let gap_channel = &gap_corrected.channels()[0];
        let design = &first_channel
            .corrected()
            .ok_or("missing bounded first output")?
            .basis()
            .design;
        assert!(matches!(
            design.implementation,
            ResponseCorrectionImplementation::BoundedFull { .. }
        ));
        assert_eq!(
            first_channel
                .summary()
                .validity
                .as_ref()
                .ok_or("missing bounded validity")?
                .required_warmup_samples,
            3_000
        );
        assert_eq!(
            first_channel
                .summary()
                .validity
                .as_ref()
                .ok_or("missing bounded validity")?
                .valid_from_sample_index,
            None
        );
        let mut contiguous = physical_values(&first)?.to_vec();
        contiguous.extend_from_slice(physical_values(&second)?);
        let expected = process_reference(design, &contiguous);
        let mut actual = first_channel
            .corrected()
            .ok_or("missing bounded first output")?
            .values()
            .to_vec();
        actual.extend_from_slice(
            second_channel
                .corrected()
                .ok_or("missing bounded second output")?
                .values(),
        );
        for (actual, expected) in actual.iter().zip(&expected) {
            assert_close(*actual, *expected, 2.0e-11);
        }
        let gap_expected = process_reference(design, physical_values(&after_gap)?);
        for (actual, expected) in gap_channel
            .corrected()
            .ok_or("missing bounded gap output")?
            .values()
            .iter()
            .zip(&gap_expected)
        {
            assert_close(*actual, *expected, 2.0e-11);
        }
        assert!(matches!(
            gap_channel.summary().continuity,
            ResponseCorrectionContinuity::Reset { ref reasons }
                if reasons == &[ResponseCorrectionResetReason::Gap {
                    duration_nanos: 1_000_000_000,
                }]
        ));
        Ok(())
    }

    #[test]
    fn explicit_signal_reset_reuses_design_but_restarts_values_and_warmup()
    -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_response(&bounded_full_response_stationxml())?;
        let first = normalized_record_at(&snapshot, 3, 0, vec![2_000.0; 100], 1)?;
        let second = normalized_record_at(&snapshot, 4, 0, vec![1_000.0; 100], 2)?;
        let third = normalized_record_at(&snapshot, 5, 0, vec![500.0; 100], 3)?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let mut analyzer = CausalResponseCorrectionAnalyzer::new(test_config()?);
        for (index, record) in [&first, &second, &third].into_iter().enumerate() {
            let window = emit_one(&mut assembler, record, u64::try_from(index + 1)?)?;
            let health = health.assess_window(&window)?;
            let corrected = analyzer.process_window(&window, &health)?;
            let mut fresh = CausalResponseCorrectionAnalyzer::new(test_config()?);
            assert_eq!(corrected, fresh.process_window(&window, &health)?);
            assert!(corrected.channels()[0].corrected().is_some());
            assert_eq!(
                corrected.channels()[0]
                    .summary()
                    .validity
                    .as_ref()
                    .ok_or("missing reset validity")?
                    .samples_before_record,
                0
            );
            if index == 0 {
                assert_eq!(
                    analyzer.reset_sources(&[canonical_source(record).to_owned()].into())?,
                    1
                );
            } else {
                analyzer.reset()?;
            }
        }
        assert_eq!(analyzer.statistics().design_derivations, 1);
        assert_eq!(analyzer.statistics().design_reuses, 2);
        Ok(())
    }

    #[test]
    fn identical_epoch_reuses_response_design_across_delivery_paths_with_fresh_signal_history()
    -> Result<(), Box<dyn Error>> {
        let snapshot = admitted_response(&bounded_full_response_stationxml())?;
        let first = normalized_record_at(&snapshot, 3, 0, vec![2_000.0; 100], 1)?;
        let alternate = normalized_record_from_delivery(
            &snapshot,
            4,
            0,
            vec![500.0; 100],
            "HHZ",
            100.0,
            RecordIdentity::new(
                ProviderId::new("alternate-provider")?,
                EndpointId::new("alternate-endpoint")?,
                TransportSessionId::new("alternate-session")?,
                first.raw_transport().identity().source().clone(),
                RecordSequence::new(2)?,
            ),
        )?;
        assert_eq!(first.metadata().epoch(), alternate.metadata().epoch());
        assert_ne!(stream_key(&first), stream_key(&alternate));
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let mut analyzer = CausalResponseCorrectionAnalyzer::new(test_config()?);
        let first = emit_one(&mut assembler, &first, 1)?;
        let first_health = health.assess_window(&first)?;
        assert!(
            analyzer.process_window(&first, &first_health)?.channels()[0]
                .corrected()
                .is_some()
        );

        let window = emit_one(&mut assembler, &alternate, 2)?;
        let assessed = health.assess_window(&window)?;
        let cached = analyzer.process_window(&window, &assessed)?;
        let mut fresh = CausalResponseCorrectionAnalyzer::new(test_config()?);
        assert_eq!(cached, fresh.process_window(&window, &assessed)?);
        assert_eq!(analyzer.statistics().design_derivations, 1);
        assert_eq!(analyzer.statistics().design_reuses, 1);
        assert_eq!(analyzer.statistics().tracked_streams, 2);
        assert_eq!(
            cached.channels()[0]
                .summary()
                .validity
                .as_ref()
                .ok_or("alternate validity")?
                .samples_before_record,
            0
        );
        Ok(())
    }

    #[test]
    fn prepared_response_preserves_initial_output_and_rechecks_the_exact_epoch()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let available = admitted_response(&supported_stationxml(&reference.configuration))?;
        let unavailable =
            admitted_response(&sensitivity_only_stationxml(&reference.configuration))?;
        let record = normalized_record_at(&available, 3, 0, vec![2_000.0; 100], 1)?;
        let other_record = normalized_record_at(&unavailable, 3, 0, vec![2_000.0; 100], 1)?;
        let mut assembler = assembler()?;
        let window = emit_one(&mut assembler, &record, 1)?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let assessed = health.assess_window(&window)?;
        let mut cold = CausalResponseCorrectionAnalyzer::new(test_config()?);
        let expected = cold.process_window(&window, &assessed)?;
        assert!(expected.channels()[0].corrected().is_some());

        let mut prepared = CausalResponseCorrectionAnalyzer::new(test_config()?);
        for _ in 0..2 {
            assert_eq!(
                prepared.prepare_epoch(record.metadata().epoch())?,
                ResponseDesignPreparation::Ready
            );
        }
        assert_eq!(prepared.statistics().tracked_streams, 0);
        assert_eq!(prepared.statistics().input_records, 0);
        assert_eq!(prepared.statistics().design_derivations, 1);
        assert_eq!(prepared.process_window(&window, &assessed)?, expected);
        assert_eq!(prepared.statistics().design_derivations, 1);
        assert_eq!(prepared.statistics().design_reuses, 1);

        let mut other_epoch = CausalResponseCorrectionAnalyzer::new(test_config()?);
        assert!(matches!(
            other_epoch.prepare_epoch(other_record.metadata().epoch())?,
            ResponseDesignPreparation::Unavailable(
                ResponseCorrectionUnavailableReason::CalibrationNotComplete { .. }
            )
        ));
        assert_eq!(other_epoch.process_window(&window, &assessed)?, expected);
        assert_eq!(other_epoch.statistics().design_derivations, 2);
        assert_eq!(other_epoch.statistics().design_reuses, 0);
        Ok(())
    }

    #[test]
    fn preparation_shares_designs_across_channels_with_original_epoch_bindings()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let document = supported_stationxml(&reference.configuration);
        let first = admitted_response(&document)?;
        let other = admitted_response(&document.replace(r#"code="HHZ""#, r#"code="HHN""#))?;
        let first_epoch = &first.catalog().epochs()[0];
        let other_epoch = &other.catalog().epochs()[0];
        assert_ne!(first_epoch.source(), other_epoch.source());
        assert_ne!(first_epoch.snapshot_sha256(), other_epoch.snapshot_sha256());
        assert_eq!(first_epoch.response_sha256(), other_epoch.response_sha256());

        let config = test_config()?;
        let mut cache = ResponsePreparationCache::new(1);
        let mut first_analyzer = CausalResponseCorrectionAnalyzer::new(config);
        let mut other_analyzer = CausalResponseCorrectionAnalyzer::new(config);
        assert_eq!(
            first_analyzer.prepare_epoch_with_cache(first_epoch, &mut cache)?,
            ResponseDesignPreparation::Ready
        );
        assert_eq!(
            other_analyzer.prepare_epoch_with_cache(other_epoch, &mut cache)?,
            ResponseDesignPreparation::Ready
        );
        assert_eq!(first_analyzer.statistics().design_derivations, 1);
        assert_eq!(other_analyzer.statistics().design_derivations, 0);
        assert_eq!(other_analyzer.statistics().tracked_streams, 0);
        assert_eq!(cache.reused_designs(), 1);
        let first_retained = &first_analyzer.design_results[first_epoch.source().canonical()];
        let other_retained = &other_analyzer.design_results[other_epoch.source().canonical()];
        assert_eq!(first_retained.epoch.as_ref(), first_epoch);
        assert_eq!(other_retained.epoch.as_ref(), other_epoch);
        assert!(Arc::ptr_eq(
            first_retained.result.as_ref().map_err(|_| "first design")?,
            other_retained.result.as_ref().map_err(|_| "other design")?,
        ));

        let record =
            normalized_record_with_channel(&other, 3, 0, vec![2_000.0; 100], 1, "HHN", 100.0)?;
        let mut assembler = assembler()?;
        let window = emit_one(&mut assembler, &record, 1)?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let assessed = health.assess_window(&window)?;
        let mut cold = CausalResponseCorrectionAnalyzer::new(config);
        let expected = cold.process_window(&window, &assessed)?;
        assert!(expected.channels()[0].corrected().is_some());
        assert_eq!(other_analyzer.process_window(&window, &assessed)?, expected);
        assert_eq!(other_analyzer.statistics().design_reuses, 1);
        Ok(())
    }

    #[test]
    fn preparation_distinguishes_response_rate_config_profile_and_startup()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let document = supported_stationxml(&reference.configuration);
        let original = admitted_response(&document)?;
        let altered =
            admitted_response(&document.replace("<Value>2000</Value>", "<Value>2500</Value>"))?;
        let other_rate = admitted_response(&document.replace(
            "<SampleRate>100</SampleRate>",
            "<SampleRate>80</SampleRate>",
        ))?;
        let epoch = &original.catalog().epochs()[0];
        let changed_response = &altered.catalog().epochs()[0];
        let changed_rate = &other_rate.catalog().epochs()[0];
        assert_ne!(changed_response.response_sha256(), epoch.response_sha256());
        assert_eq!(changed_rate.response_sha256(), epoch.response_sha256());
        assert_ne!(changed_rate.sample_rate_hz(), epoch.sample_rate_hz());

        let config = test_config()?;
        let mut cache = ResponsePreparationCache::new(9);
        let inputs = [
            (CausalResponseCorrectionAnalyzer::new(config), epoch),
            (
                CausalResponseCorrectionAnalyzer::new(config),
                changed_response,
            ),
            (CausalResponseCorrectionAnalyzer::new(config), changed_rate),
            (
                CausalResponseCorrectionAnalyzer::new(CausalPassbandConfig::new(
                    0.6,
                    20.0,
                    100_000_000,
                    8,
                    512,
                )?),
                epoch,
            ),
            (
                CausalResponseCorrectionAnalyzer::with_profile(
                    config,
                    ResponseCorrectionProfile::CompensatedAnchorV5,
                ),
                epoch,
            ),
            (
                CausalResponseCorrectionAnalyzer::development_displacement_with_startup(
                    config,
                    ResponseCorrectionProfile::CompensatedAnchorV5,
                    DisplacementStartup::Fixed,
                )?,
                epoch,
            ),
            (
                CausalResponseCorrectionAnalyzer::development_displacement_with_startup(
                    config,
                    ResponseCorrectionProfile::CompensatedAnchorV5,
                    DisplacementStartup::ResponseQualified,
                )?,
                epoch,
            ),
            (
                CausalResponseCorrectionAnalyzer::new(CausalPassbandConfig::new(
                    0.075,
                    20.0,
                    DEVELOPMENT_DISPLACEMENT_WARMUP_NANOS,
                    8,
                    512,
                )?),
                epoch,
            ),
        ];
        for (mut analyzer, epoch) in inputs {
            analyzer.prepare_epoch_with_cache(epoch, &mut cache)?;
            assert_eq!(analyzer.statistics().design_derivations, 1);
        }
        assert_eq!(cache.reused_designs(), 0);
        assert_eq!(cache.results.len(), 8);
        Ok(())
    }

    #[test]
    fn prepared_displacement_refuses_unpinned_epochs_and_reuses_design_after_reset()
    -> Result<(), Box<dyn Error>> {
        let (_, document, _, _) = bounded_root_family_stationxmls()
            .into_iter()
            .find(|(family, _, _, _)| *family == "2/4")
            .ok_or("fixture response")?;
        let pinned = admitted_response(&document)?;
        let different = admitted_response(&format!("{document}\n<!-- separate snapshot -->"))?;
        let samples = (0..100)
            .map(|index| 500.0 + f64::from(index % 7))
            .collect::<Vec<_>>();
        let first = normalized_record_at(&pinned, 3, 0, samples.clone(), 1)?;
        let second = normalized_record_at(&different, 4, 0, samples, 2)?;
        assert_ne!(
            first.metadata().epoch().snapshot_sha256(),
            second.metadata().epoch().snapshot_sha256()
        );
        let mut assembler = assembler()?;
        let first_window = emit_one(&mut assembler, &first, 1)?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let first_health = health.assess_window(&first_window)?;
        let mut analyzer = CausalResponseCorrectionAnalyzer::development_displacement_with_startup(
            test_config()?,
            ResponseCorrectionProfile::CompensatedAnchorV5,
            DisplacementStartup::ResponseQualified,
        )?;
        analyzer.require_prepared_displacement_responses();
        let unprepared = CausalResponseCorrectionAvailability::Unavailable {
            reason: ResponseCorrectionUnavailableReason::DisplacementResponseNotPrepared,
        };
        let refused = analyzer.process_window(&first_window, &first_health)?;
        assert_eq!(refused.channels()[0].summary().availability, unprepared);
        assert_eq!(analyzer.statistics().design_derivations, 0);
        assert_eq!(
            analyzer.prepare_epoch(first.metadata().epoch())?,
            ResponseDesignPreparation::Ready
        );
        analyzer.reset()?;
        let processed = analyzer.process_window(&first_window, &first_health)?;
        assert!(processed.channels()[0].corrected().is_some());
        let second_window = emit_one(&mut assembler, &second, 2)?;
        let second_health = health.assess_window(&second_window)?;
        let refused = analyzer.process_window(&second_window, &second_health)?;
        assert_eq!(refused.channels()[0].summary().availability, unprepared);
        assert_eq!(analyzer.statistics().design_derivations, 1);
        assert_eq!(analyzer.statistics().design_reuses, 1);
        Ok(())
    }

    #[test]
    fn repeated_static_response_refusal_reuses_exact_unavailable_result()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let snapshot = admitted_response(&sensitivity_only_stationxml(&reference.configuration))?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let mut analyzer = CausalResponseCorrectionAnalyzer::new(test_config()?);
        for index in 0..3_u8 {
            let record = normalized_record_at(
                &snapshot,
                3 + index,
                0,
                vec![2_000.0; 100],
                u64::from(index) + 1,
            )?;
            let window = emit_one(&mut assembler, &record, u64::from(index) + 1)?;
            let health = health.assess_window(&window)?;
            let refused = analyzer.process_window(&window, &health)?;
            let mut fresh = CausalResponseCorrectionAnalyzer::new(test_config()?);
            assert_eq!(refused, fresh.process_window(&window, &health)?);
            assert!(matches!(
                refused.channels()[0].summary().availability,
                CausalResponseCorrectionAvailability::Unavailable {
                    reason: ResponseCorrectionUnavailableReason::CalibrationNotComplete {
                        observed: CalibrationSupport::SensitivityOnly,
                    }
                }
            ));
        }
        assert_eq!(analyzer.statistics().design_derivations, 1);
        assert_eq!(analyzer.statistics().design_reuses, 0);
        assert_eq!(analyzer.statistics().unavailable_records, 3);
        assert_eq!(analyzer.statistics().tracked_streams, 0);
        Ok(())
    }

    #[test]
    fn changed_epoch_units_and_sample_rate_replace_the_retained_request()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let document = supported_stationxml(&reference.configuration);
        let acceleration = document.replace("<Name>M/S</Name>", "<Name>M/S**2</Name>");
        let slower = acceleration.replace(
            "<SampleRate>100</SampleRate>",
            "<SampleRate>50</SampleRate>",
        );
        assert_ne!(document, acceleration);
        assert_ne!(acceleration, slower);
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let mut analyzer = CausalResponseCorrectionAnalyzer::new(test_config()?);
        for (index, (document, rate)) in [
            (&document, 100.0),
            (&acceleration, 100.0),
            (&slower, 50.0),
            // Within the existing metadata and exact-grid admission tolerances,
            // but a distinct
            // effective wire rate still requires its own exact coefficients.
            (&document, 100.000_000_000_1),
            (&document, 100.0),
        ]
        .into_iter()
        .enumerate()
        {
            let snapshot = admitted_response(document)?;
            let record = normalized_record_with_channel(
                &snapshot,
                3 + u8::try_from(index)?,
                0,
                vec![2_000.0; 50],
                u64::try_from(index + 1)?,
                "HHZ",
                rate,
            )?;
            let window = emit_one(&mut assembler, &record, u64::try_from(index + 1)?)?;
            let health = health.assess_window(&window)?;
            let output = analyzer.process_window(&window, &health)?;
            let mut fresh = CausalResponseCorrectionAnalyzer::new(test_config()?);
            assert_eq!(output, fresh.process_window(&window, &health)?);
            let design = &output.channels()[0]
                .corrected()
                .ok_or("changed request was not corrected")?
                .basis()
                .design;
            assert_eq!(design.sample_rate_hz.to_bits(), rate.to_bits());
            assert_eq!(analyzer.design_results.len(), 1);
            analyzer.reset()?;
        }
        assert_eq!(analyzer.statistics().design_derivations, 5);
        assert_eq!(analyzer.statistics().design_reuses, 0);
        Ok(())
    }

    #[test]
    fn full_result_cache_does_not_refuse_another_stream_or_lose_state_local_reuse()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let unavailable =
            admitted_response(&sensitivity_only_stationxml(&reference.configuration))?;
        let available = admitted_response(
            &supported_stationxml(&reference.configuration).replace("code=\"HHZ\"", "code=\"HHN\""),
        )?;
        let config = CausalPassbandConfig::new(0.5, 20.0, 100_000_000, 1, 512)?;
        let mut analyzer = CausalResponseCorrectionAnalyzer::new(config);
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        for index in 0..4_u8 {
            let (snapshot, channel) = if index == 0 {
                (&unavailable, "HHZ")
            } else {
                (&available, "HHN")
            };
            let record = normalized_record_with_channel(
                snapshot,
                3 + index,
                0,
                vec![2_000.0; 100],
                u64::from(index) + 1,
                channel,
                100.0,
            )?;
            let window = emit_one(&mut assembler, &record, u64::from(index) + 1)?;
            let health = health.assess_window(&window)?;
            let output = analyzer.process_window(&window, &health)?;
            assert_eq!(output.channels()[0].corrected().is_some(), index != 0);
            assert_eq!(analyzer.design_results.len(), 1);
            assert!(analyzer.streams.len() <= 1);
            if index == 2 {
                assert_eq!(analyzer.statistics().design_derivations, 2);
                assert_eq!(analyzer.statistics().design_reuses, 1);
                assert_eq!(
                    analyzer.reset_sources(&[canonical_source(&record).to_owned()].into())?,
                    1
                );
            }
            if index == 3 {
                let mut fresh = CausalResponseCorrectionAnalyzer::new(config);
                assert_eq!(output, fresh.process_window(&window, &health)?);
            }
        }
        assert_eq!(analyzer.statistics().design_derivations, 3);
        assert_eq!(analyzer.statistics().overload_rejections, 0);
        Ok(())
    }

    #[test]
    fn failed_window_restores_replaced_design_result_and_signal_state() -> Result<(), Box<dyn Error>>
    {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let unavailable =
            admitted_response(&sensitivity_only_stationxml(&reference.configuration))?;
        let available = admitted_response(&supported_stationxml(&reference.configuration))?;
        let mut assembler = assembler()?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let first = normalized_record_at(&unavailable, 3, 0, vec![2_000.0; 100], 1)?;
        let first = emit_one(&mut assembler, &first, 1)?;
        let first_health = health.assess_window(&first)?;
        let mut analyzer = CausalResponseCorrectionAnalyzer::new(test_config()?);
        analyzer.process_window(&first, &first_health)?;
        let retained = analyzer.design_results.clone();
        let second = normalized_record_at(&available, 4, 0, vec![2_000.0; 100], 2)?;
        let second = emit_one(&mut assembler, &second, 2)?;
        let second_health = health.assess_window(&second)?;
        analyzer.counters.corrected_samples = u64::MAX;
        let before = analyzer.statistics();
        assert_eq!(
            analyzer.process_window(&second, &second_health),
            Err(CausalResponseCorrectionError::CounterOverflow)
        );
        assert_eq!(analyzer.statistics(), before);
        assert!(analyzer.streams.is_empty());
        for (key, entry) in &retained {
            assert!(Arc::ptr_eq(entry, &analyzer.design_results[key]));
        }
        analyzer.counters.corrected_samples = 0;
        let recovered = analyzer.process_window(&second, &second_health)?;
        let mut fresh = CausalResponseCorrectionAnalyzer::new(test_config()?);
        assert_eq!(recovered, fresh.process_window(&second, &second_health)?);
        assert_eq!(analyzer.statistics().design_derivations, 2);
        Ok(())
    }

    /// A channel with one non-physical contributor is unavailable, not a fault.
    ///
    /// Under ADR-0034 a channel reaches a window through however many records
    /// carried its samples. If one of them has no physical values the window
    /// cannot be corrected -- but that is an ordinary unavailable window, and
    /// the stream continues. It used to raise `WindowSummaryMismatch`, a hard
    /// error, which poisons the whole pipeline: on the real SCEDC archive that
    /// turned one channel's response gap into zero frames for every station
    /// from that point on.
    #[test]
    fn one_non_physical_contributor_makes_the_window_unavailable_not_poisoned()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        // A sensitivity at the bottom of the normal range, so that ordinary
        // counts convert finitely and a large one does not. This is the same
        // recipe the normalization tests use to reach a non-physical record.
        let brittle = supported_stationxml(&reference.configuration).replace(
            "<InstrumentSensitivity><Value>2000</Value>",
            "<InstrumentSensitivity><Value>2.2250738585072014e-308</Value>",
        );
        let snapshot = admitted_response(&brittle)?;

        // Two records tiling one window. The first converts; the second holds
        // a count that overflows on conversion, so it has no physical samples.
        let first = normalized_record_at(&snapshot, 3, 0, vec![1.0; 50], 21)?;
        let second = normalized_record_at(
            &snapshot,
            3,
            500_000_000,
            std::iter::repeat_n(1.0, 49)
                .chain(std::iter::once(f64::from(i32::MAX)))
                .collect(),
            22,
        )?;
        assert!(matches!(
            first.physical(),
            PhysicalSampleState::Available(_)
        ));
        assert!(matches!(
            second.physical(),
            PhysicalSampleState::Unavailable { .. }
        ));

        // A reorder window, so both records reach the window before it closes;
        // the module's default assembler has none and finalizes on first sight.
        let mut assembler = ComponentAssembler::new(ComponentAssemblyConfig::new(
            250_000_000,
            24,
            64,
            16,
            16,
            48,
            128,
        )?);
        let mut emitted = assembler
            .ingest(&first, MonotonicTimestamp::from_nanos(1))?
            .into_emitted();
        emitted.extend(
            assembler
                .ingest(&second, MonotonicTimestamp::from_nanos(2))?
                .into_emitted(),
        );
        emitted.extend(assembler.finish()?);
        assert_eq!(emitted.len(), 1);
        let window = &emitted[0];
        let channel = &window.channels()[0];
        assert_eq!(channel.slices().len(), 2, "both records reached the window");
        assert!(channel.is_complete(), "and between them they covered it");
        assert!(
            channel.physical_values().is_none(),
            "but one of them has no physical samples"
        );

        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let health = health.assess_window(window)?;
        let mut correction = CausalResponseCorrectionAnalyzer::new(test_config()?);
        let corrected = correction.process_window(window, &health)?;
        assert!(matches!(
            corrected.channels()[0].summary().availability,
            CausalResponseCorrectionAvailability::Unavailable {
                reason: ResponseCorrectionUnavailableReason::PartialPhysicalCoverage
            }
        ));
        assert_eq!(correction.statistics().unavailable_records, 1);
        Ok(())
    }

    /// A digital stage is measured, not assumed, and the measurement decides.
    ///
    /// ADR-0035. Everything after the sensor is swept across the detector's
    /// passband and admitted only if it is equivalent to a pass-through there,
    /// within the frozen tolerances. Each case below appends a third stage to
    /// the fixture, where a datalogger's digital chain would sit.
    #[test]
    fn a_digital_stage_is_admitted_by_measurement_and_refused_by_it() -> Result<(), Box<dyn Error>>
    {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let supported = supported_stationxml(&reference.configuration);
        let config = test_config()?;

        let with_digital_stage = |stage: &str| supported.replacen("</Response>", stage, 1);
        let design_for = |document: &str| -> Result<
            Result<CausalResponseCorrectionDesign, ResponseCorrectionUnavailableReason>,
            Box<dyn Error>,
        > {
            let snapshot = admitted_response(document)?;
            let response = snapshot.catalog().epochs()[0]
                .instrument_response()
                .ok_or("missing response")?
                .clone();
            Ok(CausalResponseCorrectionDesign::for_response(
                config, 100.0, 10.0, &response,
            ))
        };

        // Nothing digital at all: there is no chain, and the profile says so
        // rather than pretending it measured one.
        let bare = design_for(&supported)?.map_err(|reason| format!("{reason:?}"))?;
        assert_eq!(
            bare.digital_chain.verdict,
            crate::DigitalChainVerdict::NoDigitalChain
        );
        assert_eq!(bare.digital_chain.maximum_magnitude_deviation, 0.0);

        // A decimation by one at the record's own rate, with no coefficients
        // and no delay, changes nothing and is admitted.
        let identity = design_for(&with_digital_stage(
            r#"<Stage number="3"><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0</Delay><Correction>0</Correction></Decimation><StageGain><Value>1</Value><Frequency>10</Frequency></StageGain></Stage></Response>"#,
        ))?
        .map_err(|reason| format!("{reason:?}"))?;
        assert_eq!(
            identity.digital_chain.verdict,
            crate::DigitalChainVerdict::NoDigitalChain
        );

        // A delay declared with no coefficients behind it is metadata that
        // cannot be checked, and is refused rather than waved through.
        assert!(matches!(
            design_for(&with_digital_stage(
                r#"<Stage number="3"><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0.041607</Delay><Correction>0.041407</Correction></Decimation><StageGain><Value>1</Value><Frequency>10</Frequency></StageGain></Stage></Response>"#
            ))?,
            Err(
                ResponseCorrectionUnavailableReason::DigitalChainNotPassbandEquivalent {
                    rejection: crate::DigitalChainRejection::DeclaredDelayDisagrees { .. }
                }
            )
        ));

        // A real filter that is flat in band is admitted, and the measurement
        // is retained. Three symmetric taps: linear phase, one sample of group
        // delay, and about a percent of magnitude tilt across the band.
        let flat = design_for(&with_digital_stage(r#"<Stage number="3"><Coefficients><InputUnits><Name>COUNTS</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits><CfTransferFunctionType>DIGITAL</CfTransferFunctionType><Numerator>-0.01</Numerator><Numerator>1.02</Numerator><Numerator>-0.01</Numerator></Coefficients><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0.01</Delay><Correction>0.01</Correction></Decimation><StageGain><Value>1</Value><Frequency>10</Frequency></StageGain></Stage></Response>"#))?
            .map_err(|reason| format!("{reason:?}"))?;
        let profile = &flat.digital_chain;
        assert_eq!(
            profile.verdict,
            crate::DigitalChainVerdict::PassbandEquivalent
        );
        assert_eq!(profile.stages.len(), 1);
        assert_eq!(profile.passband_low_hz, 0.5);
        assert_eq!(profile.passband_high_hz, 20.0);
        assert_eq!(profile.anchor_frequency_hz, 10.0);
        assert!(
            profile.maximum_magnitude_deviation <= profile.tolerances.maximum_magnitude_deviation,
            "measured {} against {}",
            profile.maximum_magnitude_deviation,
            profile.tolerances.maximum_magnitude_deviation
        );
        assert!(profile.rms_magnitude_deviation <= profile.maximum_magnitude_deviation);
        // A symmetric three-tap filter delays by exactly one sample, and the
        // declaration says the same, so nothing is left over after the
        // datalogger's own correction.
        assert_close(profile.intrinsic_delay_seconds, 0.01, 1.0e-12);
        assert_close(profile.group_delay_variation_seconds, 0.0, 1.0e-12);
        assert_close(profile.residual_delay_seconds, 0.0, 1.0e-12);

        // The same stage with a filter that is *not* flat is refused, and the
        // refusal carries what was measured and what was allowed.
        let Err(ResponseCorrectionUnavailableReason::DigitalChainNotPassbandEquivalent {
            rejection:
                crate::DigitalChainRejection::MagnitudeDeviationExceeded {
                    maximum,
                    maximum_allowed,
                    ..
                },
        }) = design_for(&with_digital_stage(
            r#"<Stage number="3"><Coefficients><InputUnits><Name>COUNTS</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits><CfTransferFunctionType>DIGITAL</CfTransferFunctionType><Numerator>0.05</Numerator><Numerator>0.24</Numerator><Numerator>0.42</Numerator><Numerator>0.24</Numerator><Numerator>0.05</Numerator></Coefficients><StageGain><Value>1</Value><Frequency>10</Frequency></StageGain></Stage></Response>"#,
        ))?
        else {
            return Err("a filter that shapes the passband must be refused".into());
        };
        assert!(
            maximum > maximum_allowed,
            "the refusal should carry the measurement that caused it"
        );
        Ok(())
    }

    /// The sensor stage is modelled, so it must not also be digital.
    ///
    /// A decimation on the analogue stage would mean the continuous-time
    /// transfer function this correction removes is not what that stage does.
    #[test]
    fn a_decimating_sensor_stage_is_refused() -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let supported = supported_stationxml(&reference.configuration);
        let decimated = supported.replacen(
            "</PolesZeros><StageGain><Value>2</Value>",
            "</PolesZeros><Decimation><InputSampleRate>200</InputSampleRate><Factor>2</Factor>\
             <Offset>0</Offset><Delay>0</Delay><Correction>0</Correction></Decimation>\
             <StageGain><Value>2</Value>",
            1,
        );
        let snapshot = admitted_response(&decimated)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(test_config()?, 100.0, 10.0, response),
            Err(ResponseCorrectionUnavailableReason::DecimationUnsupported {
                stage_number: 1,
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn unsupported_response_families_and_unstable_metadata_are_explicit()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let supported = supported_stationxml(&reference.configuration);
        let config = test_config()?;

        let digital = supported.replace("LAPLACE (RADIANS/SECOND)", "DIGITAL (Z-TRANSFORM)");
        let snapshot = admitted_response(&digital)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 10.0, response),
            Err(ResponseCorrectionUnavailableReason::UnsupportedPoleZeroConvention { .. })
        ));

        let non_origin = supported.replacen(
            "<Real>0</Real><Imaginary>0</Imaginary>",
            "<Real>1</Real><Imaginary>0</Imaginary>",
            1,
        );
        let snapshot = admitted_response(&non_origin)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 10.0, response),
            Err(ResponseCorrectionUnavailableReason::NonOriginSensorZero { .. })
        ));

        let non_conjugate = supported.replacen(
            "<Imaginary>8.887</Imaginary>",
            "<Imaginary>9.887</Imaginary>",
            1,
        );
        let snapshot = admitted_response(&non_conjugate)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 10.0, response),
            Err(ResponseCorrectionUnavailableReason::NonConjugatePoleSet { .. })
        ));

        let decimated = supported.replacen(
            "</PolesZeros><StageGain><Value>2</Value>",
            "</PolesZeros><Decimation><InputSampleRate>200</InputSampleRate><Factor>2</Factor><Offset>0</Offset><Delay>0</Delay><Correction>0</Correction></Decimation><StageGain><Value>2</Value>",
            1,
        );
        let snapshot = admitted_response(&decimated)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 10.0, response),
            Err(ResponseCorrectionUnavailableReason::DecimationUnsupported { .. })
        ));

        let snapshot = admitted_response(&supported)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 50.0, response),
            Err(ResponseCorrectionUnavailableReason::SensitivityFrequencyAtOrAboveNyquist { .. })
        ));

        let missing_gain = supported.replace(
            "<StageGain><Value>2</Value><Frequency>10</Frequency></StageGain>",
            "",
        );
        let snapshot = admitted_response(&missing_gain)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 10.0, response),
            Err(ResponseCorrectionUnavailableReason::MissingStageGain { stage_number: 1 })
        ));

        let one_zero = supported.replace(
            "<Zero number=\"2\"><Real>0</Real><Imaginary>0</Imaginary></Zero>",
            "",
        );
        let snapshot = admitted_response(&one_zero)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 10.0, response),
            Err(
                ResponseCorrectionUnavailableReason::UnsupportedRootCardinality {
                    zero_count: 1,
                    pole_count: 2,
                    ..
                }
            )
        ));

        let unstable = supported.replacen("<Real>-8.884</Real>", "<Real>8.884</Real>", 1);
        let snapshot = admitted_response(&unstable)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 10.0, response),
            Err(ResponseCorrectionUnavailableReason::UnstableAnalogPole { .. })
        ));

        // Digital families are no longer refused by family. A coefficients or
        // FIR stage is measured across the passband and admitted if it is
        // equivalent to a pass-through there, which a single unity tap plainly
        // is; `a_digital_stage_is_admitted_by_measurement_and_refused_by_it`
        // holds both halves of that. What stays unsupported is a *second*
        // analogue stage that shapes the signal, because this correction
        // removes one and has nowhere to put another.
        let two_shaped = replace_stage(
            &supported,
            2,
            r#"<Stage number="2"><PolesZeros>
              <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
              <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
              <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency>
              <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
              <Pole number="0"><Real>-5</Real><Imaginary>0</Imaginary></Pole>
            </PolesZeros><StageGain><Value>1000</Value><Frequency>10</Frequency></StageGain></Stage>"#,
        );
        let snapshot = admitted_response(&two_shaped)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 10.0, response),
            Err(ResponseCorrectionUnavailableReason::MultipleShapedStages)
        ));

        let multiple_shaped = replace_stage(
            &supported,
            2,
            r#"<Stage number="2"><PolesZeros>
              <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
              <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
              <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>10</NormalizationFrequency>
              <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
              <Zero number="1"><Real>0</Real><Imaginary>0</Imaginary></Zero>
              <Pole number="2"><Real>-2</Real><Imaginary>-2</Imaginary></Pole>
              <Pole number="3"><Real>-2</Real><Imaginary>2</Imaginary></Pole>
            </PolesZeros><StageGain><Value>1000</Value><Frequency>10</Frequency></StageGain></Stage>"#,
        );
        let snapshot = admitted_response(&multiple_shaped)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(config, 100.0, 10.0, response),
            Err(ResponseCorrectionUnavailableReason::MultipleShapedStages)
        ));

        let nyquist_config = CausalPassbandConfig::new(0.5, 50.0, 100_000_000, 8, 512)?;
        let snapshot = admitted_response(&supported)?;
        let response = snapshot.catalog().epochs()[0]
            .instrument_response()
            .ok_or("missing response")?;
        assert!(matches!(
            CausalResponseCorrectionDesign::for_response(nyquist_config, 100.0, 10.0, response,),
            Err(ResponseCorrectionUnavailableReason::PassbandUnavailable(
                crate::PassbandUnavailableReason::LowPassAtOrAboveNyquist { .. }
            ))
        ));
        Ok(())
    }

    #[test]
    fn admitted_records_stream_with_visible_warmup_gap_reset_and_value_lineage()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let snapshot = admitted_response(&supported_stationxml(&reference.configuration))?;
        // Three complete windows. The reference corpus is a hundred and
        // twenty-eight samples -- one window and a bit under ADR-0034 -- and
        // it is used here as a realistic input signal, not as a locked
        // expectation: the values below are checked against `process_reference`
        // over the same input. So the signal is cycled to fill three seconds.
        // The locked SciPy comparison lives in the two tests that read the
        // corpus output directly, and those are untouched.
        let counts = |range: std::ops::Range<usize>| -> Vec<f64> {
            range
                .map(|index| reference.input[index % reference.input.len()] * 2_000.0)
                .collect()
        };
        let first = normalized_record_at(&snapshot, 3, 0, counts(0..100), 1)?;
        let second = normalized_record_at(&snapshot, 4, 0, counts(100..200), 2)?;
        // Second five is skipped, so the third window follows a whole missing
        // window. Sub-second gaps are no longer expressible: continuity is
        // measured between windows, and consecutive windows tile the grid
        // exactly, so the smallest gap there can be is one window.
        let after_gap = normalized_record_at(&snapshot, 6, 0, counts(200..300), 3)?;

        let mut assembler = assembler()?;
        let first_window = emit_one(&mut assembler, &first, 1)?;
        let second_window = emit_one(&mut assembler, &second, 2)?;
        let gap_window = emit_one(&mut assembler, &after_gap, 3)?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let first_health = health.assess_window(&first_window)?;
        let second_health = health.assess_window(&second_window)?;
        let gap_health = health.assess_window(&gap_window)?;

        let mut correction = CausalResponseCorrectionAnalyzer::new(test_config()?);
        let mut mismatched = first_health.clone();
        mismatched.component_window.component_count += 1;
        assert_eq!(
            correction.process_window(&first_window, &mismatched),
            Err(CausalResponseCorrectionError::WindowSummaryMismatch)
        );
        assert_eq!(correction.statistics().input_records, 0);
        assert_eq!(correction.statistics().tracked_streams, 0);

        let first_corrected = correction.process_window(&first_window, &first_health)?;
        let second_corrected = correction.process_window(&second_window, &second_health)?;
        let gap_corrected = correction.process_window(&gap_window, &gap_health)?;
        let first_channel = &first_corrected.channels()[0];
        let second_channel = &second_corrected.channels()[0];
        let gap_channel = &gap_corrected.channels()[0];
        assert_eq!(
            first_channel.summary().continuity,
            ResponseCorrectionContinuity::FirstObserved
        );
        assert_eq!(
            second_channel.summary().continuity,
            ResponseCorrectionContinuity::Continuous
        );
        assert!(matches!(
            gap_channel.summary().continuity,
            ResponseCorrectionContinuity::Reset { ref reasons }
                if reasons == &[ResponseCorrectionResetReason::Gap {
                    duration_nanos: 1_000_000_000,
                }]
        ));
        assert_eq!(
            first_channel
                .summary()
                .validity
                .as_ref()
                .ok_or("missing first validity")?
                .valid_from_sample_index,
            Some(10)
        );
        assert_eq!(
            second_channel
                .summary()
                .validity
                .as_ref()
                .ok_or("missing second validity")?
                .valid_from_sample_index,
            Some(0)
        );
        assert_eq!(
            gap_channel
                .summary()
                .validity
                .as_ref()
                .ok_or("missing gap validity")?
                .valid_from_sample_index,
            Some(10)
        );

        let first_values = physical_values(&first)?;
        let second_values = physical_values(&second)?;
        let gap_values = physical_values(&after_gap)?;
        let mut contiguous_input = first_values.to_vec();
        contiguous_input.extend_from_slice(second_values);
        let contiguous_expected = process_reference(
            &first_channel
                .corrected()
                .ok_or("missing first corrected values")?
                .basis()
                .design,
            &contiguous_input,
        );
        let mut contiguous_actual = first_channel
            .corrected()
            .ok_or("missing first corrected values")?
            .values()
            .to_vec();
        contiguous_actual.extend_from_slice(
            second_channel
                .corrected()
                .ok_or("missing second corrected values")?
                .values(),
        );
        for (actual, expected) in contiguous_actual.iter().zip(&contiguous_expected) {
            assert_close(*actual, *expected, 2.0e-12);
        }
        let gap_expected = process_reference(
            &gap_channel
                .corrected()
                .ok_or("missing gap corrected values")?
                .basis()
                .design,
            gap_values,
        );
        for (actual, expected) in gap_channel
            .corrected()
            .ok_or("missing gap corrected values")?
            .values()
            .iter()
            .zip(&gap_expected)
        {
            assert_close(*actual, *expected, 2.0e-12);
        }
        assert!(first_channel.summary().response_removed);
        assert!(first_channel.summary().passband_limited);
        assert!(!first_channel.summary().sample_values_displayed);
        assert!(first_corrected.summary().all_channels_response_removed);
        assert_eq!(first_corrected.summary().corrected_channels, 1);
        let basis = first_channel
            .corrected()
            .ok_or("missing corrected values")?
            .basis();
        assert!(basis.response_removed);
        assert!(basis.passband_limited);
        assert_eq!(
            basis.response_sha256,
            snapshot.catalog().epochs()[0]
                .response_sha256()
                .ok_or("missing response hash")?
        );
        assert_eq!(
            basis.retained_response_model_sha256,
            snapshot.catalog().epochs()[0]
                .instrument_response()
                .ok_or("missing response")?
                .retained_model_sha256()
        );
        let statistics = correction.statistics();
        assert_eq!(statistics.input_windows, 3);
        assert_eq!(statistics.input_records, 3);
        assert_eq!(statistics.corrected_records, 3);
        assert_eq!(statistics.unavailable_records, 0);
        assert_eq!(statistics.state_resets, 1);
        assert_eq!(statistics.corrected_samples, 300);
        Ok(())
    }

    #[test]
    fn sample_overload_is_atomic_and_counted_without_tracking_state() -> Result<(), Box<dyn Error>>
    {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let snapshot = admitted_response(&supported_stationxml(&reference.configuration))?;
        let counts = reference.input[..32]
            .iter()
            .map(|value| value * 2_000.0)
            .collect::<Vec<_>>();
        let record = normalized_record(&snapshot, 0, counts, 1)?;
        let mut assembler = assembler()?;
        let window = emit_one(&mut assembler, &record, 1)?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let health = health.assess_window(&window)?;
        let config = CausalPassbandConfig::new(0.5, 20.0, 100_000_000, 8, 16)?;
        let mut correction = CausalResponseCorrectionAnalyzer::new(config);
        assert_eq!(
            correction.process_window(&window, &health),
            Err(CausalResponseCorrectionError::SampleCapacityExceeded {
                actual: 32,
                maximum: 16,
            })
        );
        let statistics = correction.statistics();
        assert_eq!(statistics.overload_rejections, 1);
        assert_eq!(statistics.input_windows, 0);
        assert_eq!(statistics.input_records, 0);
        assert_eq!(statistics.tracked_streams, 0);
        Ok(())
    }

    #[test]
    fn sensitivity_only_metadata_resets_state_and_never_claims_correction()
    -> Result<(), Box<dyn Error>> {
        let reference: ReferenceCorpus = serde_json::from_str(SCIPY_REFERENCE)?;
        let complete = admitted_response(&supported_stationxml(&reference.configuration))?;
        let sensitivity_only =
            admitted_response(&sensitivity_only_stationxml(&reference.configuration))?;
        assert_eq!(
            sensitivity_only.catalog().epochs()[0].calibration_support(),
            &CalibrationSupport::SensitivityOnly
        );
        let first_counts = reference.input[..16]
            .iter()
            .map(|value| value * 2_000.0)
            .collect::<Vec<_>>();
        let second_counts = reference.input[16..32]
            .iter()
            .map(|value| value * 2_000.0)
            .collect::<Vec<_>>();
        let first = normalized_record(&complete, 0, first_counts, 1)?;
        let second = normalized_record(&sensitivity_only, 160_000_000, second_counts, 2)?;
        assert!(matches!(
            second.physical(),
            PhysicalSampleState::Available(_)
        ));
        let mut assembler = assembler()?;
        let first_window = emit_one(&mut assembler, &first, 1)?;
        let second_window = emit_one(&mut assembler, &second, 2)?;
        let mut health = WaveformHealthAnalyzer::new(crate::WaveformHealthConfig::default());
        let first_health = health.assess_window(&first_window)?;
        let second_health = health.assess_window(&second_window)?;
        let mut correction = CausalResponseCorrectionAnalyzer::new(test_config()?);
        let first_corrected = correction.process_window(&first_window, &first_health)?;
        assert!(first_corrected.channels()[0].corrected().is_some());
        let unavailable = correction.process_window(&second_window, &second_health)?;
        let channel = &unavailable.channels()[0];
        assert!(channel.corrected().is_none());
        assert!(matches!(
            channel.summary().availability,
            CausalResponseCorrectionAvailability::Unavailable {
                reason: ResponseCorrectionUnavailableReason::CalibrationNotComplete {
                    observed: CalibrationSupport::SensitivityOnly,
                }
            }
        ));
        assert!(!channel.summary().response_removed);
        assert!(channel.summary().scalar_sensitivity_values_retained);
        assert!(!channel.summary().corrected_values_retained);
        assert_eq!(channel.summary().output_sample_count, 0);
        assert!(!unavailable.summary().all_channels_response_removed);
        assert!(unavailable.summary().scalar_sensitivity_values_retained);
        let statistics = correction.statistics();
        assert_eq!(statistics.corrected_records, 1);
        assert_eq!(statistics.unavailable_records, 1);
        assert_eq!(statistics.state_resets, 1);
        assert_eq!(statistics.tracked_streams, 0);
        Ok(())
    }

    #[test]
    fn real_and_conjugate_poles_are_accepted_but_unstable_or_unpaired_are_not() {
        assert!(
            validate_analog_poles(
                1,
                [
                    ResponseRoot {
                        real: -2.0,
                        imaginary: 0.0
                    },
                    ResponseRoot {
                        real: -3.0,
                        imaginary: 0.0
                    },
                ],
            )
            .is_ok()
        );
        assert!(
            validate_analog_poles(
                1,
                [
                    ResponseRoot {
                        real: -2.0,
                        imaginary: -3.0
                    },
                    ResponseRoot {
                        real: -2.0,
                        imaginary: 3.0
                    },
                ],
            )
            .is_ok()
        );
        assert!(matches!(
            validate_analog_poles(
                1,
                [
                    ResponseRoot {
                        real: 0.1,
                        imaginary: 0.0
                    },
                    ResponseRoot {
                        real: -2.0,
                        imaginary: 0.0
                    },
                ],
            ),
            Err(ResponseCorrectionUnavailableReason::UnstableAnalogPole { .. })
        ));
        assert!(matches!(
            validate_analog_poles(
                1,
                [
                    ResponseRoot {
                        real: -2.0,
                        imaginary: -3.0
                    },
                    ResponseRoot {
                        real: -2.0,
                        imaginary: 4.0
                    },
                ],
            ),
            Err(ResponseCorrectionUnavailableReason::NonConjugatePoleSet { .. })
        ));
    }

    #[test]
    fn bilinear_root_maps_stable_analog_poles_inside_unit_circle() {
        let mapped = bilinear_root(
            ResponseRoot {
                real: -8.884,
                imaginary: 8.887,
            },
            100.0,
        )
        .expect("finite mapped root");
        assert!(mapped.magnitude() < 1.0);
    }

    #[test]
    fn warmup_validity_is_strictly_post_warmup() {
        assert_eq!(valid_from_sample_index(10, 0, 10), None);
        assert_eq!(valid_from_sample_index(10, 0, 11), Some(10));
        assert_eq!(valid_from_sample_index(10, 10, 1), Some(0));
    }
}
