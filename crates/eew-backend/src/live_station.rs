//! Development station processing at the actual receipt-clock boundary.
//!
//! Uses the historical consumer's explicit /5 configuration and the same
//! scientific kernels, with component deadlines rather than an archive
//! watermark. This is an unselected development consumer, not a live source,
//! alert producer, or qualification of another region/instrument.

use std::{num::NonZeroU64, sync::Arc};

use eew_core::{
    AssembledComponentWindowSummary, CanonicalOrientationValidity, Clock, ComponentGroupKey,
    DetectorInputFrame, DetectorInputFrameSummary, DetectorInputPipeline, DisplacementStartup,
    NormalizedWaveformRecord,
};
use eew_detect::{baer_kradolfer, recursive_sta_lta};
use eew_protocol::{ProducerIdentity, ProductEnvelope, ProtocolTimestamp, Revision, Sha256Hex};
use eew_station::{
    FrameOutcome, FrameResetReason, StationError, StationFrameDiagnostics, StationProcessor,
    StationProcessorStatistics,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

type StationProcessorFor<D> = StationProcessor<D, fn(f64) -> Result<D, StationError>>;

pub use eew_detect::refine::WindowPosition as RefinementWindowPosition;
pub use eew_station::StationProcessorConfig;

pub mod count_window;
pub mod displacement;
pub mod display_ratio;
pub mod monitor;
pub mod motion;
pub mod nowcast;
pub mod vertical_counts;
pub mod vertical_motion;
pub mod view;

#[cfg(test)]
mod retirement_natural;

pub fn native_operation(product: &ProductEnvelope) -> eew_protocol::Operation {
    if product.lifecycle == eew_protocol::Lifecycle::Expired {
        eew_protocol::Operation::Expire
    } else if product.lifecycle == eew_protocol::Lifecycle::Cancelled {
        eew_protocol::Operation::Cancel
    } else {
        eew_protocol::Operation::Upsert
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub configuration_sha256: String,
    pub records_consumed: u64,
    pub frames_consumed: u64,
    pub frames_available: u64,
    pub candidates: u64,
    pub picks: u64,
    pub continuity_resets: u64,
    pub failure: Option<String>,
    pub warning_capability: bool,
}

/// The existing frame and native station observations for one completed call.
#[derive(Serialize)]
pub struct StationFrameObservation {
    pub components: AssembledComponentWindowSummary,
    pub detector_input: DetectorInputFrameSummary,
    pub canonical_validity: Option<CanonicalOrientationValidity>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub physical_stages: Option<PhysicalStageObservation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub displacement: Option<displacement::Observation>,
    pub valid_samples_offered: u64,
    pub station_frame_diagnostics: StationFrameDiagnostics,
    pub resets: Vec<FrameResetReason>,
}

/// Observations at the actual physical processing boundaries for a declared triplet.
#[derive(Serialize)]
pub struct PhysicalStageObservation {
    pub channels: Vec<PhysicalChannelStage>,
    pub response_corrected_channels: usize,
    pub response_valid_channels: usize,
    pub resampled_channels: usize,
    pub resampled_valid_channels: usize,
    pub orientation: eew_core::CanonicalOrientationAvailability,
    pub canonical_zne_f64_le_sha256: Option<String>,
}

#[derive(Serialize)]
pub struct PhysicalChannelStage {
    pub canonical_source: String,
    pub detection_recommendation: eew_core::HealthUseRecommendation,
    pub correction: eew_core::CausalResponseCorrectionAvailability,
    pub resampling: Option<eew_core::CausalResamplingAvailability>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regularized_response: Option<RegularizedResponseObservation>,
}

#[derive(Serialize)]
pub struct RegularizedResponseObservation {
    pub correction_identity: &'static str,
    pub input_scalar_physical_value_sha256: Option<eew_domain::ContentHash>,
    pub output_response_corrected_value_sha256: Option<eew_domain::ContentHash>,
    pub validity: Option<eew_core::ResponseCorrectionValidity>,
}

impl PhysicalStageObservation {
    fn from_frame(frame: &DetectorInputFrame) -> Self {
        let response = frame.response_correction().summary();
        let resampling = frame.resampling().summary();
        let digest = frame.canonical().map(|canonical| {
            let mut hash = Sha256::new();
            for sample in canonical.values() {
                for axis in [sample.z_up, sample.north, sample.east] {
                    hash.update(axis.to_bits().to_le_bytes());
                }
            }
            format!("{:x}", hash.finalize())
        });
        Self {
            channels: response
                .channels
                .iter()
                .map(|channel| PhysicalChannelStage {
                    canonical_source: channel.canonical_source.clone(),
                    detection_recommendation: channel.detection_recommendation,
                    correction: channel.availability.clone(),
                    regularized_response: (channel.correction_identity
                        == eew_core::ResponseCorrectionProfile::NyquistRegularizedV6.identity())
                    .then(|| RegularizedResponseObservation {
                        correction_identity: channel.correction_identity,
                        input_scalar_physical_value_sha256: channel
                            .input_scalar_physical_value_sha256,
                        output_response_corrected_value_sha256: channel
                            .output_response_corrected_value_sha256,
                        validity: channel.validity.clone(),
                    }),
                    resampling: resampling
                        .channels
                        .iter()
                        .find(|r| r.canonical_source == channel.canonical_source)
                        .map(|r| r.availability.clone()),
                })
                .collect(),
            response_corrected_channels: response.corrected_channels,
            response_valid_channels: response.channels_with_valid_samples,
            resampled_channels: resampling.available_channels,
            resampled_valid_channels: resampling.channels_with_valid_samples,
            orientation: frame.orientation().summary().availability.clone(),
            canonical_zne_f64_le_sha256: digest,
        }
    }
}

/// Explicit recorded-station response generation. The default matches the
/// compensated-anchor development processor.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedTripletResponse {
    #[default]
    CompensatedAnchorV5,
    NyquistRegularizedV6,
    /// Compensated anchors with the registered seven-to-fifty-sample delay search.
    CompensatedDelaySearchV7,
}

impl RecordedTripletResponse {
    fn profile(self) -> eew_core::ResponseCorrectionProfile {
        match self {
            Self::CompensatedAnchorV5 => eew_core::ResponseCorrectionProfile::CompensatedAnchorV5,
            Self::NyquistRegularizedV6 => eew_core::ResponseCorrectionProfile::NyquistRegularizedV6,
            Self::CompensatedDelaySearchV7 => {
                eew_core::ResponseCorrectionProfile::CompensatedDelaySearchV7
            }
        }
    }
}

/// Unselected methods available to an explicitly declared development triplet.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TripletDetector {
    #[default]
    RecursiveStaLta,
    BaerKradolfer,
}

enum Processor {
    RecursiveStaLta(StationProcessorFor<recursive_sta_lta::Detector>),
    BaerKradolfer(StationProcessorFor<baer_kradolfer::Detector>),
}

impl Processor {
    fn new(
        detector: TripletDetector,
        config: StationProcessorConfig,
    ) -> Result<Self, crate::BackendError> {
        match detector {
            TripletDetector::RecursiveStaLta => StationProcessor::new(
                config,
                crate::detection::build_detector
                    as fn(f64) -> Result<recursive_sta_lta::Detector, StationError>,
            )
            .map(Self::RecursiveStaLta),
            TripletDetector::BaerKradolfer => StationProcessor::new(
                config,
                build_baer_detector as fn(f64) -> Result<baer_kradolfer::Detector, StationError>,
            )
            .map(Self::BaerKradolfer),
        }
        .map_err(|error| failed(error.to_string()))
    }

    fn fresh(&self) -> Result<Self, crate::BackendError> {
        match self {
            Self::RecursiveStaLta(processor) => processor.fresh().map(Self::RecursiveStaLta),
            Self::BaerKradolfer(processor) => processor.fresh().map(Self::BaerKradolfer),
        }
        .map_err(|error| failed(error.to_string()))
    }

    fn statistics(&self) -> StationProcessorStatistics {
        match self {
            Self::RecursiveStaLta(processor) => processor.statistics(),
            Self::BaerKradolfer(processor) => processor.statistics(),
        }
    }

    fn retire_group(&mut self, group: &ComponentGroupKey) -> Option<usize> {
        match self {
            Self::RecursiveStaLta(processor) => processor.retire_group(group),
            Self::BaerKradolfer(processor) => processor.retire_group(group),
        }
    }

    fn observe(
        &mut self,
        frame: &DetectorInputFrame,
        clock: &dyn Clock,
        diagnostics: bool,
    ) -> Result<FrameOutcome, StationError> {
        match (self, diagnostics) {
            (Self::RecursiveStaLta(processor), false) => processor.observe(frame, clock),
            (Self::RecursiveStaLta(processor), true) => {
                processor.observe_with_diagnostics(frame, clock)
            }
            (Self::BaerKradolfer(processor), false) => processor.observe(frame, clock),
            (Self::BaerKradolfer(processor), true) => {
                processor.observe_with_diagnostics(frame, clock)
            }
        }
    }
}

/// A hard failure stops processing until explicit continuity invalidation.
/// No failed frame is skipped while preserving downstream state.
pub struct DevelopmentStationProcessor {
    pipeline: DetectorInputPipeline,
    processor: Processor,
    producer: ProducerIdentity,
    summary: Summary,
    motion: Option<motion::Publisher>,
    nowcast: Option<nowcast::Publisher>,
    source: Option<crate::source::live::Publisher>,
    working_retirement: bool,
    declared_triplet: bool,
    last_input_observation: Option<(eew_core::ClockReading, eew_core::ComponentInputObservation)>,
    frame_observations: Option<Vec<StationFrameObservation>>,
    displacement: Option<displacement::Observer>,
}

impl DevelopmentStationProcessor {
    pub fn new(producer: ProducerIdentity) -> Result<Self, crate::BackendError> {
        Self::new_profile(
            producer,
            false,
            None,
            TripletDetector::default(),
            StationProcessorConfig::unselected(),
        )
    }

    pub fn new_with_working_retirement(
        producer: ProducerIdentity,
    ) -> Result<Self, crate::BackendError> {
        Self::new_profile(
            producer,
            true,
            None,
            TripletDetector::default(),
            StationProcessorConfig::unselected(),
        )
    }

    /// Uses the normal working physical pipeline with an explicit recorded triplet.
    pub fn new_with_declared_triplet(
        producer: ProducerIdentity,
        triplet: eew_core::DeclaredComponentTriplet,
        release: eew_core::TripletRelease,
        maximum_wait_nanos: u64,
    ) -> Result<Self, crate::BackendError> {
        Self::new_with_triplet_response(
            producer,
            triplet,
            release,
            maximum_wait_nanos,
            RecordedTripletResponse::default(),
        )
    }

    pub fn new_with_triplet_response(
        producer: ProducerIdentity,
        triplet: eew_core::DeclaredComponentTriplet,
        release: eew_core::TripletRelease,
        maximum_wait_nanos: u64,
        response: RecordedTripletResponse,
    ) -> Result<Self, crate::BackendError> {
        Self::new_with_triplet_detector(
            producer,
            triplet,
            release,
            maximum_wait_nanos,
            response,
            TripletDetector::default(),
        )
    }

    /// Selects a fixed unselected detector on the declared physical input.
    pub fn new_with_triplet_detector(
        producer: ProducerIdentity,
        triplet: eew_core::DeclaredComponentTriplet,
        release: eew_core::TripletRelease,
        maximum_wait_nanos: u64,
        response: RecordedTripletResponse,
        detector: TripletDetector,
    ) -> Result<Self, crate::BackendError> {
        Self::new_with_triplet_phase_history(
            producer,
            triplet,
            release,
            maximum_wait_nanos,
            response,
            detector,
            None,
        )
    }

    /// Selects a detector and explicit arrival-history limit for a physical triplet.
    pub fn new_with_triplet_phase_history(
        producer: ProducerIdentity,
        triplet: eew_core::DeclaredComponentTriplet,
        release: eew_core::TripletRelease,
        maximum_wait_nanos: u64,
        response: RecordedTripletResponse,
        detector: TripletDetector,
        phase_history_window_nanos: Option<NonZeroU64>,
    ) -> Result<Self, crate::BackendError> {
        let mut config = StationProcessorConfig::unselected();
        config.phase_history_window_nanos = phase_history_window_nanos;
        Self::new_with_triplet_processing(
            producer,
            triplet,
            release,
            maximum_wait_nanos,
            response,
            detector,
            config,
        )
    }

    /// Uses the caller's declared station settings on the physical triplet.
    pub fn new_with_triplet_processing(
        producer: ProducerIdentity,
        triplet: eew_core::DeclaredComponentTriplet,
        release: eew_core::TripletRelease,
        maximum_wait_nanos: u64,
        response: RecordedTripletResponse,
        detector: TripletDetector,
        station_config: StationProcessorConfig,
    ) -> Result<Self, crate::BackendError> {
        Self::new_profile(
            producer,
            true,
            Some((triplet, release, maximum_wait_nanos, response)),
            detector,
            station_config,
        )
    }

    fn new_profile(
        mut producer: ProducerIdentity,
        working_retirement: bool,
        selection: Option<(
            eew_core::DeclaredComponentTriplet,
            eew_core::TripletRelease,
            u64,
            RecordedTripletResponse,
        )>,
        detector: TripletDetector,
        station_config: StationProcessorConfig,
    ) -> Result<Self, crate::BackendError> {
        let declared_triplet = selection.is_some();
        let mut config = development_input_config()?;
        let mut policy = eew_core::ComponentReleasePolicy::Deadline;
        let mut pipeline = None;
        let bytes = if let Some((triplet, release, wait, response)) = selection {
            config = config.with_response_correction_profile(response.profile());
            let extended = wait > eew_core::MAX_COMPONENT_REORDER_WINDOW_NANOS
                && release != eew_core::TripletRelease::Deadline;
            if extended {
                pipeline = Some(
                    DetectorInputPipeline::with_declared_triplet_wait(
                        config,
                        triplet.clone(),
                        release,
                        wait,
                    )
                    .map_err(|error| failed(error.to_string()))?,
                );
            } else {
                let assembly = config
                    .component_assembly()
                    .with_reorder_window_nanos(wait)
                    .map_err(|error| failed(error.to_string()))?;
                config = config.with_component_assembly(assembly);
            }
            policy = eew_core::ComponentReleasePolicy::DeclaredTriplet { triplet, release };
            declared_configuration(
                config,
                &policy,
                extended.then_some(wait),
                detector,
                &station_config,
            )
        } else if working_retirement {
            serde_json::to_vec(&(
                "eew-backend/development-station-working-state/1",
                config,
                "component_release_policy:deadline",
                "retire_superseded_metadata_and_preserve_closed_progress_v1",
                &station_config,
                eew_detect::recursive_sta_lta::Config::unselected(),
            ))
        } else {
            serde_json::to_vec(&(
                "eew-backend/development-station-deadline/1",
                config,
                "component_release_policy:deadline",
                &station_config,
                eew_detect::recursive_sta_lta::Config::unselected(),
            ))
        }
        .map_err(|error| failed(error.to_string()))?;
        let digest = format!("{:x}", Sha256::digest(bytes));
        producer.configuration_sha256 =
            Sha256Hex::parse(&digest).map_err(|error| failed(error.to_string()))?;
        Ok(Self {
            pipeline: pipeline
                .unwrap_or_else(|| DetectorInputPipeline::with_release_policy(config, policy)),
            processor: Processor::new(detector, station_config)?,
            producer,
            motion: None,
            nowcast: None,
            source: None,
            working_retirement,
            declared_triplet,
            last_input_observation: None,
            frame_observations: None,
            displacement: None,
            summary: Summary {
                configuration_sha256: digest,
                records_consumed: 0,
                frames_consumed: 0,
                frames_available: 0,
                candidates: 0,
                picks: 0,
                continuity_resets: 0,
                failure: None,
                warning_capability: false,
            },
        })
    }

    pub fn enable_motion(
        &mut self,
        authority: &str,
        start: eew_domain::UtcTimestamp,
    ) -> Result<(), crate::BackendError> {
        if self.motion.is_some() || self.summary.records_consumed != 0 {
            return Err(failed(
                "motion requires a fresh station processor".to_owned(),
            ));
        }
        self.motion = Some(motion::Publisher::new(
            &self.producer,
            &self.summary.configuration_sha256,
            authority,
            start,
            self.working_retirement,
            self.pipeline.config().response_correction_profile(),
        )?);
        Ok(())
    }

    pub fn motion_summary(&self) -> Option<&motion::Summary> {
        self.motion.as_ref().map(|m| &m.summary)
    }

    /// Selects the existing Wood–Anderson kernel on this station's declared response.
    pub fn enable_local_magnitude_waveforms(&mut self) -> Result<(), crate::BackendError> {
        self.motion
            .as_mut()
            .ok_or_else(|| failed("local magnitude requires station motion".to_owned()))?
            .enable_local_magnitude()
    }

    /// Returns only windows produced by the current in-process station batch.
    pub fn take_local_magnitude_waveforms(
        &mut self,
    ) -> Result<Vec<crate::station_motion::MagnitudeWaveformWindow>, String> {
        self.motion
            .as_mut()
            .map_or_else(|| Ok(Vec::new()), motion::Publisher::take_magnitude_windows)
    }

    pub fn enable_direct_nowcast(&mut self, bytes: &[u8]) -> Result<(), crate::BackendError> {
        if self.working_retirement {
            return Err(failed(
                "working-state direct nowcast requires a retirement consumer".to_owned(),
            ));
        }
        if self.nowcast.is_some() || self.summary.records_consumed != 0 {
            return Err(failed(
                "direct nowcast requires a fresh station processor".to_owned(),
            ));
        }
        let motion = self
            .motion
            .as_ref()
            .ok_or_else(|| failed("direct nowcast requires independent motion".to_owned()))?;
        let (authority, start) = motion.authority();
        self.nowcast = Some(nowcast::Publisher::new(
            &self.producer,
            bytes,
            authority,
            start,
            &motion.summary.configuration_sha256,
        )?);
        Ok(())
    }

    pub fn nowcast_summary(&self) -> Option<&nowcast::Summary> {
        self.nowcast.as_ref().map(|n| &n.summary)
    }
    pub fn nowcast_configuration(&self) -> Option<&[u8]> {
        self.nowcast.as_ref().map(|n| n.original_config())
    }

    pub fn summary(&self) -> &Summary {
        &self.summary
    }

    #[must_use]
    pub const fn configured_response_profile(&self) -> eew_core::ResponseCorrectionProfile {
        self.pipeline.config().response_correction_profile()
    }

    pub fn prepare_response(
        &mut self,
        epoch: &eew_ingest::AdmittedChannelEpoch,
    ) -> Result<eew_core::ResponseDesignPreparation, crate::BackendError> {
        self.pipeline
            .prepare_response(epoch)
            .map_err(|error| failed(error.to_string()))
    }

    pub fn prepare_response_with_cache(
        &mut self,
        epoch: &eew_ingest::AdmittedChannelEpoch,
        cache: &mut eew_core::ResponsePreparationCache,
    ) -> Result<eew_core::ResponseDesignPreparation, crate::BackendError> {
        self.pipeline
            .prepare_response_with_cache(epoch, cache)
            .map_err(|error| failed(error.to_string()))
    }

    pub fn enable_source(
        &mut self,
        bytes: &[u8],
        authority: &str,
        start: eew_domain::UtcTimestamp,
    ) -> Result<(), crate::BackendError> {
        if self.working_retirement {
            return Err(failed(
                "native working-state profile has no source retirement consumer".to_owned(),
            ));
        }
        if self.source.is_some() || self.summary.records_consumed != 0 {
            return Err(failed(
                "source requires a fresh station processor".to_owned(),
            ));
        }
        self.source = Some(crate::source::live::Publisher::new(
            &self.producer,
            bytes,
            authority,
            start,
        )?);
        Ok(())
    }
    pub fn source_summary(&self) -> Option<&crate::source::live::Summary> {
        self.source.as_ref().map(|source| &source.summary)
    }
    pub fn source_configuration(&self) -> Option<&[u8]> {
        self.source.as_ref().map(|source| source.original_config())
    }

    pub fn enable_frame_observations(&mut self) {
        self.frame_observations.get_or_insert_default();
    }

    /// Enables the experimental native-rate diagnostic for a declared physical triplet.
    pub fn enable_displacement_observations(&mut self) -> Result<(), crate::BackendError> {
        self.enable_displacement_observations_with_startup(DisplacementStartup::Fixed)
    }

    /// Selects a response startup policy for the experimental displacement diagnostic.
    pub fn enable_displacement_observations_with_startup(
        &mut self,
        startup: DisplacementStartup,
    ) -> Result<(), crate::BackendError> {
        if self.declared_triplet {
            self.displacement = Some(
                displacement::Observer::new(self.pipeline.config(), startup)
                    .map_err(|error| failed(error.to_string()))?,
            );
        }
        Ok(())
    }

    /// Enables displacement diagnostics without designing responses in station intake.
    pub fn enable_prepared_displacement_observations(
        &mut self,
        startup: DisplacementStartup,
    ) -> Result<(), crate::BackendError> {
        self.enable_displacement_observations_with_startup(startup)?;
        if let Some(displacement) = &mut self.displacement {
            displacement.require_prepared_responses();
        }
        Ok(())
    }

    /// Prepares the optional displacement diagnostic for an exact admitted epoch.
    pub fn prepare_displacement_response(
        &mut self,
        epoch: &eew_ingest::AdmittedChannelEpoch,
    ) -> Result<Option<eew_core::ResponseDesignPreparation>, crate::BackendError> {
        self.displacement
            .as_mut()
            .map(|displacement| displacement.prepare_response(epoch, None))
            .transpose()
            .map_err(|error| failed(error.to_string()))
    }

    /// Shares the design calculation during bounded preparation.
    pub fn prepare_displacement_response_with_cache(
        &mut self,
        epoch: &eew_ingest::AdmittedChannelEpoch,
        cache: &mut eew_core::ResponsePreparationCache,
    ) -> Result<Option<eew_core::ResponseDesignPreparation>, crate::BackendError> {
        self.displacement
            .as_mut()
            .map(|displacement| displacement.prepare_response(epoch, Some(cache)))
            .transpose()
            .map_err(|error| failed(error.to_string()))
    }

    /// Takes observations from the most recent completed frame batch.
    pub fn take_frame_observations(&mut self) -> Vec<StationFrameObservation> {
        self.frame_observations
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    pub fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.clear_frame_observations();
        self.last_input_observation = None;
        self.ensure_running()?;
        let mut withdrawals = Vec::new();
        if let Some(source) = self.source.as_mut() {
            let result = source.register(record, clock);
            withdrawals = self.source_result(result.map(|()| Vec::new()), clock)?;
        }
        if let Some(motion) = self.motion.as_mut() {
            let result = motion.register(record);
            self.admit(result)?;
        }
        let result = self.pipeline.ingest(record, clock);
        let admitted = self.admit(result)?;
        if self.working_retirement {
            self.last_input_observation = Some((
                admitted.assembly_started_at(),
                admitted.observation().clone(),
            ));
        }
        let frames = admitted.into_frames();
        self.summary.records_consumed = self.summary.records_consumed.saturating_add(1);
        let mut products = self.observe(frames, clock)?;
        if withdrawals.is_empty() {
            return Ok(products);
        }
        withdrawals.append(&mut products);
        Ok(withdrawals)
    }

    pub fn advance(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.advance_measured(clock).map(|(_, products)| products)
    }

    /// Preserve the actual assembler reading alongside this operation's published products.
    pub fn advance_measured(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<(eew_core::ClockReading, Vec<ProductEnvelope>), crate::BackendError> {
        self.clear_frame_observations();
        self.ensure_running()?;
        let result = self.pipeline.advance_measured(clock);
        let (started, frames) = self.admit(result)?;
        Ok((started, self.observe(frames, clock)?))
    }

    pub fn finish(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.finish_measured(clock).map(|(_, products)| products)
    }

    /// Preserve the actual assembler reading alongside this operation's published products.
    pub fn finish_measured(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<(eew_core::ClockReading, Vec<ProductEnvelope>), crate::BackendError> {
        self.clear_frame_observations();
        self.ensure_running()?;
        let result = self.pipeline.finish_measured(clock);
        let (started, frames) = self.admit(result)?;
        let mut products = self.observe(frames, clock)?;
        self.expire_motion(clock, true, &mut products)?;
        self.project_direct_nowcast(&mut products, clock)?;
        if let Some(source) = self.source.as_mut() {
            source.invalidate();
            let result = source.update(&[], clock);
            products.extend(self.source_result(result, clock)?);
        }
        Ok((started, products))
    }

    /// Discards pending component and detector/refinement state together.
    /// Original returned products remain immutable caller-owned records.
    pub fn invalidate(&mut self) -> Result<(), crate::BackendError> {
        self.clear_frame_observations();
        if self.working_retirement {
            self.invalidate_preserving_closed_progress()?;
            return Ok(());
        }
        self.pipeline = DetectorInputPipeline::new(development_input_config()?);
        self.processor = self.processor.fresh()?;
        if let Some(displacement) = &mut self.displacement {
            displacement.reset();
        }
        if let Some(motion) = self.motion.as_mut() {
            motion.invalidate()?;
        }
        if let Some(nowcast) = self.nowcast.as_mut() {
            nowcast.invalidate();
        }
        if let Some(source) = self.source.as_mut() {
            source.invalidate();
        }
        self.summary.failure = None;
        self.summary.continuity_resets = self.summary.continuity_resets.saturating_add(1);
        Ok(())
    }

    /// Retire native-only metadata. A motion consumer must collect its terminal
    /// products using the clocked retirement boundary.
    pub fn retire_superseded_metadata(
        &mut self,
        current: &eew_core::ComponentGroupKey,
    ) -> Result<Vec<(eew_core::ComponentGroupRetirement, usize)>, crate::BackendError> {
        if self.motion.is_some() {
            return Err(failed(
                "motion metadata retirement requires its publication clock".to_owned(),
            ));
        }
        self.retire_native_metadata(current)
    }

    /// Retain the final revision of every retiring motion episode in the
    /// caller's ordered batch. Other stations and current epochs keep history.
    pub fn retire_superseded_metadata_at(
        &mut self,
        current: &eew_core::ComponentGroupKey,
        clock: &dyn Clock,
        products: &mut Vec<ProductEnvelope>,
    ) -> Result<Vec<(eew_core::ComponentGroupRetirement, usize)>, crate::BackendError> {
        let retired = self.retire_native_metadata(current)?;
        if !retired.is_empty()
            && let Some(motion) = self.motion.as_mut().filter(|m| m.summary.failure.is_none())
        {
            let now = clock.now()?;
            let result = retired
                .iter()
                .filter_map(|(old, _)| motion.retire_metadata(&old.group, now).transpose())
                .collect();
            self.collect_motion(result, products)?;
        }
        Ok(retired)
    }

    fn retire_native_metadata(
        &mut self,
        current: &eew_core::ComponentGroupKey,
    ) -> Result<Vec<(eew_core::ComponentGroupRetirement, usize)>, crate::BackendError> {
        if !self.working_retirement || self.nowcast.is_some() || self.source.is_some() {
            return Err(failed(
                "metadata retirement requires a supported working-state processor".to_owned(),
            ));
        }
        self.ensure_running()?;
        let result = self.pipeline.retire_superseded_metadata(current);
        let retired = self.admit(result)?;
        Ok(retired
            .into_iter()
            .map(|old| {
                let discarded = self.processor.retire_group(&old.group).unwrap_or(0);
                (old, discarded)
            })
            .collect())
    }

    pub fn invalidate_preserving_closed_progress(&mut self) -> Result<usize, crate::BackendError> {
        self.clear_frame_observations();
        if !self.working_retirement {
            return Err(failed(
                "native progress-preserving reset requires its explicit working-state profile"
                    .to_owned(),
            ));
        }
        if self.nowcast.is_some()
            || self.source.is_some()
            || self
                .motion
                .as_ref()
                .is_some_and(motion::Publisher::has_active)
        {
            return Err(failed(
                "working-state reset requires prior track withdrawal".to_owned(),
            ));
        }
        self.clear_withdrawn_working_motion()?;
        let result = self.pipeline.reset_preserving_closed_progress();
        let discarded = self.admit(result)?;
        self.processor = self.processor.fresh()?;
        if let Some(displacement) = &mut self.displacement {
            displacement.reset();
        }
        if let Some(motion) = self.motion.as_mut() {
            motion.summary.failure = None;
        }
        self.last_input_observation = None;
        self.summary.failure = None;
        self.summary.continuity_resets = self.summary.continuity_resets.saturating_add(1);
        Ok(discarded)
    }

    /// The regional consumer has withdrawn its last successfully admitted cut.
    /// Discard unpublished revisions and conversion history after the same loss.
    pub fn clear_withdrawn_working_motion(&mut self) -> Result<(), crate::BackendError> {
        if !self.working_retirement {
            return Err(failed(
                "motion cut withdrawal requires working retirement".to_owned(),
            ));
        }
        if let Some(motion) = self.motion.as_mut() {
            motion.clear_working_after_withdrawal()?;
        }
        Ok(())
    }

    pub fn closed_progress(
        &self,
    ) -> Result<Vec<eew_core::ComponentGroupRetirement>, crate::BackendError> {
        self.pipeline
            .closed_progress()
            .map_err(|error| failed(error.to_string()))
    }

    /// A durable regional consumer may initialize only a fresh native working
    /// processor. This does not restore motion/source tracks or old clocks.
    pub fn restore_closed_progress(
        &mut self,
        progress: &[eew_core::ComponentGroupRetirement],
    ) -> Result<(), crate::BackendError> {
        if !self.working_retirement
            || self.summary.records_consumed != 0
            || self.motion.is_some()
            || self.nowcast.is_some()
            || self.source.is_some()
        {
            return Err(failed(
                "closed progress requires a fresh native working-state processor".to_owned(),
            ));
        }
        self.ensure_running()?;
        self.pipeline
            .restore_closed_progress(progress)
            .map_err(|error| failed(error.to_string()))
    }

    /// Rebinds a cleanly finalized working station processor for a contiguous
    /// in-process rolling successor run. Retains warmed response-correction,
    /// passband, displacement, motion, and detector state while resetting
    /// per-run summary counters and motion authority.
    pub fn rebind_for_warm_successor(
        &mut self,
        motion_authority: Option<&str>,
        start: eew_domain::UtcTimestamp,
    ) -> Result<(), crate::BackendError> {
        if !self.working_retirement
            || self.summary.failure.is_some()
            || self.pipeline.statistics().poisoned
            || self.nowcast.is_some()
            || self.source.is_some()
            || self.motion.is_some() != motion_authority.is_some()
        {
            return Err(failed(
                "warm station handover requires a healthy finalized working processor".to_owned(),
            ));
        }
        if let (Some(motion), Some(authority)) = (self.motion.as_mut(), motion_authority) {
            motion.rebind_for_warm_successor(authority, start)?;
        }
        let configuration_sha256 = self.summary.configuration_sha256.clone();
        self.summary = Summary {
            configuration_sha256,
            records_consumed: 0,
            frames_consumed: 0,
            frames_available: 0,
            candidates: 0,
            picks: 0,
            continuity_resets: 0,
            failure: None,
            warning_capability: false,
        };
        if let Some(observations) = self.frame_observations.as_mut() {
            observations.clear();
        }
        self.last_input_observation = None;
        Ok(())
    }

    pub fn working_state_statistics(&self) -> (u64, usize, usize, usize) {
        let (retired, watermarks) = self.pipeline.retirement_statistics();
        (
            retired,
            watermarks,
            self.pipeline.statistics().component_assembly.tracked_groups,
            self.processor.statistics().tracked_stations,
        )
    }

    pub fn last_input_observation(&self) -> Option<&eew_core::ComponentInputObservation> {
        self.last_input_observation
            .as_ref()
            .map(|(_, observation)| observation)
    }

    /// Exact admission clock for the most recent observed working-station input.
    pub fn diagnostic_assembly_clock(&self) -> Option<eew_core::ClockReading> {
        self.frame_observations.as_ref()?;
        self.working_input_clock()
    }

    /// The original processing clock at admission of the last working-mode record.
    pub fn working_input_clock(&self) -> Option<eew_core::ClockReading> {
        self.last_input_observation
            .as_ref()
            .map(|(reading, _)| *reading)
    }

    /// Resets after the daemon withdrew its admitted native motion cut.
    /// Discards unadmitted motion revisions and starts a new episode without
    /// emitting a conflicting second withdrawal for the previous identity.
    pub fn invalidate_after_output_withdrawal(&mut self) -> Result<(), crate::BackendError> {
        if self.working_retirement {
            self.clear_withdrawn_working_motion()?;
            return self.invalidate();
        }
        self.invalidate()?;
        if let Some(motion) = self.motion.as_mut() {
            motion.retire_withdrawn()?;
        }
        if let Some(nowcast) = self.nowcast.as_mut() {
            nowcast.retire_withdrawn()?;
        }
        if let Some(source) = self.source.as_mut() {
            source.retire_withdrawn();
        }
        Ok(())
    }

    fn ensure_running(&self) -> Result<(), crate::BackendError> {
        match &self.summary.failure {
            Some(reason) => Err(failed(reason.clone())),
            None => Ok(()),
        }
    }

    fn admit<T, E: std::fmt::Display>(
        &mut self,
        result: Result<T, E>,
    ) -> Result<T, crate::BackendError> {
        result.map_err(|error| {
            let reason = error.to_string();
            self.summary.failure = Some(reason.clone());
            failed(reason)
        })
    }

    fn clear_frame_observations(&mut self) {
        if let Some(observations) = &mut self.frame_observations {
            observations.clear();
        }
    }

    fn observe(
        &mut self,
        frames: Vec<DetectorInputFrame>,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        let mut products = Vec::new();
        let mut observations = self.frame_observations.is_some().then(Vec::new);
        for frame in frames {
            if let Some(motion) = self.motion.as_mut().filter(|m| m.summary.failure.is_none()) {
                let result = motion.observe(&frame, clock);
                self.collect_motion(result, &mut products)?;
            }
            let samples_before = observations
                .is_some()
                .then(|| self.processor.statistics().samples_observed);
            let result = self
                .processor
                .observe(&frame, clock, samples_before.is_some());
            let outcome = self.admit(result)?;
            self.summary.frames_consumed = self.summary.frames_consumed.saturating_add(1);
            if frame.canonical().is_some() {
                self.summary.frames_available = self.summary.frames_available.saturating_add(1);
            }
            for candidate in outcome.candidates() {
                let result = eew_station::envelope::candidate_envelope(
                    &self.producer,
                    ProtocolTimestamp::from_utc(candidate.created_at_utc),
                    Revision::FIRST,
                    candidate,
                );
                products.push(self.admit(result)?);
                self.summary.candidates = self.summary.candidates.saturating_add(1);
            }
            for pick in outcome.picks() {
                let Some(timing) = &pick.timing else {
                    self.summary.failure = Some("native pick has no processing timing".to_owned());
                    return Err(failed("native pick has no processing timing".to_owned()));
                };
                let result = eew_station::envelope::pick_envelope(
                    &self.producer,
                    ProtocolTimestamp::from_utc(timing.station_processing.utc.product_created_at),
                    Revision::FIRST,
                    pick,
                );
                products.push(self.admit(result)?);
                self.summary.picks = self.summary.picks.saturating_add(1);
            }
            if let (Some(observations), Some(samples_before)) = (&mut observations, samples_before)
                && let Some(diagnostics) = outcome.diagnostics()
            {
                observations.push(StationFrameObservation {
                    components: frame.component_window().summary().clone(),
                    detector_input: frame.summary().clone(),
                    canonical_validity: frame.validity().cloned(),
                    physical_stages: self
                        .declared_triplet
                        .then(|| PhysicalStageObservation::from_frame(&frame)),
                    displacement: self
                        .displacement
                        .as_mut()
                        .map(|observer| observer.observe(&frame, clock)),
                    valid_samples_offered: self.processor.statistics().samples_observed
                        - samples_before,
                    station_frame_diagnostics: diagnostics.clone(),
                    resets: outcome.resets().to_vec(),
                });
            }
        }
        self.expire_motion(clock, false, &mut products)?;
        self.project_direct_nowcast(&mut products, clock)?;
        if let Some(source) = self.source.as_mut() {
            let result = source.update(&products, clock);
            products.extend(self.source_result(result, clock)?);
        }
        self.frame_observations = observations;
        Ok(products)
    }

    fn expire_motion(
        &mut self,
        clock: &dyn Clock,
        finished: bool,
        products: &mut Vec<ProductEnvelope>,
    ) -> Result<(), crate::BackendError> {
        if self
            .motion
            .as_ref()
            .is_some_and(|m| m.summary.failure.is_none())
        {
            let now = self.admit(clock.now())?;
            if let Some(motion) = self.motion.as_mut() {
                let result = motion.expire(now, finished);
                self.collect_motion(result, products)?;
            }
        }
        Ok(())
    }

    fn collect_motion(
        &mut self,
        result: Result<Vec<ProductEnvelope>, crate::BackendError>,
        products: &mut Vec<ProductEnvelope>,
    ) -> Result<(), crate::BackendError> {
        match result {
            Err(error) if self.working_retirement => {
                if let Some(motion) = self.motion.as_mut() {
                    motion.summary.failure = Some(error.to_string());
                }
                // A failed batch cannot replace any previously returned revision.
                products
                    .retain(|p| p.product_kind != eew_protocol::ProductKind::StationGroundMotion);
            }
            other => products.extend(self.admit(other)?),
        }
        Ok(())
    }

    fn source_result(
        &mut self,
        result: Result<Vec<ProductEnvelope>, crate::BackendError>,
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        match result {
            Err(crate::BackendError::DevelopmentSourceCapacity { reason }) => {
                let now = self.admit(clock.now())?;
                let source = self
                    .source
                    .as_mut()
                    .ok_or_else(|| failed("source track absent after refusal".to_owned()))?;
                let result = source.disable_after_capacity(&reason, now);
                self.admit(result)
            }
            other => self.admit(other),
        }
    }

    fn project_direct_nowcast(
        &mut self,
        products: &mut Vec<ProductEnvelope>,
        clock: &dyn Clock,
    ) -> Result<(), crate::BackendError> {
        if let Some(nowcast) = self.nowcast.as_mut() {
            let result = nowcast.update(products, clock);
            products.extend(self.admit(result)?);
        }
        Ok(())
    }
}

/// Exact /5 DSP profile shared by the finite daemon's durable and shadow stations.
pub fn development_input_config()
-> Result<eew_core::DetectorInputPipelineConfig, crate::BackendError> {
    crate::detection::detector_input_config(
        Some(crate::HistoricalStationProcessing::CompensatedAnchorV5Development),
        crate::historical::DEFAULT_HISTORICAL_RECORD_WINDOWS,
    )
}

fn declared_configuration(
    config: eew_core::DetectorInputPipelineConfig,
    policy: &eew_core::ComponentReleasePolicy,
    coverage_wait: Option<u64>,
    detector: TripletDetector,
    station: &StationProcessorConfig,
) -> Result<Vec<u8>, serde_json::Error> {
    let retirement = "retire_superseded_metadata_and_preserve_closed_progress_v1";
    match detector {
        TripletDetector::RecursiveStaLta => {
            let basis = (
                "eew-backend/development-station-declared-triplet/1",
                config,
                policy,
                retirement,
                station,
                recursive_sta_lta::Config::unselected(),
            );
            if let Some(wait) = coverage_wait {
                serde_json::to_vec(&("declared-triplet-coverage-wait/1", basis, wait))
            } else {
                serde_json::to_vec(&basis)
            }
        }
        TripletDetector::BaerKradolfer => serde_json::to_vec(&(
            "eew-backend/development-station-declared-triplet-baer-kradolfer/1",
            config,
            policy,
            retirement,
            station,
            baer_kradolfer::Config::unselected(),
            coverage_wait,
        )),
    }
}

fn build_baer_detector(rate_hz: f64) -> Result<baer_kradolfer::Detector, StationError> {
    baer_kradolfer::Detector::new(baer_kradolfer::Config::unselected(), rate_hz).map_err(|error| {
        StationError::UnusableDetector {
            rate_hz,
            detail: error.to_string(),
        }
    })
}

fn failed(reason: String) -> crate::BackendError {
    crate::BackendError::DevelopmentStation { reason }
}
