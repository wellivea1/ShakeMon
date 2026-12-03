//! Product-owned causal composition for the representation consumed by a future
//! station detector or phase picker.
//!
//! This boundary owns the stage order. It accepts normalized waveform records,
//! performs bounded component assembly, health assessment, response correction,
//! resampling, canonical orientation, and component-coherence observation, then
//! emits one typed detector-input frame. It does not detect earthquakes, pick
//! phases, estimate a source, or issue an alert.

use std::sync::Arc;

use eew_domain::{MonotonicTimestamp, UtcTimestamp};
use serde::Serialize;
use thiserror::Error;

use crate::{
    AssembledComponentWindow, AssembledComponentWindowSummary, CanonicalOrientationAnalyzer,
    CanonicalOrientationBasis, CanonicalOrientationComponentWindow, CanonicalOrientationConfig,
    CanonicalOrientationError, CanonicalOrientationStatistics, CanonicalOrientationValidity,
    CanonicalZneSamples, CausalPassbandConfig, CausalResamplingAnalyzer,
    CausalResamplingComponentWindow, CausalResamplingConfig, CausalResamplingError,
    CausalResamplingStatistics, CausalResponseCorrectionAnalyzer,
    CausalResponseCorrectionComponentWindow, CausalResponseCorrectionError,
    CausalResponseCorrectionStatistics, Clock, ClockError, ClockReading, ComponentAssembler,
    ComponentAssemblyConfig, ComponentAssemblyError, ComponentAssemblyStatistics,
    ComponentCoherenceAnalyzer, ComponentCoherenceConfig, ComponentCoherenceError,
    ComponentCoherenceStatistics, ComponentCoherenceWindow, ComponentCoherenceWindowSummary,
    ComponentGroupKey, ComponentInputObservation, ComponentReleasePolicy, NormalizedWaveformRecord,
    PdrResponseCoefficients, PhysicalUnit, ResponseCorrectionProfile, WaveformHealthAnalyzer,
    WaveformHealthConfig, WaveformHealthError, WaveformHealthStatistics, WindowIndex,
};

/// Stable identity for the first product-owned detector-input composition.
pub const DETECTOR_INPUT_PIPELINE_IDENTITY: &str = "eew-core/causal-detector-input-pipeline/1";

/// Caller-owned configuration for every stateful stage in the composition.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DetectorInputPipelineConfig {
    component_assembly: ComponentAssemblyConfig,
    waveform_health: WaveformHealthConfig,
    response_correction: CausalPassbandConfig,
    #[serde(skip_serializing_if = "ResponseCorrectionProfile::is_legacy")]
    response_correction_profile: ResponseCorrectionProfile,
    resampling: CausalResamplingConfig,
    orientation: CanonicalOrientationConfig,
    component_coherence: ComponentCoherenceConfig,
}

impl DetectorInputPipelineConfig {
    #[must_use]
    pub const fn new(
        component_assembly: ComponentAssemblyConfig,
        waveform_health: WaveformHealthConfig,
        response_correction: CausalPassbandConfig,
        resampling: CausalResamplingConfig,
        orientation: CanonicalOrientationConfig,
        component_coherence: ComponentCoherenceConfig,
    ) -> Self {
        Self {
            component_assembly,
            waveform_health,
            response_correction,
            response_correction_profile: ResponseCorrectionProfile::LegacyV3,
            resampling,
            orientation,
            component_coherence,
        }
    }

    #[must_use]
    pub const fn component_assembly(self) -> ComponentAssemblyConfig {
        self.component_assembly
    }

    #[must_use]
    pub const fn with_component_assembly(mut self, assembly: ComponentAssemblyConfig) -> Self {
        self.component_assembly = assembly;
        self
    }

    #[must_use]
    pub const fn waveform_health(self) -> WaveformHealthConfig {
        self.waveform_health
    }

    #[must_use]
    pub const fn response_correction(self) -> CausalPassbandConfig {
        self.response_correction
    }

    #[must_use]
    pub const fn with_response_correction_profile(
        mut self,
        profile: ResponseCorrectionProfile,
    ) -> Self {
        self.response_correction_profile = profile;
        self
    }

    #[must_use]
    pub const fn response_correction_profile(self) -> ResponseCorrectionProfile {
        self.response_correction_profile
    }

    #[must_use]
    pub const fn resampling(self) -> CausalResamplingConfig {
        self.resampling
    }

    #[must_use]
    pub const fn orientation(self) -> CanonicalOrientationConfig {
        self.orientation
    }

    #[must_use]
    pub const fn component_coherence(self) -> ComponentCoherenceConfig {
        self.component_coherence
    }
}

/// Value-free detector-input lineage and timing for one emitted interval.
///
/// The nested component-coherence summary retains the complete upstream
/// orientation, resampling, response-correction, health, component-assembly,
/// capture, metadata, time-grid, unit, basis, and hash lineage. Keeping one
/// canonical nested summary avoids two independently serialized copies of the
/// same upstream evidence.
/// The residual instrument delay every channel of a frame agrees on.
///
/// Walks the nested summaries to each channel's exact response-correction
/// design. The design's residual includes the bounded full-response
/// equalization delay as well as the datalogger's declared timestamp
/// correction. Returns `None` unless every channel carries a design and all
/// three report the same residual, because a disagreement means the frame is
/// not describing one instrument timing basis.
fn agreed_residual_delay_nanos(summary: &ComponentCoherenceWindowSummary) -> Option<i64> {
    let channels = &summary
        .orientation_window
        .resampling_window
        .correction_window
        .channels;
    agreed_residual_delay_nanos_from_seconds(channels.iter().map(|channel| {
        channel
            .design
            .as_ref()
            .map(|design| design.known_residual_delay_seconds)
    }))
}

fn agreed_residual_delay_nanos_from_seconds(
    delays: impl IntoIterator<Item = Option<f64>>,
) -> Option<i64> {
    let mut agreed: Option<i64> = None;
    for seconds in delays {
        let nanos = residual_delay_nanos(seconds?)?;
        match agreed {
            Some(previous) if previous != nanos => return None,
            _ => agreed = Some(nanos),
        }
    }
    agreed
}

/// Seconds to whole nanoseconds, refusing anything a detector could not use.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the value is bounded to one second and rounded before conversion"
)]
fn residual_delay_nanos(seconds: f64) -> Option<i64> {
    if !seconds.is_finite() {
        return None;
    }
    let nanos = (seconds * 1e9).round();
    // A residual beyond a second is not a residual; the profile's tolerance is
    // a thousand times tighter, so this only guards against a broken input.
    if nanos.abs() > 1e9 {
        return None;
    }
    Some(nanos as i64)
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DetectorInputFrameSummary {
    pub schema_version: &'static str,
    pub pipeline_identity: &'static str,
    pub processing_started_at_utc: UtcTimestamp,
    pub processing_started_at_monotonic: MonotonicTimestamp,
    pub processing_completed_at_utc: UtcTimestamp,
    pub processing_completed_at_monotonic: MonotonicTimestamp,
    /// Compute time for this ingest call: completion minus start on the
    /// injected monotonic clock. Excludes any time spent waiting for input.
    pub processing_duration_nanos: u64,
    pub first_observed_at_monotonic: MonotonicTimestamp,
    /// Elapsed monotonic time from the window's first observation to processing
    /// completion.
    ///
    /// This **includes** [`Self::processing_duration_nanos`]; the two are nested,
    /// not disjoint. Subtract to obtain the accumulation time alone. A consumer
    /// that adds them double-counts the compute interval.
    ///
    /// `planning/08` section 8.2 requires arrival-to-output delay, observation
    /// wait, and compute latency to be reported as separate metrics. This field
    /// currently measures arrival-to-output delay for the composed chain. The
    /// separate decomposition that section requires is not yet emitted, and this
    /// field should not be reported under that heading without it.
    pub observation_wait_nanos: u64,
    /// Constant instrument delay still present in this frame's samples.
    ///
    /// ADR-0035 and ADR-0038. The digitizer's filter chain delays the signal,
    /// the datalogger corrects timestamps by its declared amount, and the
    /// bounded full-response equalizer deliberately adds a registered causal
    /// delay. The exact correction design records what remains. It is reported
    /// here only when every contributing channel agrees, so a consumer
    /// subtracting it is subtracting something true of the whole frame rather
    /// than of one component.
    ///
    /// `None` when a channel carries no measured chain, or when the channels
    /// disagree: there is no single number to report, and reporting one anyway
    /// would misdate two thirds of the frame.
    pub instrument_residual_delay_nanos: Option<i64>,
    pub component_coherence: ComponentCoherenceWindowSummary,
    pub resampled_component_values_retained: bool,
    pub canonical_values_retained: bool,
    pub original_records_retained: bool,
    pub sample_values_displayed: bool,
    pub causal: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

/// One typed detector-input frame.
///
/// The exact assembled and resampled products are retained for continuity,
/// health, timing, and diagnostics. Canonical samples remain inside the exact
/// orientation product. The coherence result is a separate observation and
/// never silently changes the samples or assigns a numeric station weight.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectorInputFrame {
    component_window: AssembledComponentWindow,
    response_correction: CausalResponseCorrectionComponentWindow,
    resampling: CausalResamplingComponentWindow,
    orientation: CanonicalOrientationComponentWindow,
    component_coherence: ComponentCoherenceWindow,
    summary: DetectorInputFrameSummary,
}

impl DetectorInputFrame {
    #[must_use]
    pub const fn summary(&self) -> &DetectorInputFrameSummary {
        &self.summary
    }

    #[must_use]
    pub const fn component_window(&self) -> &AssembledComponentWindow {
        &self.component_window
    }

    /// Exact corrected inputs consumed by the resampler, without recomputation.
    #[must_use]
    pub const fn response_correction(&self) -> &CausalResponseCorrectionComponentWindow {
        &self.response_correction
    }

    #[must_use]
    pub const fn resampling(&self) -> &CausalResamplingComponentWindow {
        &self.resampling
    }

    #[must_use]
    pub const fn orientation(&self) -> &CanonicalOrientationComponentWindow {
        &self.orientation
    }

    #[must_use]
    pub const fn component_coherence(&self) -> &ComponentCoherenceWindow {
        &self.component_coherence
    }

    #[must_use]
    pub const fn canonical(&self) -> Option<&CanonicalZneSamples> {
        self.orientation.canonical()
    }

    #[must_use]
    pub fn unit(&self) -> Option<PhysicalUnit> {
        self.canonical().map(CanonicalZneSamples::unit)
    }

    #[must_use]
    pub fn output_start_utc(&self) -> Option<UtcTimestamp> {
        self.canonical()
            .and_then(CanonicalZneSamples::output_start_utc)
    }

    #[must_use]
    pub fn output_end_exclusive_utc(&self) -> Option<UtcTimestamp> {
        self.canonical()
            .and_then(CanonicalZneSamples::output_end_exclusive_utc)
    }

    #[must_use]
    pub fn validity(&self) -> Option<&CanonicalOrientationValidity> {
        self.canonical().map(CanonicalZneSamples::validity)
    }

    #[must_use]
    pub fn basis(&self) -> Option<&CanonicalOrientationBasis> {
        self.canonical().map(CanonicalZneSamples::basis)
    }

    #[must_use]
    pub fn target_sample_rate_hz(&self) -> Option<u32> {
        self.basis().map(|basis| basis.target_sample_rate_hz)
    }

    #[must_use]
    pub fn signal_group_delay_target_samples(&self) -> Option<usize> {
        self.basis()
            .map(|basis| basis.signal_group_delay_target_samples)
    }

    #[must_use]
    pub fn signal_group_delay_nanos(&self) -> Option<u64> {
        self.basis().map(|basis| basis.signal_group_delay_nanos)
    }
}

/// Scientific output from the shadow composition. Its causal state was built
/// without requiring capture acknowledgements. No conversion to an ordinary
/// detector frame is provided, including after a subsequent capture succeeds.
#[derive(Clone, Debug)]
pub struct ShadowDetectorInputFrame(DetectorInputFrame);

impl ShadowDetectorInputFrame {
    #[must_use]
    pub const fn summary(&self) -> &DetectorInputFrameSummary {
        self.0.summary()
    }

    #[must_use]
    pub fn canonical(&self) -> Option<&CanonicalZneSamples> {
        self.0.canonical()
    }

    #[must_use]
    pub const fn response_correction(&self) -> &CausalResponseCorrectionComponentWindow {
        self.0.response_correction()
    }
}

/// Isolated, default-off DSP for a once-stamped SeedLink stream. Ingest via
/// [`crate::SeedLinkIngressConnection::ingest_shadow`] with pinned metadata.
/// This composition never advances a durable cursor.
/// All frames, including deadline and final flushes, stay on the shadow path.
pub struct ShadowDetectorInputPipeline(DetectorInputPipeline);

impl ShadowDetectorInputPipeline {
    #[must_use]
    pub fn new(config: DetectorInputPipelineConfig) -> Self {
        Self(DetectorInputPipeline::new(config))
    }

    pub(crate) fn ingest_normalized(
        &mut self,
        record: NormalizedWaveformRecord,
        clock: &dyn Clock,
    ) -> Result<
        (ComponentInputObservation, Vec<ShadowDetectorInputFrame>),
        DetectorInputPipelineError,
    > {
        let result = self.0.ingest_record(&Arc::new(record), clock)?;
        Ok((result.observation, shadow_frames(result.frames)))
    }

    /// A scoped loss discards causal state and keeps closed intervals closed.
    pub fn reset_preserving_closed_progress(
        &mut self,
    ) -> Result<usize, DetectorInputPipelineError> {
        self.0.reset_preserving_closed_progress()
    }

    pub fn advance(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<ShadowDetectorInputFrame>, DetectorInputPipelineError> {
        Ok(shadow_frames(self.0.advance(clock)?))
    }

    pub fn finish(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<ShadowDetectorInputFrame>, DetectorInputPipelineError> {
        Ok(shadow_frames(self.0.finish(clock)?))
    }
}

fn shadow_frames(frames: Vec<DetectorInputFrame>) -> Vec<ShadowDetectorInputFrame> {
    frames.into_iter().map(|mut frame| {
        frame.summary.schema_version = "eew.shadow-detector-input-frame.summary/1";
        frame.summary.qualification = "shadow DSP with unacknowledged input at normalization; planned identities only; experimental";
        ShadowDetectorInputFrame(frame)
    }).collect()
}

/// Result of one normalized input record, including any intervals whose bounded
/// assembly deadline expired before the record was admitted.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectorInputIngestResult {
    assembly_started_at: ClockReading,
    observation: ComponentInputObservation,
    frames: Vec<DetectorInputFrame>,
}

impl DetectorInputIngestResult {
    /// The original clock read used to admit this record and close due windows.
    #[must_use]
    pub const fn assembly_started_at(&self) -> ClockReading {
        self.assembly_started_at
    }

    #[must_use]
    pub const fn observation(&self) -> &ComponentInputObservation {
        &self.observation
    }

    #[must_use]
    pub fn frames(&self) -> &[DetectorInputFrame] {
        &self.frames
    }

    #[must_use]
    pub fn into_frames(self) -> Vec<DetectorInputFrame> {
        self.frames
    }
}

/// Product-level counters and the exact state of every owned stage.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DetectorInputPipelineStatistics {
    pub schema_version: &'static str,
    pub pipeline_identity: &'static str,
    pub poisoned: bool,
    pub emitted_frames: u64,
    pub available_frames: u64,
    pub unavailable_frames: u64,
    pub hard_failures: u64,
    /// Windows whose missing coverage cleared their station's causal history.
    ///
    /// Not a failure count. It is how often the chain refused to carry state
    /// across a hole, and a run with none of them on real input is a run whose
    /// input never lost a sample.
    pub station_barriers: u64,
    pub component_assembly: ComponentAssemblyStatistics,
    pub waveform_health: WaveformHealthStatistics,
    pub response_correction: CausalResponseCorrectionStatistics,
    pub resampling: CausalResamplingStatistics,
    pub orientation: CanonicalOrientationStatistics,
    pub component_coherence: ComponentCoherenceStatistics,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    emitted_frames: u64,
    available_frames: u64,
    unavailable_frames: u64,
    hard_failures: u64,
    station_barriers: u64,
}

struct ProcessedWindow {
    component_window: AssembledComponentWindow,
    response_correction: CausalResponseCorrectionComponentWindow,
    resampling: CausalResamplingComponentWindow,
    orientation: CanonicalOrientationComponentWindow,
    component_coherence: ComponentCoherenceWindow,
}

/// Hard failures poison the composition. The caller must discard it and replay
/// from retained input rather than continuing with partially advanced state.
#[derive(Debug, Error, PartialEq)]
pub enum DetectorInputPipelineError {
    #[error("uncommitted input requires an explicit shadow DSP admission profile")]
    UncommittedInputNotEnabled,
    #[error("detector-input pipeline is poisoned after a prior hard failure")]
    Poisoned,
    #[error(
        "detector-input processing clock moved backwards from {previous_nanos} to {current_nanos}"
    )]
    ProcessingClockMovedBackwards {
        previous_nanos: u64,
        current_nanos: u64,
    },
    #[error(
        "detector-input completion {completed_nanos} precedes first observation {first_observed_nanos}"
    )]
    ProcessingBeforeFirstObservation {
        first_observed_nanos: u64,
        completed_nanos: u64,
    },
    #[error(transparent)]
    Clock(#[from] ClockError),
    #[error(transparent)]
    ComponentAssembly(#[from] ComponentAssemblyError),
    #[error(transparent)]
    WaveformHealth(#[from] WaveformHealthError),
    #[error(transparent)]
    ResponseCorrection(#[from] CausalResponseCorrectionError),
    #[error(transparent)]
    Resampling(#[from] CausalResamplingError),
    #[error(transparent)]
    Orientation(#[from] CanonicalOrientationError),
    #[error(transparent)]
    ComponentCoherence(#[from] ComponentCoherenceError),
    #[error("detector-input statistics counter overflow")]
    CounterOverflow,
}

/// Stateful bounded product composition.
#[derive(Debug)]
pub struct DetectorInputPipeline {
    config: DetectorInputPipelineConfig,
    assembler: ComponentAssembler,
    health: WaveformHealthAnalyzer,
    correction: CausalResponseCorrectionAnalyzer,
    archived_pdr_correction: Option<CausalResponseCorrectionAnalyzer>,
    resampling: CausalResamplingAnalyzer,
    orientation: CanonicalOrientationAnalyzer,
    coherence: ComponentCoherenceAnalyzer,
    last_processing_completion: Option<MonotonicTimestamp>,
    counters: Counters,
    poisoned: bool,
}

impl DetectorInputPipeline {
    #[must_use]
    pub fn new(config: DetectorInputPipelineConfig) -> Self {
        Self::with_release_policy(config, ComponentReleasePolicy::Deadline)
    }

    /// Constructs a composition whose component intervals are released by an
    /// explicit rule.
    ///
    /// This is the seam ADR-0041 decision 8 asks for. Both release rules run the
    /// same health, response-correction, resampling, orientation and coherence
    /// stages in the same order, because they run the same struct: the successor
    /// changes when a window is decided and nothing about what is then done to
    /// it. A second pipeline implementing "the same" chain for coverage-decided
    /// windows would be one refactor away from no longer being the same.
    #[must_use]
    pub fn with_release_policy(
        config: DetectorInputPipelineConfig,
        release_policy: ComponentReleasePolicy,
    ) -> Self {
        let assembler =
            ComponentAssembler::with_release_policy(config.component_assembly(), release_policy);
        Self::with_assembler(config, assembler)
    }

    /// Uses the ordinary detector input stages with a separately bounded
    /// wait on explicitly declared three-component coverage.
    pub fn with_declared_triplet_coverage_wait(
        config: DetectorInputPipelineConfig,
        triplet: crate::DeclaredComponentTriplet,
        wait_nanos: u64,
    ) -> Result<Self, ComponentAssemblyError> {
        Self::with_declared_triplet_wait(
            config,
            triplet,
            crate::TripletRelease::CompleteTripletOrDeadline,
            wait_nanos,
        )
    }

    /// Uses the same bounded detector stages with the selected triplet coverage rule.
    pub fn with_declared_triplet_wait(
        config: DetectorInputPipelineConfig,
        triplet: crate::DeclaredComponentTriplet,
        release: crate::TripletRelease,
        wait_nanos: u64,
    ) -> Result<Self, ComponentAssemblyError> {
        let assembler = ComponentAssembler::with_coverage_wait(
            config.component_assembly(),
            ComponentReleasePolicy::DeclaredTriplet { triplet, release },
            wait_nanos,
        )?;
        Ok(Self::with_assembler(config, assembler))
    }

    /// Uses the same bounded stages for one explicitly declared vertical-only
    /// group (ADR-0114).
    ///
    /// The assembler treats one admitted vertical as the complete component
    /// set; health, response correction and resampling then run unchanged.
    /// Orientation and coherence still run and report the single component as
    /// incomplete, so no canonical axis is fabricated; vertical-only consumers
    /// read the resampled channel. The caller admits only the declared source.
    pub fn with_declared_vertical_wait(
        config: DetectorInputPipelineConfig,
        vertical: &crate::DeclaredVerticalChannel,
        release: crate::VerticalRelease,
        wait_nanos: u64,
    ) -> Result<Self, ComponentAssemblyError> {
        let assembler = ComponentAssembler::with_declared_vertical_coverage_wait(
            config.component_assembly(),
            vertical,
            release,
            wait_nanos,
        )?;
        Ok(Self::with_assembler(config, assembler))
    }

    fn with_assembler(config: DetectorInputPipelineConfig, assembler: ComponentAssembler) -> Self {
        Self {
            assembler,
            health: WaveformHealthAnalyzer::new(config.waveform_health()),
            correction: CausalResponseCorrectionAnalyzer::with_profile(
                config.response_correction(),
                config.response_correction_profile(),
            ),
            archived_pdr_correction: None,
            resampling: CausalResamplingAnalyzer::new(config.resampling()),
            orientation: CanonicalOrientationAnalyzer::new(config.orientation()),
            coherence: ComponentCoherenceAnalyzer::new(config.component_coherence()),
            config,
            last_processing_completion: None,
            counters: Counters::default(),
            poisoned: false,
        }
    }

    #[must_use]
    pub const fn config(&self) -> DetectorInputPipelineConfig {
        self.config
    }

    /// Supplies the verified archive artifacts when the configured response
    /// profile is `PdrFixedDevelopment`.
    #[must_use]
    pub fn with_pdr_response_coefficients(mut self, coefficients: PdrResponseCoefficients) -> Self {
        self.correction.set_pdr_response_coefficients(coefficients);
        self
    }

    pub(crate) fn with_archived_pdr_correction(
        mut self,
        coefficients: PdrResponseCoefficients,
    ) -> Self {
        let mut correction = CausalResponseCorrectionAnalyzer::with_profile(
            self.config.response_correction(),
            ResponseCorrectionProfile::PdrFixedDevelopment,
        );
        correction.set_pdr_response_coefficients(coefficients);
        self.archived_pdr_correction = Some(correction);
        self
    }

    fn correction_for_group(
        &mut self,
        group: &ComponentGroupKey,
    ) -> &mut CausalResponseCorrectionAnalyzer {
        if let Some(correction) = self.archived_pdr_correction.as_mut()
            && ResponseCorrectionProfile::is_registered_pdr_fixed_group(group)
        {
            return correction;
        }
        &mut self.correction
    }

    #[must_use]
    pub const fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    pub fn prepare_response(
        &mut self,
        epoch: &eew_ingest::AdmittedChannelEpoch,
    ) -> Result<crate::ResponseDesignPreparation, CausalResponseCorrectionError> {
        self.correction.prepare_epoch(epoch)
    }

    pub fn prepare_response_with_cache(
        &mut self,
        epoch: &eew_ingest::AdmittedChannelEpoch,
        cache: &mut crate::ResponsePreparationCache,
    ) -> Result<crate::ResponseDesignPreparation, CausalResponseCorrectionError> {
        self.correction.prepare_epoch_with_cache(epoch, cache)
    }

    /// Admits one normalized record using an injected coherent UTC/monotonic
    /// clock. The first reading drives bounded component deadlines. The second
    /// reading records when any emitted detector frame became observable.
    pub fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Result<DetectorInputIngestResult, DetectorInputPipelineError> {
        if record.capture().is_none() {
            return Err(DetectorInputPipelineError::UncommittedInputNotEnabled);
        }
        self.ingest_record(record, clock)
    }

    // Only the shadow composition may pass a record without an acknowledgement.
    fn ingest_record(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Result<DetectorInputIngestResult, DetectorInputPipelineError> {
        let started = self.begin_call(clock)?;
        let result = match self.assembler.ingest(record, started.monotonic) {
            Ok(result) => result,
            Err(error) => {
                self.record_hard_failure()?;
                return Err(error.into());
            }
        };
        let observation = result.observation().clone();
        let frames = self.process_emitted(result.into_emitted(), clock, started)?;
        Ok(DetectorInputIngestResult {
            assembly_started_at: started,
            observation,
            frames,
        })
    }

    /// Advances the bounded component deadline without admitting a new record.
    pub fn advance(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<DetectorInputFrame>, DetectorInputPipelineError> {
        self.advance_measured(clock).map(|(_, frames)| frames)
    }

    /// Return the original call-start reading that drove assembly, including empty cuts.
    pub fn advance_measured(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<(ClockReading, Vec<DetectorInputFrame>), DetectorInputPipelineError> {
        let started = self.begin_call(clock)?;
        let windows = match self.assembler.advance_to(started.monotonic) {
            Ok(windows) => windows,
            Err(error) => {
                self.record_hard_failure()?;
                return Err(error.into());
            }
        };
        Ok((started, self.process_emitted(windows, clock, started)?))
    }

    /// Processes one group's intervals through an externally decided window.
    ///
    /// The coverage-watermark counterpart to [`Self::advance`]: the caller's
    /// watermark decides which intervals are ready, and everything after that
    /// decision is the same chain the deadline path runs.
    ///
    /// # Errors
    ///
    /// Returns [`DetectorInputPipelineError`] when the composition is poisoned,
    /// the processing clock moved backwards, this pipeline releases by deadline,
    /// or a downstream stage failed.
    pub fn release_through(
        &mut self,
        group: &ComponentGroupKey,
        through: WindowIndex,
        clock: &dyn Clock,
    ) -> Result<Vec<DetectorInputFrame>, DetectorInputPipelineError> {
        let started = self.begin_call(clock)?;
        let windows = match self.assembler.release_through(group, through) {
            Ok(windows) => windows,
            Err(error) => {
                self.record_hard_failure()?;
                return Err(error.into());
            }
        };
        self.process_emitted(windows, clock, started)
    }

    /// Whether any interval of a group is still retained undecided.
    #[must_use]
    pub fn has_pending(&self, group: &ComponentGroupKey) -> bool {
        self.assembler.has_pending(group)
    }

    /// Explicit opt-in retirement of old quiescent metadata groups. Per-source
    /// response/health/resampling state and the current group remain intact.
    pub fn retire_superseded_metadata(
        &mut self,
        current: &ComponentGroupKey,
    ) -> Result<Vec<crate::ComponentGroupRetirement>, DetectorInputPipelineError> {
        if self.poisoned {
            return Err(DetectorInputPipelineError::Poisoned);
        }
        let result = (|| {
            let retired = self.assembler.retire_superseded_metadata(current)?;
            for old in &retired {
                self.coherence.reset_group(&old.group)?;
            }
            Ok(retired)
        })();
        if result.is_err() {
            self.record_hard_failure()?;
        }
        result
    }

    /// Actual loss discards only this pipeline's pending/scientific state while
    /// retaining closed sample progress and processing-clock ordering.
    pub fn reset_preserving_closed_progress(
        &mut self,
    ) -> Result<usize, DetectorInputPipelineError> {
        let result = (|| {
            let discarded = self.assembler.reset_preserving_closed_progress()?;
            self.health.reset()?;
            self.correction.reset()?;
            if let Some(correction) = self.archived_pdr_correction.as_mut() {
                correction.reset()?;
            }
            self.resampling.reset()?;
            self.coherence.reset()?;
            Ok(discarded)
        })();
        if result.is_err() {
            self.record_hard_failure()?;
        } else {
            self.poisoned = false;
        }
        result
    }

    pub fn closed_progress(
        &self,
    ) -> Result<Vec<crate::ComponentGroupRetirement>, DetectorInputPipelineError> {
        Ok(self.assembler.closed_progress()?)
    }

    /// Restores only verified finalized-input frontiers into a cold pipeline.
    /// Every scientific stage retains its fresh zero state and visible warmup.
    pub fn restore_closed_progress(
        &mut self,
        progress: &[crate::ComponentGroupRetirement],
    ) -> Result<(), DetectorInputPipelineError> {
        if self.poisoned {
            return Err(DetectorInputPipelineError::Poisoned);
        }
        if self.last_processing_completion.is_some() {
            return Err(ComponentAssemblyError::RestoreRequiresFreshState.into());
        }
        Ok(self.assembler.restore_closed_progress(progress)?)
    }

    #[must_use]
    pub fn retirement_statistics(&self) -> (u64, usize) {
        self.assembler.retirement_statistics()
    }

    /// Flushes every pending component interval. The injected clock records both
    /// processing start and the completion instant visible to a downstream
    /// detector or picker.
    pub fn finish(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<Vec<DetectorInputFrame>, DetectorInputPipelineError> {
        self.finish_measured(clock).map(|(_, frames)| frames)
    }

    /// Return the original call-start reading that drove assembly, including empty cuts.
    pub fn finish_measured(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<(ClockReading, Vec<DetectorInputFrame>), DetectorInputPipelineError> {
        let started = self.begin_call(clock)?;
        let windows = match self.assembler.finish() {
            Ok(windows) => windows,
            Err(error) => {
                self.record_hard_failure()?;
                return Err(error.into());
            }
        };
        Ok((started, self.process_emitted(windows, clock, started)?))
    }

    #[must_use]
    pub fn statistics(&self) -> DetectorInputPipelineStatistics {
        let mut response_correction = self.correction.statistics();
        if let Some(correction) = &self.archived_pdr_correction {
            response_correction.include(correction.statistics());
        }
        DetectorInputPipelineStatistics {
            schema_version: "eew.detector-input-pipeline.statistics/1",
            pipeline_identity: DETECTOR_INPUT_PIPELINE_IDENTITY,
            poisoned: self.poisoned,
            emitted_frames: self.counters.emitted_frames,
            available_frames: self.counters.available_frames,
            unavailable_frames: self.counters.unavailable_frames,
            hard_failures: self.counters.hard_failures,
            station_barriers: self.counters.station_barriers,
            component_assembly: self.assembler.statistics(),
            waveform_health: self.health.statistics(),
            response_correction,
            resampling: self.resampling.statistics(),
            orientation: self.orientation.statistics(),
            component_coherence: self.coherence.statistics(),
        }
    }

    fn begin_call(
        &mut self,
        clock: &dyn Clock,
    ) -> Result<ClockReading, DetectorInputPipelineError> {
        if self.poisoned {
            return Err(DetectorInputPipelineError::Poisoned);
        }
        let reading = clock.now()?;
        if let Some(previous) = self.last_processing_completion
            && reading.monotonic < previous
        {
            self.record_hard_failure()?;
            return Err(DetectorInputPipelineError::ProcessingClockMovedBackwards {
                previous_nanos: previous.nanos(),
                current_nanos: reading.monotonic.nanos(),
            });
        }
        Ok(reading)
    }

    fn process_emitted(
        &mut self,
        windows: Vec<AssembledComponentWindow>,
        clock: &dyn Clock,
        started: ClockReading,
    ) -> Result<Vec<DetectorInputFrame>, DetectorInputPipelineError> {
        let result = self.process_emitted_inner(windows, clock, started);
        if result.is_err() {
            self.record_hard_failure()?;
        }
        result
    }

    fn process_emitted_inner(
        &mut self,
        windows: Vec<AssembledComponentWindow>,
        clock: &dyn Clock,
        started: ClockReading,
    ) -> Result<Vec<DetectorInputFrame>, DetectorInputPipelineError> {
        let mut processed = Vec::with_capacity(windows.len());
        for window in windows {
            let health = self.health.assess_window(&window)?;
            let corrected = self
                .correction_for_group(&window.summary().group)
                .process_window(&window, &health)?;
            let resampling = self.resampling.process_window(&corrected)?;
            let orientation = self.orientation.process_window(&resampling)?;
            let component_coherence = self.coherence.process_window(&orientation)?;

            // The station-local barrier, applied after this window's stages ran
            // and before the next window's do.
            //
            // The order is the point. The incomplete window still produces a
            // complete diagnostic frame, so a reader can see what was missing;
            // the state its partial samples advanced is then discarded, so the
            // next window begins from the same place a fresh stream would. Any
            // history carried across the hole would filter the next window as
            // though the stream had been continuous, and nothing downstream
            // could tell.
            if window.summary().coverage_is_incomplete() {
                self.apply_station_barrier(window.summary())?;
            }

            processed.push(ProcessedWindow {
                component_window: window,
                response_correction: corrected,
                resampling,
                orientation,
                component_coherence,
            });
        }

        let completed = clock.now()?;
        let processing_duration_nanos = completed
            .monotonic
            .nanos()
            .checked_sub(started.monotonic.nanos())
            .ok_or(DetectorInputPipelineError::ProcessingClockMovedBackwards {
                previous_nanos: started.monotonic.nanos(),
                current_nanos: completed.monotonic.nanos(),
            })?;
        self.last_processing_completion = Some(completed.monotonic);

        let mut frames = Vec::with_capacity(processed.len());
        let mut available = 0_u64;
        let mut unavailable = 0_u64;
        for window in processed {
            let component_window = window.component_window.summary();
            let observation_wait_nanos = completed
                .monotonic
                .nanos()
                .checked_sub(component_window.first_observed_at.nanos())
                .ok_or(
                    DetectorInputPipelineError::ProcessingBeforeFirstObservation {
                        first_observed_nanos: component_window.first_observed_at.nanos(),
                        completed_nanos: completed.monotonic.nanos(),
                    },
                )?;

            if window.orientation.canonical().is_some() {
                available = available
                    .checked_add(1)
                    .ok_or(DetectorInputPipelineError::CounterOverflow)?;
            } else {
                unavailable = unavailable
                    .checked_add(1)
                    .ok_or(DetectorInputPipelineError::CounterOverflow)?;
            }

            let component_coherence_summary = window.component_coherence.summary().clone();
            let orientation_summary = &component_coherence_summary.orientation_window;
            let summary = DetectorInputFrameSummary {
                schema_version: "eew.detector-input-frame.summary/4",
                pipeline_identity: DETECTOR_INPUT_PIPELINE_IDENTITY,
                processing_started_at_utc: started.utc.utc(),
                processing_started_at_monotonic: started.monotonic,
                processing_completed_at_utc: completed.utc.utc(),
                processing_completed_at_monotonic: completed.monotonic,
                processing_duration_nanos,
                first_observed_at_monotonic: component_window.first_observed_at,
                observation_wait_nanos,
                instrument_residual_delay_nanos: agreed_residual_delay_nanos(
                    &component_coherence_summary,
                ),
                resampled_component_values_retained: orientation_summary
                    .resampled_component_values_retained,
                canonical_values_retained: component_coherence_summary.canonical_values_retained,
                original_records_retained: true,
                sample_values_displayed: component_coherence_summary.sample_values_displayed,
                causal: component_coherence_summary.causal,
                experimental: component_coherence_summary.experimental,
                warning_capability: component_coherence_summary.warning_capability,
                component_coherence: component_coherence_summary,
                qualification: concat!(
                    "product-owned bounded causal detector-input composition; ",
                    "synthetic engineering evidence only, with no detector, phase pick, ",
                    "scientific accuracy, or operational qualification",
                ),
            };
            frames.push(DetectorInputFrame {
                component_window: window.component_window,
                response_correction: window.response_correction,
                resampling: window.resampling,
                orientation: window.orientation,
                component_coherence: window.component_coherence,
                summary,
            });
        }

        let emitted =
            u64::try_from(frames.len()).map_err(|_| DetectorInputPipelineError::CounterOverflow)?;
        self.counters.emitted_frames = self
            .counters
            .emitted_frames
            .checked_add(emitted)
            .ok_or(DetectorInputPipelineError::CounterOverflow)?;
        self.counters.available_frames = self
            .counters
            .available_frames
            .checked_add(available)
            .ok_or(DetectorInputPipelineError::CounterOverflow)?;
        self.counters.unavailable_frames = self
            .counters
            .unavailable_frames
            .checked_add(unavailable)
            .ok_or(DetectorInputPipelineError::CounterOverflow)?;
        Ok(frames)
    }

    /// Clears one station's causal history across every stateful stage.
    ///
    /// The canonical orientation transform is absent from this list because it
    /// is stateless: it derives its direction rows from the StationXML geometry
    /// of the window it is given and retains nothing between windows. Listing
    /// it anyway would suggest state exists that a future change could then
    /// quietly add without anyone noticing this call did nothing.
    fn apply_station_barrier(
        &mut self,
        summary: &AssembledComponentWindowSummary,
    ) -> Result<(), DetectorInputPipelineError> {
        let sources = summary.barrier_sources();
        self.health.reset_sources(&sources)?;
        self.correction_for_group(&summary.group)
            .reset_sources(&sources)?;
        self.resampling.reset_sources(&sources)?;
        self.coherence.reset_group(&summary.group)?;
        self.counters.station_barriers = self
            .counters
            .station_barriers
            .checked_add(1)
            .ok_or(DetectorInputPipelineError::CounterOverflow)?;
        Ok(())
    }

    fn record_hard_failure(&mut self) -> Result<(), DetectorInputPipelineError> {
        self.poisoned = true;
        self.counters.hard_failures = self
            .counters
            .hard_failures
            .checked_add(1)
            .ok_or(DetectorInputPipelineError::CounterOverflow)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        error::Error,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use eew_domain::{DurationNanos, MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};

    use super::{
        DetectorInputPipeline, DetectorInputPipelineConfig, DetectorInputPipelineError,
        agreed_residual_delay_nanos_from_seconds,
    };
    use crate::{
        CANONICAL_ORIENTATION_IDENTITY, COMPONENT_COHERENCE_IDENTITY, CanonicalOrientationConfig,
        CanonicalZneSamples, CausalResamplingConfig, Clock, ClockError, ClockReading,
        ComponentAssemblyConfig, ComponentCoherenceConfig, ManualClock, WaveformHealthConfig,
        chain_invariance_tests::{
            CHANNELS, filter_config, normalized_record, snapshot, source_waveform,
        },
    };

    fn config(
        maximum_orientation_samples: usize,
    ) -> Result<DetectorInputPipelineConfig, Box<dyn Error>> {
        Ok(DetectorInputPipelineConfig::new(
            ComponentAssemblyConfig::new(250_000_000, 64, 256, 64, 32, 128, 512)?,
            WaveformHealthConfig::default(),
            filter_config()?,
            CausalResamplingConfig::new(50, 64, 32, 4_096, 4_096)?,
            CanonicalOrientationConfig::new(0.1, 10.0, maximum_orientation_samples)?,
            ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
        ))
    }

    fn manual_clock() -> Result<ManualClock, Box<dyn Error>> {
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_786_669_324_000_000_000)?),
            MonotonicTimestamp::from_nanos(0),
        ))
    }

    fn advance_one(clock: &ManualClock) -> Result<(), Box<dyn Error>> {
        clock.advance(DurationNanos::from_nanos(1))?;
        Ok(())
    }

    #[derive(Debug)]
    struct ScriptedClock {
        readings: Vec<ClockReading>,
        next: AtomicUsize,
    }

    impl ScriptedClock {
        fn new(readings: Vec<ClockReading>) -> Self {
            Self {
                readings,
                next: AtomicUsize::new(0),
            }
        }
    }

    impl Clock for ScriptedClock {
        fn now(&self) -> Result<ClockReading, ClockError> {
            let index = self.next.fetch_add(1, Ordering::SeqCst);
            self.readings
                .get(index)
                .copied()
                .ok_or(ClockError::Overflow)
        }
    }

    fn reading(monotonic_nanos: u64) -> Result<ClockReading, Box<dyn Error>> {
        Ok(ClockReading {
            utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                1_786_669_324_000_000_000 + i64::try_from(monotonic_nanos)?,
            )?),
            monotonic: MonotonicTimestamp::from_nanos(monotonic_nanos),
        })
    }

    #[test]
    fn full_response_equalization_delay_is_the_reported_instrument_residual() {
        assert_eq!(
            agreed_residual_delay_nanos_from_seconds([Some(0.05), Some(0.05), Some(0.05)]),
            Some(50_000_000)
        );
        assert_eq!(
            agreed_residual_delay_nanos_from_seconds([Some(0.05), Some(0.04), Some(0.05)]),
            None
        );
        assert_eq!(
            agreed_residual_delay_nanos_from_seconds([Some(0.05), None, Some(0.05)]),
            None
        );
    }

    #[test]
    fn emits_one_typed_frame_with_complete_product_lineage() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("CHN01")?;
        // One window's worth. ADR-0034 makes a two-hundred-sample record cover
        // two windows and so emit two frames, and this test is about what one
        // frame carries, not about how a record is cut.
        let waveform = source_waveform(100);
        let clock = ScriptedClock::new(
            [0_u64, 1, 2, 3, 4, 5, 6, 9]
                .into_iter()
                .map(reading)
                .collect::<Result<Vec<_>, _>>()?,
        );
        let mut pipeline = DetectorInputPipeline::new(config(4_096)?);

        for (index, channel) in CHANNELS.into_iter().enumerate() {
            let record = normalized_record(
                &metadata,
                "CHN01",
                channel,
                0,
                &waveform,
                u64::try_from(index + 1)?,
                "session-a",
            )?;
            let result = pipeline.ingest(&record, &clock)?;
            assert!(result.frames().is_empty());
        }

        let frames = pipeline.finish(&clock)?;
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert!(frame.canonical().is_some());
        assert_eq!(
            frame.summary().pipeline_identity,
            super::DETECTOR_INPUT_PIPELINE_IDENTITY
        );
        assert_eq!(
            frame
                .summary()
                .component_coherence
                .orientation_window
                .input_components
                .len(),
            CHANNELS.len()
        );
        assert_eq!(
            frame
                .summary()
                .component_coherence
                .orientation_window
                .orientation_identity,
            CANONICAL_ORIENTATION_IDENTITY
        );
        assert_eq!(
            frame.summary().component_coherence.coherence_identity,
            COMPONENT_COHERENCE_IDENTITY
        );

        // ADR-0035. The fixture's response has no digital chain, so the frame
        // reports a residual of exactly zero -- which is a measurement, not an
        // absence. `None` is reserved for a frame whose channels carry no
        // measured chain or disagree about it, and the two must not be
        // confused: zero means nothing is left over, `None` means nobody knows.
        assert_eq!(frame.summary().instrument_residual_delay_nanos, Some(0));
        assert_eq!(frame.summary().processing_started_at_monotonic.nanos(), 6);
        assert_eq!(frame.summary().processing_completed_at_monotonic.nanos(), 9);
        assert_eq!(frame.summary().observation_wait_nanos, 9);
        assert_eq!(frame.summary().processing_duration_nanos, 3);
        assert!(
            frame.summary().processing_completed_at_utc
                >= frame.summary().processing_started_at_utc
        );
        assert_eq!(frame.component_window().records().len(), CHANNELS.len());
        assert_eq!(frame.resampling().channels().len(), CHANNELS.len());
        assert_eq!(
            frame.output_start_utc(),
            frame
                .canonical()
                .and_then(CanonicalZneSamples::output_start_utc)
        );
        assert_eq!(
            frame.output_end_exclusive_utc(),
            frame
                .canonical()
                .and_then(CanonicalZneSamples::output_end_exclusive_utc)
        );
        assert_eq!(
            frame.unit(),
            frame.canonical().map(CanonicalZneSamples::unit)
        );
        assert_eq!(
            frame.validity(),
            frame.canonical().map(CanonicalZneSamples::validity)
        );
        assert_eq!(
            frame.basis(),
            frame.canonical().map(CanonicalZneSamples::basis)
        );
        assert_eq!(
            frame.target_sample_rate_hz(),
            frame.basis().map(|basis| basis.target_sample_rate_hz)
        );
        assert_eq!(
            frame.signal_group_delay_target_samples(),
            frame
                .basis()
                .map(|basis| basis.signal_group_delay_target_samples)
        );
        assert_eq!(
            frame.signal_group_delay_nanos(),
            frame.basis().map(|basis| basis.signal_group_delay_nanos)
        );
        assert_eq!(
            frame.summary().causal,
            frame.summary().component_coherence.causal
        );
        assert_eq!(
            frame.summary().experimental,
            frame.summary().component_coherence.experimental
        );
        assert_eq!(
            frame.summary().warning_capability,
            frame.summary().component_coherence.warning_capability
        );
        assert!(frame.summary().resampled_component_values_retained);
        assert!(frame.summary().canonical_values_retained);
        assert!(frame.summary().original_records_retained);
        assert!(!frame.summary().sample_values_displayed);
        assert!(!frame.summary().warning_capability);

        let statistics = pipeline.statistics();
        assert_eq!(statistics.emitted_frames, 1);
        assert_eq!(statistics.available_frames, 1);
        assert_eq!(statistics.unavailable_frames, 0);
        assert_eq!(statistics.hard_failures, 0);
        assert!(!statistics.poisoned);
        Ok(())
    }

    #[test]
    fn deadline_advance_emits_an_unavailable_typed_frame() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("CHN01")?;
        let waveform = source_waveform(100);
        let clock = manual_clock()?;
        let mut pipeline = DetectorInputPipeline::new(config(4_096)?);
        let record = normalized_record(&metadata, "CHN01", "HHZ", 0, &waveform, 1, "session-a")?;

        let result = pipeline.ingest(&record, &clock)?;
        assert!(result.frames().is_empty());
        clock.advance(DurationNanos::from_nanos(250_000_000))?;

        let (started, frames) = pipeline.advance_measured(&clock)?;
        assert_eq!(started, clock.now()?);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].canonical().is_none());
        assert_eq!(frames[0].summary().observation_wait_nanos, 250_000_000);
        assert_eq!(pipeline.statistics().unavailable_frames, 1);
        Ok(())
    }

    #[test]
    fn hard_mid_chain_failure_poisons_the_pipeline() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("CHN01")?;
        let waveform = source_waveform(200);
        let clock = manual_clock()?;
        let mut pipeline = DetectorInputPipeline::new(config(1)?);

        for (index, channel) in CHANNELS.into_iter().enumerate() {
            let record = normalized_record(
                &metadata,
                "CHN01",
                channel,
                0,
                &waveform,
                u64::try_from(index + 1)?,
                "session-a",
            )?;
            pipeline.ingest(&record, &clock)?;
            advance_one(&clock)?;
        }

        let error = pipeline
            .finish(&clock)
            .expect_err("orientation capacity must fail closed");
        assert!(matches!(error, DetectorInputPipelineError::Orientation(_)));
        assert!(pipeline.is_poisoned());
        assert_eq!(pipeline.statistics().hard_failures, 1);
        assert!(matches!(
            pipeline.finish(&clock),
            Err(DetectorInputPipelineError::Poisoned)
        ));
        Ok(())
    }

    #[test]
    fn processing_duration_uses_the_injected_monotonic_clock() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("CHN01")?;
        // One window's worth. ADR-0034 makes a two-hundred-sample record cover
        // two windows and so emit two frames, and this test is about what one
        // frame carries, not about how a record is cut.
        let waveform = source_waveform(100);
        let ingest_clock = manual_clock()?;
        let mut pipeline = DetectorInputPipeline::new(config(4_096)?);

        for (index, channel) in CHANNELS.into_iter().enumerate() {
            let record = normalized_record(
                &metadata,
                "CHN01",
                channel,
                0,
                &waveform,
                u64::try_from(index + 1)?,
                "session-a",
            )?;
            let result = pipeline.ingest(&record, &ingest_clock)?;
            assert!(result.frames().is_empty());
            advance_one(&ingest_clock)?;
        }

        let completion_clock = ScriptedClock::new(vec![reading(10)?, reading(17)?]);
        let (started, frames) = pipeline.finish_measured(&completion_clock)?;
        assert_eq!(started, reading(10)?);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].summary().processing_duration_nanos, 7);
        assert_eq!(
            frames[0].summary().processing_started_at_monotonic,
            MonotonicTimestamp::from_nanos(10)
        );
        assert_eq!(
            frames[0].summary().processing_completed_at_monotonic,
            MonotonicTimestamp::from_nanos(17)
        );
        Ok(())
    }

    #[test]
    fn backwards_completion_clock_poisons_the_pipeline() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("CHN01")?;
        let waveform = source_waveform(100);
        let clock = ScriptedClock::new(vec![reading(10)?, reading(9)?]);
        let mut pipeline = DetectorInputPipeline::new(config(4_096)?);
        let record = normalized_record(&metadata, "CHN01", "HHZ", 0, &waveform, 1, "session-a")?;

        let error = pipeline
            .ingest(&record, &clock)
            .expect_err("backwards completion time must fail closed");
        assert!(matches!(
            error,
            DetectorInputPipelineError::ProcessingClockMovedBackwards { .. }
        ));
        assert!(pipeline.is_poisoned());
        assert_eq!(pipeline.statistics().hard_failures, 1);
        Ok(())
    }

    #[test]
    fn completion_clock_failure_poisons_after_state_change() -> Result<(), Box<dyn Error>> {
        let metadata = snapshot("CHN01")?;
        let waveform = source_waveform(100);
        let clock = ScriptedClock::new(vec![reading(10)?]);
        let mut pipeline = DetectorInputPipeline::new(config(4_096)?);
        let record = normalized_record(&metadata, "CHN01", "HHZ", 0, &waveform, 1, "session-a")?;

        let error = pipeline
            .ingest(&record, &clock)
            .expect_err("missing completion reading must fail closed");
        assert!(matches!(error, DetectorInputPipelineError::Clock(_)));
        assert!(pipeline.is_poisoned());
        assert_eq!(pipeline.statistics().hard_failures, 1);
        Ok(())
    }
}
