//! Bounded orchestration, configuration, clocks, capture, and SeedLink acquisition.
//!
//! No earthquake detection, source estimation, alert policy, or warning
//! capability exists in this crate.

mod acquisition;
mod acquisition_application;
mod acquisition_continuity;
mod archive_ingest;
mod archive_replay;
#[cfg(test)]
mod archive_replay_tests;
mod bounded_response_equalizer;
mod capture_exposure_ingress;
mod capture_handoff;
mod capture_run;
mod capture_storage_topology;
mod capture_tee;
mod capture_tee_ingress;
mod capture_tee_reservation;
mod causal_filter;
mod causal_resampling;
#[cfg(test)]
mod chain_invariance_tests;
#[cfg(test)]
mod chain_reset_tests;
mod clock;
mod component_coherence;
mod components;
mod config;
mod coverage_frontier;
mod coverage_watermark;
#[cfg(test)]
mod coverage_watermark_tests;
mod decision_lifecycle;
mod decision_lifecycle_ledger;
mod detector_input;
#[cfg(test)]
mod detector_input_product_tests;
mod detector_input_timing;
mod development_capture;
mod development_stationxml;
mod digital_chain_profile;
mod digital_chain_target;
mod doctor;
mod event_lifecycle;
mod event_lifecycle_ledger;
mod fixture;
mod health;
mod health_aggregation;
#[cfg(test)]
mod incomplete_window_barrier_tests;
mod injected_acquisition_owner;
mod live_stationxml;
mod normalization;
mod ntp;
mod orientation_transform;
#[cfg(test)]
mod orientation_transform_tests;
mod pipeline;
mod qualified_count_detector_input;
mod raw_capture_activation;
#[cfg(test)]
mod record_ownership_tests;
mod replay;
mod response_correction;
mod rt0_control;
mod rt0_deletion;
mod rt0_format_v2_owner;
mod rt0_logging;
mod rt0_reference_host;
mod rt0_windows_host_verification;
mod runtime;
mod sample_grid;
mod seedlink_ingress;
pub mod station_coverage;
mod station_motion;
mod stationxml_refresh;
mod stationxml_store;
#[cfg(test)]
mod uncommitted_input_tests;
mod waveform_health;
mod wood_anderson;

pub use seedlink_ingress::{
    SeedLinkIngressAdmission, SeedLinkIngressConnection, SeedLinkIngressError,
};

pub use acquisition::{
    AcquisitionError, CaptureRunPolicySummary, DevelopmentCaptureContext, SeedLinkCaptureEvent,
    SeedLinkCaptureLimit, SeedLinkCaptureRunSafety, SeedLinkCaptureSummary,
    SeedLinkCaptureTermination, SeedLinkCarryover, VerifiedIntakeSummary, WaveformObservation,
    run_development_regional_seedlink_capture, run_development_regional_seedlink_capture_buffered,
    run_development_regional_seedlink_capture_buffered_with_carryover,
    run_development_regional_seedlink_capture_with_shadow, run_development_seedlink_capture,
    run_seedlink_capture,
};
pub use acquisition_application::{
    ACQUISITION_APPLICATION_DIAGNOSTIC_SCHEMA, ACQUISITION_APPLICATION_RESTART_INSPECTION_SCHEMA,
    ACQUISITION_APPLICATION_RESULT_SCHEMA, AcquisitionApplicationDiagnostic,
    AcquisitionApplicationDiagnosticReceipt, AcquisitionApplicationError,
    AcquisitionApplicationFailureCategory, AcquisitionApplicationFinalStatus,
    AcquisitionApplicationFinalizationSteps, AcquisitionApplicationInspectionFailure,
    AcquisitionApplicationRestartDisposition, AcquisitionApplicationRestartInspection,
    AcquisitionApplicationResult, InjectedAcquisitionApplicationOwner,
    MAX_ACQUISITION_APPLICATION_DIAGNOSTIC_BYTES, inspect_acquisition_application_restart,
    verify_acquisition_application_diagnostic_bytes,
};
pub use acquisition_continuity::{
    ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_SCHEMA, ACQUISITION_CONTINUITY_COMMIT_SCHEMA,
    ACQUISITION_CONTINUITY_FINALIZATION_SCHEMA, ACQUISITION_CONTINUITY_HUB_SUMMARY_SCHEMA,
    ACQUISITION_CONTINUITY_HUB_SUMMARY_SCHEMA_V1, ACQUISITION_CONTINUITY_INVALIDATION_SCHEMA,
    AcquisitionContinuityAcknowledgement, AcquisitionContinuityAcknowledgementOutcome,
    AcquisitionContinuityCommand, AcquisitionContinuityCommit, AcquisitionContinuityConsumer,
    AcquisitionContinuityConsumerFailure, AcquisitionContinuityConsumerKind,
    AcquisitionContinuityError, AcquisitionContinuityFinalization, AcquisitionContinuityFuture,
    AcquisitionContinuityHub, AcquisitionContinuityHubSummary, AcquisitionContinuityInvalidation,
    AcquisitionContinuityInvalidationCause,
    MAX_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS,
    MAX_ACQUISITION_CONTINUITY_CONSUMERS,
    MIN_ACQUISITION_CONTINUITY_ACKNOWLEDGEMENT_TIMEOUT_MILLIS,
};
pub use archive_ingest::{
    ArchiveCaptureOutcome, ArchiveIngestError, ArchiveOrigin, ArchiveRecordWalker,
    CapturedArchiveRecord, capture_archive_record, normalize_archive_record,
    normalize_verified_archive_record,
};
pub use archive_replay::{
    CAUSAL_ARCHIVE_REPLAY_CLOCK_IDENTITY, CAUSAL_ARCHIVE_REPLAY_IDENTITY,
    CAUSAL_ARCHIVE_REPLAY_ORDERING_IDENTITY, CAUSAL_ARCHIVE_REPLAY_SUMMARY_SCHEMA,
    CausalArchiveDetectorInputReplayResult, CausalArchiveDetectorInputReplaySummary,
    CausalArchiveReplayError, CausalArchiveReplayGroupOutputSummary, CausalArchiveReplayLimits,
    CausalArchiveReplayPlan, CausalArchiveReplayPlanSummary, CausalArchiveReplayScheduleEntry,
    MAX_CAUSAL_ARCHIVE_REPLAY_OUTPUT_FRAMES, MAX_CAUSAL_ARCHIVE_REPLAY_RECORDS,
    MAX_CAUSAL_ARCHIVE_REPLAY_SPAN_NANOS, plan_causal_archive_replay,
    run_causal_archive_detector_input_replay,
};
pub use bounded_response_equalizer::{
    BOUNDED_FULL_RESPONSE_DELAY_SEARCH_IDENTITY, BOUNDED_FULL_RESPONSE_EVALUATION_IDENTITY,
    BOUNDED_FULL_RESPONSE_EXTREMA_SEMANTICS, BOUNDED_FULL_RESPONSE_IDENTITY,
    BOUNDED_FULL_RESPONSE_NYQUIST_REGULARIZED_IDENTITY, BOUNDED_FULL_RESPONSE_REFERENCE_IDENTITY,
    BoundedFullResponseCorrectionDesign, BoundedResponseCorrectionRejection,
    BoundedResponseResolutionCheck, BoundedResponseValidation, FULL_RESPONSE_DESIGN_POINTS,
    FULL_RESPONSE_MAX_DELAY_ERROR_SECONDS, FULL_RESPONSE_MAX_DELAY_SPREAD_SECONDS,
    FULL_RESPONSE_MAX_FIR_GAIN, FULL_RESPONSE_MAX_FIR_L1, FULL_RESPONSE_MAX_MAGNITUDE_ERROR,
    FULL_RESPONSE_MAX_RESOLUTION_DELAY_DELTA_SECONDS, FULL_RESPONSE_MAX_RESOLUTION_MAGNITUDE_DELTA,
    FULL_RESPONSE_MAX_SOS, FULL_RESPONSE_MAX_TAPS, FULL_RESPONSE_MAX_TRANSIENT_GUARD_FRACTION,
    FULL_RESPONSE_MAX_TRANSIENT_TAIL_FRACTION, FULL_RESPONSE_MINIMUM_STARTUP_SECONDS,
    FULL_RESPONSE_NYQUIST_REGULARIZED_MAX_SOS, FULL_RESPONSE_RMS_MAGNITUDE_ERROR,
    FULL_RESPONSE_TARGET_DELAY_SAMPLES, FULL_RESPONSE_TARGET_HIGH_PASS_ORDER,
    FULL_RESPONSE_TARGET_LOW_PASS_ORDER, FULL_RESPONSE_TRANSIENT_GUARD_SAMPLES,
    FULL_RESPONSE_TRANSIENT_SAMPLES, FULL_RESPONSE_VALIDATION_POINTS,
    PdrFixedResponseCorrectionDesign, PdrResponseCoefficientError, PdrResponseCoefficients,
    ResponseRootKind,
};
pub use capture_exposure_ingress::{
    EXPOSURE_TRACKED_CAPTURE_ADMISSION_SCHEMA, EXPOSURE_TRACKED_CAPTURE_RESOLUTION_SCHEMA,
    EXPOSURE_TRACKED_CAPTURE_SHUTDOWN_SCHEMA, ExposureTrackedCaptureAdmission,
    ExposureTrackedCaptureConfiguration, ExposureTrackedCaptureError,
    ExposureTrackedCaptureResolution, ExposureTrackedCaptureShutdown,
    ExposureTrackedCaptureTeeIngress, minimum_acquisition_exposure_events,
};
pub use capture_handoff::{CaptureHandoffRefusal, VerifiedCaptureHandoff};
pub use capture_run::{
    CaptureCapacityState, CaptureRunPreflight, CaptureRunSafetyError, CaptureRunStopReason,
    CaptureStorageObservation, preflight_capture_run,
};
pub use capture_storage_topology::{
    CAPTURE_STORAGE_TOPOLOGY_SCHEMA, CAPTURE_STORAGE_TOPOLOGY_SCHEMA_V1,
    CaptureStorageTopologyDisposition, CaptureStorageTopologyError,
    InspectedCaptureStorageTopology, PreparedCaptureStorageTopology,
    inspect_capture_storage_topology, prepare_capture_storage_topology,
};
pub use capture_tee::{
    CAPTURE_TEE_ADMISSION_SCHEMA, CAPTURE_TEE_COMPLETION_SCHEMA, CAPTURE_TEE_SHUTDOWN_SCHEMA,
    CaptureTeeAdmission, CaptureTeeCompletion, CaptureTeeError, CaptureTeeOfferDisposition,
    CaptureTeePipeline, CaptureTeeShutdown, ExactPriorityCaptureVerifier,
    PriorityCaptureVerificationFailure, PriorityCaptureVerifier,
};
pub use capture_tee_ingress::{
    CaptureTeeBranchLoss, SINGLE_UNRESOLVED_CAPTURE_TEE_SHUTDOWN_SCHEMA,
    SingleUnresolvedCaptureTeeIngress, SingleUnresolvedCaptureTeeIngressError,
    SingleUnresolvedCaptureTeeShutdown,
};
pub use capture_tee_reservation::{
    MAX_RESERVED_CAPTURE_TEE_RECORDS, RESERVED_CAPTURE_TEE_ADMISSION_SCHEMA,
    RESERVED_CAPTURE_TEE_ADMISSION_SCHEMA_V2, RESERVED_CAPTURE_TEE_RESOLUTION_SCHEMA,
    RESERVED_CAPTURE_TEE_RESOLUTION_SCHEMA_V2, RESERVED_CAPTURE_TEE_SHUTDOWN_SCHEMA,
    RESERVED_CAPTURE_TEE_SHUTDOWN_SCHEMA_V2, RESERVED_CAPTURE_TEE_STORAGE_SCHEMA,
    RESERVED_CAPTURE_TEE_STORAGE_SCHEMA_V2, ReservedCaptureAuthorization, ReservedCaptureBudget,
    ReservedCaptureStopReason, ReservedCaptureStorageObservation,
    ReservedCaptureStorageObservationV2, ReservedCaptureTeeAdmission,
    ReservedCaptureTeeAdmissionV2, ReservedCaptureTeeError, ReservedCaptureTeeIngress,
    ReservedCaptureTeeResolution, ReservedCaptureTeeResolutionV2, ReservedCaptureTeeShutdown,
    ReservedCaptureTeeShutdownV2,
};
pub use causal_filter::{
    BUTTERWORTH_Q, CAUSAL_PASSBAND_FILTER_IDENTITY, CAUSAL_PASSBAND_REFERENCE_IDENTITY,
    CausalPassbandAnalyzer, CausalPassbandAvailability, CausalPassbandBasis, CausalPassbandChannel,
    CausalPassbandChannelSummary, CausalPassbandComponentWindow,
    CausalPassbandComponentWindowSummary, CausalPassbandConfig, CausalPassbandDesign,
    CausalPassbandError, CausalPassbandFrequencyResponse, CausalPassbandSamples,
    CausalPassbandStatistics, CausalPassbandStream, MAX_FILTER_CUTOFF_HZ,
    MAX_FILTER_SAMPLES_PER_RECORD, MAX_FILTER_WARMUP_NANOS, PASSBAND_LOOKAHEAD_SAMPLES,
    PASSBAND_SECTION_ORDER, PASSBAND_TOTAL_ORDER, PassbandContinuity, PassbandResetReason,
    PassbandUnavailableReason, PassbandValidity, SecondOrderSectionCoefficients,
    filter_contiguous_from_rest,
};
pub use causal_resampling::{
    CAUSAL_RESAMPLING_IDENTITY, CAUSAL_RESAMPLING_REFERENCE_IDENTITY, CausalResampledSamples,
    CausalResamplingAnalyzer, CausalResamplingAvailability, CausalResamplingBasis,
    CausalResamplingChannel, CausalResamplingChannelSummary, CausalResamplingComponentWindow,
    CausalResamplingComponentWindowSummary, CausalResamplingConfig, CausalResamplingDesign,
    CausalResamplingDesignSummary, CausalResamplingError, CausalResamplingFrequencyResponse,
    CausalResamplingStatistics, CausalResamplingValidity, MAX_RESAMPLING_DECIMATION_FACTOR,
    MAX_RESAMPLING_FILTER_TAPS, MAX_RESAMPLING_SAMPLES_PER_RECORD, MAX_RESAMPLING_TARGET_RATE_HZ,
    RESAMPLING_CUTOFF_FRACTION_OF_TARGET_NYQUIST, RESAMPLING_FILTER_HALF_LENGTH_TARGET_SAMPLES,
    RESAMPLING_LOOKAHEAD_SAMPLES, ResamplingContinuity, ResamplingResetReason,
    ResamplingUnavailableReason,
};
pub use clock::{Clock, ClockError, ClockReading, ManualClock, SystemClock};
pub use component_coherence::{
    COMPONENT_COHERENCE_BOUND_ROUNDOFF_TOLERANCE, COMPONENT_COHERENCE_IDENTITY,
    COMPONENT_COHERENCE_LOOKAHEAD_SAMPLES, COMPONENT_COHERENCE_NORMALIZED_CENTERED_ENERGY_FLOOR,
    COMPONENT_COHERENCE_REFERENCE_IDENTITY, ComponentCoherenceAnalyzer,
    ComponentCoherenceAvailability, ComponentCoherenceAxis, ComponentCoherenceConfig,
    ComponentCoherenceContinuity, ComponentCoherenceError, ComponentCoherenceInputSegmentSummary,
    ComponentCoherenceResetReason, ComponentCoherenceStatistics,
    ComponentCoherenceUnavailableReason, ComponentCoherenceUseRecommendation,
    ComponentCoherenceWindow, ComponentCoherenceWindowSummary, ComponentPairCorrelation,
    DEFAULT_COMPONENT_COHERENCE_ANALYSIS_WINDOW_SAMPLES,
    DEFAULT_COMPONENT_COHERENCE_MAX_TRACKED_GROUPS,
    DEFAULT_COMPONENT_COHERENCE_MINIMUM_VALID_SAMPLES, EARTHSCOPE_MUSTANG_CROSS_TALK_REFERENCE,
    MAX_COMPONENT_COHERENCE_ANALYSIS_WINDOW_SAMPLES, MAX_COMPONENT_COHERENCE_INPUT_VECTORS,
    MAX_COMPONENT_COHERENCE_TRACKED_GROUPS,
};
pub use components::{
    AssembledComponentWindow, AssembledComponentWindowSummary,
    COMPONENT_ORIENTATION_TOLERANCE_DEGREES, COVERAGE_WATERMARK_COMPONENT_WINDOW_IDENTITY,
    ClosedComponentPrefix, ComponentAssembler, ComponentAssemblyConfig, ComponentAssemblyError,
    ComponentAssemblyStatistics, ComponentBasis, ComponentChannelProcessingSummary,
    ComponentChannelWindow, ComponentEligibility, ComponentEmissionReason, ComponentGroupKey,
    ComponentGroupRetirement, ComponentIngestResult, ComponentInputDisposition,
    ComponentInputObservation, ComponentOrientationClass, ComponentProcessingResetReason,
    ComponentQualityReason, ComponentRecordSummary, ComponentReleasePolicy, ComponentSampleSlice,
    ComponentSliceBoundarySummary, ComponentSliceTimingObservation, ComponentTimingAlignment,
    ComponentWindowTimingBasis, DEFAULT_COMPONENT_REORDER_WINDOW_NANOS, DeclaredComponentTriplet,
    DeclaredVerticalChannel, MAX_COMPONENT_RECORDS_PER_WINDOW, MAX_COMPONENT_REORDER_WINDOW_NANOS,
    MetadataContinuity, RateContinuity, ResponseContinuity, SampleContinuity, SessionContinuity,
    TripletRelease, VerticalRelease, classify_component_orientation,
};
pub use config::{
    ACQUISITION_EXPOSURE_CHILD_IDENTITY, APPLICATION_DIAGNOSTICS_CHILD_IDENTITY, AppConfig,
    CAPTURE_RUN_LEDGER_CHILD_IDENTITY, ConfigError, ConfigValidationContext,
    DevelopmentSeedLinkFormat, MAX_CHANNEL_CAPACITY, MAX_CONFIGURATION_BYTES,
    MAX_QUEUED_PAYLOAD_BYTES, ValidatedCaptureExecutionMode, ValidatedCaptureIntegration,
    ValidatedCaptureRunPolicy, ValidatedCaptureStorageTopology, ValidatedConfig,
    ValidatedDevelopmentCapture, ValidatedLiveStationXmlActivation, ValidatedProvider,
    ValidatedReservedMultiInflightCapture, ValidatedSeedLinkProvider, find_repository_root,
};
pub use coverage_frontier::{
    BarrierReason, ComponentRole, CoverageFrontierSummary, CoverageFrontiers,
    EXPECTED_STREAM_REGISTRY_IDENTITY, ExpectedGroupIdentity, ExpectedStream, ExpectedStreamError,
    ExpectedStreamIdentity, ExpectedStreamRegistry, ExpectedStreamRegistrySummary,
    ExpectedStreamSummary, FrontierAdvance, FrontierError, GroupWatermarkSummary,
    MAX_EXPECTED_GROUPS, MAX_EXPECTED_STREAMS, StreamFrontierSummary, StreamFrontiers,
    StreamObservation,
};
pub use coverage_watermark::{
    COVERAGE_WATERMARK_REPLAY_IDENTITY, COVERAGE_WATERMARK_REPLAY_IDENTITY_V1,
    COVERAGE_WATERMARK_REPLAY_SUMMARY_SCHEMA, COVERAGE_WATERMARK_REPLAY_SUMMARY_SCHEMA_V1,
    COVERAGE_WATERMARK_REPLAY_SUMMARY_SCHEMA_V2, COVERAGE_WATERMARK_REPLAY_SUMMARY_SCHEMA_V3,
    CoverageBarrierReasonCount, CoverageContribution, CoverageGroupSummary, CoverageUnavailable,
    CoverageWatermarkError, CoverageWatermarkReplayResult, CoverageWatermarkReplaySummary,
    CoverageWatermarkStager, CoverageWindowDecision, CoverageWindowOutcome, MissingComponent,
    run_coverage_watermark_replay, run_coverage_watermark_replay_cancellable,
    run_coverage_watermark_replay_cancellable_with_laf_pdr_response,
    run_coverage_watermark_replay_cancellable_with_pdr_response,
};
pub use decision_lifecycle::{
    DECISION_LIFECYCLE_CHECKPOINT_SCHEMA, DECISION_LIFECYCLE_RECORD_SCHEMA, DecisionAction,
    DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleError,
    DecisionLifecycleLimits, DecisionLifecycleOwner, DecisionLifecycleRecord, DecisionLifecycleRef,
    DecisionLifecycleState, DecisionPolicyClass, DecisionRevisionCause, DecisionTargetRef,
    LifecycleDecisionId, MAX_DECISION_LIFECYCLE_CHECKPOINT_BYTES,
};
pub use decision_lifecycle_ledger::{
    DECISION_EVENT_BINDING_SCHEMA, DECISION_LIFECYCLE_CONTINUATION_SCHEMA,
    DECISION_LIFECYCLE_LEDGER_SCHEMA, DECISION_REFERENCE_CHAIN_CONTENT_SCHEMA,
    DECISION_REFERENCE_CONTENT_SCHEMA, DecisionEventBindingError, DecisionEventBindingLimits,
    DecisionEventBindingReport, DecisionEventBindingResult, DecisionEventBindingStatus,
    DecisionEventRevisionMatch, DecisionLifecycleCommitReceipt, DecisionLifecycleContinuationPlan,
    DecisionLifecycleLedger, DecisionLifecycleLedgerClient, DecisionLifecycleLedgerConfig,
    DecisionLifecycleLedgerError, DecisionLifecycleLedgerFlushBoundary,
    DecisionLifecycleLedgerHead, DecisionLifecycleLedgerLimits, DecisionLifecycleLedgerSnapshot,
    DecisionLifecycleLedgerWorker, DecisionLifecycleProducer, DecisionReferenceContentError,
    DecisionReferenceContentLimits, DecisionReferenceContentReport, DecisionReferenceContentResult,
    DecisionReferenceContentStatus, DecisionReferencePosition, DecisionReferenceRole,
    MAX_DECISION_LIFECYCLE_COMMIT_BYTES, MAX_DECISION_LIFECYCLE_JOURNALS,
};
pub use detector_input::{
    DETECTOR_INPUT_PIPELINE_IDENTITY, DetectorInputFrame, DetectorInputFrameSummary,
    DetectorInputIngestResult, DetectorInputPipeline, DetectorInputPipelineConfig,
    DetectorInputPipelineError, DetectorInputPipelineStatistics, ShadowDetectorInputFrame,
    ShadowDetectorInputPipeline,
};
pub use detector_input_timing::{
    DETECTOR_INPUT_TIMING_BREAKDOWN_IDENTITY, DetectorInputTimingBreakdown,
    DetectorInputTimingError,
};
pub use development_capture::{
    DEVELOPMENT_CAPTURE_DRAIN_TIMEOUT, DevelopmentCaptureError, DevelopmentCaptureObservations,
    DevelopmentCaptureResult, DevelopmentCaptureRun, DevelopmentStreamAdmission,
    DevelopmentStreamRow, DevelopmentStreamWitness, run_development_capture,
};
pub use development_stationxml::ValidatedDevelopmentStationXml;
pub use digital_chain_profile::{
    DIGITAL_CHAIN_EVALUATION_IDENTITY, DIGITAL_CHAIN_EXTREMA_SEMANTICS,
    DIGITAL_CHAIN_PROFILE_IDENTITY, DigitalChainProfile, DigitalChainRejection,
    DigitalChainResolutionCheck, DigitalChainStageProfile, DigitalChainTolerances,
    DigitalChainVerdict, EVALUATION_POINTS, MAX_DIGITAL_CHAIN_COEFFICIENTS,
    MAX_DIGITAL_CHAIN_COEFFICIENTS_PER_STAGE, MAX_DIGITAL_CHAIN_STAGES,
    MAX_RESOLUTION_DELAY_DELTA_SECONDS, MAX_RESOLUTION_MAGNITUDE_DELTA, RESOLUTION_CHECK_POINTS,
    assess_digital_chain, measure_digital_chain,
};
pub use digital_chain_target::{
    DigitalChainTarget, DigitalChainTargetRejection, EPOCH_BOUND_DIGITAL_CHAIN_ASSESSMENT_SCHEMA,
    EpochBoundDigitalChainAssessment, assess_epoch_bound_digital_chain,
};
pub use doctor::{BuildInfo, CheckStatus, DoctorCheck, DoctorReport, run_doctor};
pub use event_lifecycle::{
    EVENT_LIFECYCLE_CHECKPOINT_SCHEMA, EVENT_LIFECYCLE_RECORD_SCHEMA, EventBirth,
    EventLifecycleChange, EventLifecycleCommand, EventLifecycleError, EventLifecycleLimits,
    EventLifecycleOwner, EventLifecycleRecord, EventLifecycleRef, EventLifecycleState,
    EventReplacementKind, LifecycleEventId, MAX_EVENT_LIFECYCLE_CHECKPOINT_BYTES,
};
pub use event_lifecycle_ledger::{
    EVENT_LIFECYCLE_CONTINUATION_SCHEMA, EVENT_LIFECYCLE_LEDGER_SCHEMA,
    EventLifecycleCommitReceipt, EventLifecycleContinuationPlan, EventLifecycleLedger,
    EventLifecycleLedgerClient, EventLifecycleLedgerConfig, EventLifecycleLedgerError,
    EventLifecycleLedgerFlushBoundary, EventLifecycleLedgerHead, EventLifecycleLedgerLimits,
    EventLifecycleLedgerSnapshot, EventLifecycleLedgerWorker, EventLifecycleProducer,
    MAX_EVENT_LIFECYCLE_COMMIT_BYTES, MAX_EVENT_LIFECYCLE_JOURNALS,
};
pub use fixture::{
    FixtureCaptureResult, FixtureVerificationResult, build_fixture_record, run_fixture_capture,
    run_fixture_verify,
};
pub use health::{GroundworkHealth, HealthStatus};
pub use health_aggregation::{
    CommonModeCauseAttribution, ComponentCorrelationAggregationState,
    DEFAULT_HEALTH_AGGREGATION_FRESHNESS_NANOS,
    DEFAULT_HEALTH_AGGREGATION_MAX_DECLARED_DEPENDENCIES_PER_PATH,
    DEFAULT_HEALTH_AGGREGATION_MAX_DEPENDENCY_GROUPS,
    DEFAULT_HEALTH_AGGREGATION_MAX_REGISTERED_PATHS, DependencyHealthAggregateSummary,
    HealthDependencyIdentity, HealthExposureCounts, InfrastructureIndependenceAssessment,
    MAX_HEALTH_AGGREGATION_DECLARED_DEPENDENCIES_PER_PATH,
    MAX_HEALTH_AGGREGATION_DEPENDENCY_GROUPS, MAX_HEALTH_AGGREGATION_FRESHNESS_NANOS,
    MAX_HEALTH_AGGREGATION_REGISTERED_PATHS, MAX_SHARED_INFRASTRUCTURE_IDENTIFIER_BYTES,
    PhysicalStationHealthAggregateSummary, PhysicalStationIdentity, RegisteredStationPathExposure,
    RegisteredStationPathHealthSummary, STATION_PROVIDER_HEALTH_AGGREGATION_IDENTITY,
    SharedInfrastructureDependency, SharedInfrastructureDependencyKind, StationHealthRegistration,
    StationInstrumentPathIdentity, StationPathHealthObservationSummary,
    StationProviderHealthAggregationAnalyzer, StationProviderHealthAggregationConfig,
    StationProviderHealthAggregationError, StationProviderHealthAggregationSnapshot,
    StationProviderHealthAggregationStatistics, StationProviderHealthAggregationTrigger,
};
pub use injected_acquisition_owner::{
    INJECTED_ACQUISITION_COMMIT_SCHEMA, INJECTED_ACQUISITION_OWNER_SUMMARY_SCHEMA,
    INJECTED_ACQUISITION_OWNER_SUMMARY_SCHEMA_V1, INJECTED_ACQUISITION_OWNER_SUMMARY_SCHEMA_V2,
    InjectedAcquisitionCommit, InjectedAcquisitionConnectOutcome,
    InjectedAcquisitionConnectionRequest, InjectedAcquisitionFrame, InjectedAcquisitionFuture,
    InjectedAcquisitionOwner, InjectedAcquisitionOwnerError, InjectedAcquisitionOwnerSummary,
    InjectedAcquisitionProfile, InjectedAcquisitionReadOutcome, InjectedAcquisitionRejectedFrame,
    InjectedAcquisitionSession, InjectedAcquisitionSessionDescriptor, InjectedAcquisitionTransport,
    InjectedAcquisitionTransportFailure, InjectedAcquisitionTransportKind,
};
pub use live_stationxml::{
    LIVE_STATIONXML_PIN_SCHEMA, LIVE_STATIONXML_REGISTRY_IDENTITY, LIVE_STATIONXML_STATE_SCHEMA,
    LIVE_STATIONXML_TRANSITION_SCHEMA, LiveStationXmlActivationCause, LiveStationXmlActiveSummary,
    LiveStationXmlCandidateProvenanceSummary, LiveStationXmlFailureCategory,
    LiveStationXmlFailureSummary, LiveStationXmlFreshness, LiveStationXmlPin,
    LiveStationXmlPinOutcome, LiveStationXmlPinSummary, LiveStationXmlPinUnavailable,
    LiveStationXmlPinUnavailableReason, LiveStationXmlRegistry, LiveStationXmlRegistryConfig,
    LiveStationXmlRegistryError, LiveStationXmlStateSummary, LiveStationXmlTransition,
    LiveStationXmlTransitionOutcome, MAX_LIVE_STATIONXML_DOCUMENT_BYTES,
    MAX_LIVE_STATIONXML_REQUIRED_SOURCES, MAX_LIVE_STATIONXML_RETAINED_SNAPSHOTS,
    MAX_LIVE_STATIONXML_ROLLBACK_REASON_BYTES, MAX_LIVE_STATIONXML_SOURCE_URL_BYTES,
};
pub use normalization::{
    CaptureStateAtNormalization, InstrumentSensitivityBasis, JoinedChannelMetadata,
    MAX_SAMPLE_RATE_RELATIVE_ERROR, NonPhysicalReason, NormalizationError,
    NormalizedWaveformRecord, PhysicalSampleState, PhysicalSamples, PhysicalSummary, PhysicalUnit,
    PreparedRawInput, ResponseModelSummary, ResponseStageKindCounts, StationXmlSnapshotReference,
    WaveformNormalizationSummary, normalize_verified_seedlink_capture,
    normalize_verified_seedlink_capture_with_snapshot,
};
pub use ntp::{
    DEFAULT_NTP_SERVERS, DEFAULT_QUERY_TIMEOUT, DEFAULT_REFRESH_INTERVAL, DISABLE_NTP_ENV,
    NtpClock, NtpClockSnapshot, NtpMeasurement, select_consensus,
};
pub use orientation_transform::{
    CANONICAL_ORIENTATION_AXES, CANONICAL_ORIENTATION_IDENTITY,
    CANONICAL_ORIENTATION_REFERENCE_IDENTITY, CanonicalOrientationAnalyzer,
    CanonicalOrientationAvailability, CanonicalOrientationBasis,
    CanonicalOrientationComponentWindow, CanonicalOrientationComponentWindowSummary,
    CanonicalOrientationConfig, CanonicalOrientationDesign, CanonicalOrientationDesignSummary,
    CanonicalOrientationError, CanonicalOrientationInputBasis,
    CanonicalOrientationInputComponentSummary, CanonicalOrientationStatistics,
    CanonicalOrientationUnavailableReason, CanonicalOrientationValidity, CanonicalZneSamples,
    CanonicalZneVector, DEFAULT_MAXIMUM_ORIENTATION_CONDITION_NUMBER,
    DEFAULT_MINIMUM_ABSOLUTE_ORIENTATION_DETERMINANT, FDSN_STATIONXML_ORIENTATION_REFERENCE,
    MAX_ORIENTATION_SAMPLES_PER_AXIS, ORIENTATION_DIRECTION_COSINE_SNAP_TOLERANCE,
    ORIENTATION_LOOKAHEAD_SAMPLES, ORIENTATION_SOLVE_RELATIVE_RESIDUAL_TOLERANCE,
    OrientationInputRowHandedness, OrientationMetadataUncertainty,
    OrientationMetadataUncertaintyReason,
};
pub use pipeline::{
    GroundworkPipeline, InputPersistence, PipelineClient, PipelineError, PipelineErrorCategory,
    PreparedCaptureAttempt,
};
pub use qualified_count_detector_input::{
    EXP0018_QUALIFIED_PROFILE_6B91, EXP0018_QUALIFIED_PROFILE_8E93, EXP0018_QUALIFIED_PROFILE_21DA,
    EXP0018_QUALIFIED_PROFILE_85BB, EXP0018_QUALIFIED_PROFILE_9622, EXP0018_QUALIFIED_PROFILE_EBB1,
    EXP0018_QUALIFIED_PROFILE_IDS, PascCorrectionContinuity, QUALIFIED_COUNT_ANCHOR_IDENTITY,
    QUALIFIED_COUNT_ANCHORED_INPUT_IDENTITY, QUALIFIED_COUNT_DETECTOR_INPUT_IDENTITY,
    QUALIFIED_COUNT_DEVELOPMENT_INPUT_IDENTITY, QUALIFIED_COUNT_DEVELOPMENT_PROFILE_97,
    QUALIFIED_COUNT_HANDOFF_INPUT_IDENTITY, QUALIFIED_COUNT_HIGH_PASS_HZ,
    QUALIFIED_COUNT_LOOKAHEAD_SAMPLES, QUALIFIED_COUNT_LOW_PASS_HZ,
    QUALIFIED_COUNT_PASC_CORRECTION_HANDOFF_INPUT_IDENTITY,
    QUALIFIED_COUNT_PASC_CORRECTION_INPUT_IDENTITY, QUALIFIED_COUNT_PASC_SOURCE,
    QUALIFIED_COUNT_SAMPLE_RATE_HZ, QUALIFIED_COUNT_VALUE_DOMAIN, QUALIFIED_COUNT_WARMUP_NANOS,
    QUALIFIED_COUNT_WARMUP_SAMPLES, QualifiedCountAvailability, QualifiedCountContinuity,
    QualifiedCountDetectorInputAnalyzer, QualifiedCountDetectorInputConfig,
    QualifiedCountDetectorInputError, QualifiedCountDetectorInputFrame,
    QualifiedCountDetectorInputFrameSummary, QualifiedCountDetectorInputStatistics,
    QualifiedCountFirstSampleAnchor, QualifiedCountInitialization, QualifiedCountInputBasis,
    QualifiedCountResetReason, QualifiedCountSourceOwnership, QualifiedCountUnavailableReason,
    QualifiedCountValidity,
};
pub use raw_capture_activation::{
    ActivationBackupRule, ActivationClaimLimits, ActivationClock, ActivationEncryptionDisposition,
    ActivationEvidenceReference, ActivationFeed, ActivationFormats, ActivationGate,
    ActivationGateDecision, ActivationGateVerdict, ActivationHost, ActivationIdentity,
    ActivationLimits, ActivationOperations, ActivationReadinessLevel,
    ActivationRedistributionDisposition, ActivationReleaseStage, ActivationRetention,
    ActivationRetentionTier, ActivationReviewApproval, ActivationReviews, ActivationRights,
    ActivationSeedLinkProtocol, ActivationSoftware, ActivationSourceDocument, ActivationStopRules,
    ActivationTransportSecurity, MAX_ACTIVATION_COMMAND_ARGUMENTS,
    MAX_ACTIVATION_EVIDENCE_REFERENCES, MAX_ACTIVATION_FEED_SELECTIONS,
    MAX_RAW_CAPTURE_ACTIVATION_BYTES, RAW_CAPTURE_ACTIVATION_SCHEMA, RawCaptureActivation,
    RawCaptureActivationError, ValidatedRawCaptureActivation, verify_raw_capture_activation_bytes,
};
pub use replay::{
    CANONICAL_INPUT_LEDGER_SCHEMA, CanonicalInputDecision, CanonicalInputLedger,
    MAX_CANONICAL_LEDGER_BYTES, MAX_REPLAY_DECISIONS, MAX_REPLAY_DUPLICATE_COPIES,
    MAX_REPLAY_FAULT_PLAN_BYTES, MAX_REPLAY_FAULTS, MAX_REPLAY_RECORDS, MAX_REPLAY_SPAN_NANOS,
    MAX_REPLAY_SPEEDUP, REPLAY_FAULT_PLAN_SCHEMA, REPLAY_INPUT_ADAPTER, REPLAY_ORDERING_VERSION,
    REPLAY_PACING_VERSION, REPLAY_RESULT_SCHEMA, ReplayAction, ReplayCaptureReference,
    ReplayEmission, ReplayError, ReplayFault, ReplayFaultPlan, ReplayLimits, ReplayMode,
    ReplayOptions, ReplayRecordIdentity, ReplayResult, ReplaySchedule, ReplaySession,
    plan_capture_replay, read_canonical_input_ledger, read_replay_fault_plan,
    read_replay_fault_plan_file, verify_canonical_input_ledger, verify_canonical_input_ledger_file,
    verify_canonical_input_ledger_file_against_capture, write_canonical_input_ledger_file,
};
pub use response_correction::{
    CAUSAL_RESPONSE_CORRECTION_COMPENSATED_IDENTITY,
    CAUSAL_RESPONSE_CORRECTION_COMPLETE_ANCHOR_IDENTITY,
    CAUSAL_RESPONSE_CORRECTION_DELAY_SEARCH_IDENTITY, CAUSAL_RESPONSE_CORRECTION_IDENTITY,
    CAUSAL_RESPONSE_CORRECTION_NYQUIST_REGULARIZED_IDENTITY,
    CAUSAL_RESPONSE_CORRECTION_REFERENCE_IDENTITY, CausalResponseCorrectionAnalyzer,
    CausalResponseCorrectionAvailability, CausalResponseCorrectionBasis,
    CausalResponseCorrectionChannel, CausalResponseCorrectionChannelSummary,
    CausalResponseCorrectionComponentWindow, CausalResponseCorrectionComponentWindowSummary,
    CausalResponseCorrectionDesign, CausalResponseCorrectionError,
    CausalResponseCorrectionFrequencyResponse, CausalResponseCorrectionSamples,
    CausalResponseCorrectionStatistics, DEVELOPMENT_DISPLACEMENT_IDENTITY,
    DEVELOPMENT_DISPLACEMENT_WARMUP_NANOS, DisplacementStartup, InstrumentResponseGridError,
    MAX_CORRECTION_RESPONSE_STAGES, PDR_FIXED_SNAPSHOT_SHA256,
    RESPONSE_CORRECTION_LOOKAHEAD_SAMPLES, ResponseCorrectionContinuity,
    ResponseCorrectionImplementation, ResponseCorrectionProfile, ResponseCorrectionResetReason,
    ResponseCorrectionUnavailableReason, ResponseCorrectionValidity, ResponseDesignPreparation,
    ResponsePreparationCache, ResponseRoot,
};
pub use rt0_control::{
    MAX_RT0_CONTROL_ARTIFACT_BYTES, MAX_RT0_RAW_OBJECTS, MAX_RT0_RESULT_EVIDENCE_REFERENCES,
    PreparedRt0PrecontactAuthority, RT0_ACQUISITION_EXPOSURE_SCHEMA, RT0_BYTE_HISTOGRAM_BOUNDS,
    RT0_BYTE_HISTOGRAM_IDS, RT0_CAPTURE_RUN_LEDGER_SCHEMA, RT0_CLOCK_STATE_IDS,
    RT0_CONTROL_READER_SCHEMA, RT0_CONTROL_RECEIPT_SCHEMA, RT0_CONTROL_REGISTRATION_SCHEMA,
    RT0_COUNTER_IDS, RT0_DELETION_INTENT_FILE_SUFFIX, RT0_DELETION_INTENT_SCHEMA,
    RT0_DELETION_REGISTRATION_FILE_SUFFIX, RT0_DELETION_REGISTRATION_SCHEMA,
    RT0_DURATION_HISTOGRAM_BOUNDS, RT0_DURATION_HISTOGRAM_IDS, RT0_METRICS_SCHEMA,
    RT0_RESULT_REVISION_FILE_SUFFIX, RT0_RESULT_SCHEMA, RT0_RETENTION_TOMBSTONE_FILE_SUFFIX,
    RT0_RETENTION_TOMBSTONE_SCHEMA, RT0_REVOCATION_SCHEMA, RT0_SCALAR_IDS, Rt0ClaimLimits,
    Rt0ClockObservationMetric, Rt0ClockStateMetric, Rt0ConditionalDataAgeMetric,
    Rt0ContactAccounting, Rt0ControlArtifactKind, Rt0ControlArtifactReceipt,
    Rt0ControlArtifactWriter, Rt0ControlError, Rt0ControlRegistration, Rt0CounterMetric,
    Rt0DeletionDeadlineState, Rt0DeletionIntent, Rt0DeletionOutcome, Rt0DeletionOutcomeDisposition,
    Rt0DeletionReason, Rt0DeletionRegistration, Rt0HistogramMetric, Rt0MetricUnit, Rt0Metrics,
    Rt0RawObjectKind, Rt0RawObjectReference, Rt0Result, Rt0ResultStatus, Rt0RetentionTombstone,
    Rt0Revocation, Rt0RevocationActorRole, Rt0RuntimeBinding, Rt0ScalarMetric, Rt0StopReason,
    Rt0StorageRootIdentities, ValidatedRt0Artifact, ValidatedRt0ControlRegistration,
    ValidatedRt0DeletionIntent, ValidatedRt0DeletionRegistration, ValidatedRt0Result,
    ValidatedRt0RetentionTombstone, ValidatedRt0Revocation, prepare_rt0_control_registration,
    prepare_rt0_deletion_intent, prepare_rt0_deletion_registration,
    prepare_rt0_precontact_authority, prepare_rt0_result, prepare_rt0_retention_tombstone,
    prepare_rt0_revocation, rt0_raw_inventory_sha256, verify_rt0_control_registration_bytes,
    verify_rt0_deletion_intent_bytes, verify_rt0_deletion_registration_bytes,
    verify_rt0_result_bytes, verify_rt0_retention_tombstone_bytes, verify_rt0_revocation_bytes,
};
pub use rt0_deletion::{
    MAX_RT0_DELETION_EVIDENCE_OBJECTS, RT0_DELETION_EXECUTOR_IDENTITY, Rt0DeletionExecutionReceipt,
    Rt0DeletionExecutor, Rt0DeletionExecutorError,
};
pub use rt0_format_v2_owner::{
    PreparedRt0FormatV2Owner, Rt0FormatV2OwnerError, prepare_rt0_format_v2_owner,
};
pub use rt0_logging::{
    MAX_RT0_ORDINARY_LOG_EVENT_BYTES, MAX_RT0_ORDINARY_LOG_EVENTS,
    MAX_RT0_ORDINARY_LOG_RETENTION_SECONDS, MAX_RT0_ORDINARY_LOG_TOTAL_BYTES,
    RT0_ORDINARY_LOG_ALLOWED_FIELDS, Rt0OrdinaryLogClockHealth, Rt0OrdinaryLogEmitter,
    Rt0OrdinaryLogError, Rt0OrdinaryLogFailureCategory, Rt0OrdinaryLogMeasure,
    Rt0OrdinaryLogObservation, Rt0OrdinaryLogSchemaId, Rt0OrdinaryLogSink,
    Rt0OrdinaryLogSinkFailure, Rt0OrdinaryLogState, Rt0OrdinaryLogStatus,
    ValidatedRt0OrdinaryLogContext, ValidatedRt0OrdinaryLogEvent,
    ValidatedRt0OrdinaryLogSinkRegistration, prepare_rt0_ordinary_log_context,
    prepare_rt0_ordinary_log_sink_registration, verify_rt0_ordinary_log_event_bytes,
};
pub use rt0_reference_host::{
    MAX_RT0_REFERENCE_HOST_ARTIFACT_BYTES, MAX_RT0_REFERENCE_HOST_OBSERVATIONS,
    MAX_RT0_REFERENCE_HOST_PROBE_RESULT_BYTES, PreparedRt0ReferenceHostBoundary,
    RT0_REFERENCE_CLOCK_PROFILE_SCHEMA, RT0_REFERENCE_HOST_OBSERVATION_SCHEMA,
    RT0_REFERENCE_HOST_PROBE_RESULT_SCHEMA, RT0_REFERENCE_HOST_PROFILE_SCHEMA,
    RT0_REFERENCE_HOST_ROLE_IDS, Rt0ClockMonitorStatus, Rt0ReferenceClockObservation,
    Rt0ReferenceClockProfile, Rt0ReferenceHostAssessment, Rt0ReferenceHostError,
    Rt0ReferenceHostNoGoReason, Rt0ReferenceHostObservation, Rt0ReferenceHostProbeDisposition,
    Rt0ReferenceHostProbeFailure, Rt0ReferenceHostProbeResult, Rt0ReferenceHostProfile,
    Rt0ReferenceHostVerdict, Rt0ReferenceRootObservation, Rt0ReferenceRootProfile,
    Rt0ReferenceStorageRoot, ValidatedRt0ReferenceClockProfile,
    ValidatedRt0ReferenceHostObservation, ValidatedRt0ReferenceHostProbeResult,
    ValidatedRt0ReferenceHostProfile, assess_rt0_reference_host,
    prepare_rt0_reference_clock_profile, prepare_rt0_reference_host_boundary,
    prepare_rt0_reference_host_observation, prepare_rt0_reference_host_probe_result,
    prepare_rt0_reference_host_profile, verify_rt0_reference_clock_profile_bytes,
    verify_rt0_reference_host_observation_bytes, verify_rt0_reference_host_probe_result_bytes,
    verify_rt0_reference_host_profile_bytes,
};
pub use rt0_windows_host_verification::{
    MAX_RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_BYTES,
    MAX_RT0_WINDOWS_HOST_VERIFICATION_RESULT_BYTES,
    RT0_WINDOWS_HOST_VERIFICATION_OBSERVATION_SCHEMA,
    RT0_WINDOWS_HOST_VERIFICATION_REGISTRATION_SCHEMA, RT0_WINDOWS_HOST_VERIFICATION_RESULT_SCHEMA,
    Rt0WindowsAclVerificationBackend, Rt0WindowsBackupInventoryBackend,
    Rt0WindowsClockMonitorBackend, Rt0WindowsDirectoryFlushBackend,
    Rt0WindowsHostVerificationAssessment, Rt0WindowsHostVerificationDisposition,
    Rt0WindowsHostVerificationError, Rt0WindowsHostVerificationNoGoReason,
    Rt0WindowsHostVerificationObservation, Rt0WindowsHostVerificationProbeFailure,
    Rt0WindowsHostVerificationRegistration, Rt0WindowsHostVerificationResult,
    Rt0WindowsHostVerificationVerdict, Rt0WindowsIndexingBackend, Rt0WindowsSyncInventoryBackend,
    ValidatedRt0WindowsHostVerificationObservation,
    ValidatedRt0WindowsHostVerificationRegistration, ValidatedRt0WindowsHostVerificationResult,
    assess_rt0_windows_host_verification, prepare_rt0_windows_host_verification_observation,
    prepare_rt0_windows_host_verification_registration,
    prepare_rt0_windows_host_verification_result,
    verify_rt0_windows_host_verification_observation_bytes,
    verify_rt0_windows_host_verification_registration_bytes,
    verify_rt0_windows_host_verification_result_bytes,
};
pub use runtime::{GROUNDWORK_ASYNC_WORKER_THREADS, build_groundwork_runtime};
pub use sample_grid::{
    GridSampleRate, MAX_SAMPLE_RATE_HZ, SampleGrid, SampleGridError, SampleSpan,
    WINDOW_DURATION_NANOS, WindowCoverage, WindowIndex,
};
pub use station_motion::{
    MAX_RECENT_VERTICAL_WINDOWS, MOTION_SAMPLE_RATE_HZ, MotionPeaks, MotionReset,
    MotionUnavailable, STATION_MOTION_IDENTITY, StationMotionError, StationMotionFrame,
    StationMotionObserver, VERTICAL_MOTION_IDENTITY, VerticalLaneCounters, VerticalLaneError,
    VerticalMotionFrame, VerticalMotionLane, VerticalMotionObserver, VerticalMotionUnavailable,
    VerticalMotionWindow, VerticalWindowMotion, WindowMotion,
};
pub use stationxml_refresh::{
    LIVE_STATIONXML_ACCEPT_ENCODING, LIVE_STATIONXML_MEDIA_TYPE,
    LIVE_STATIONXML_RETRIEVAL_ADAPTER_IDENTITY, LIVE_STATIONXML_RETRIEVAL_ATTEMPT_SCHEMA,
    LiveStationXmlAttemptTransport, LiveStationXmlRefreshController, LiveStationXmlRefreshError,
    LiveStationXmlRefreshResult, LiveStationXmlResponseEvidenceSummary,
    LiveStationXmlRetrievalAdapterOutcome, LiveStationXmlRetrievalAttemptEvidence,
    LiveStationXmlRetrievalLimits, LiveStationXmlRetrievalProfile,
    LiveStationXmlTransportEvidenceSummary, LiveStationXmlTransportFailureSummary,
    LiveStationXmlTransportKind, MAX_LIVE_STATIONXML_RESPONSE_HEADER_BYTES,
    MAX_LIVE_STATIONXML_RESPONSE_HEADER_FIELDS, MAX_LIVE_STATIONXML_STALL_TIMEOUT_NANOS,
    MAX_LIVE_STATIONXML_TOTAL_TIMEOUT_NANOS, MAX_LIVE_STATIONXML_USER_AGENT_BYTES,
};
pub use stationxml_store::{
    FilesystemStationXmlStore, MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES,
    MAX_STATIONXML_STORE_SNAPSHOTS, MAX_STATIONXML_STORE_TRANSITIONS,
    MAX_STATIONXML_TRANSITION_RECORD_BYTES, STATIONXML_RETRIEVAL_TRANSITION_RECORD_SCHEMA,
    STATIONXML_SNAPSHOT_MANIFEST_SCHEMA, STATIONXML_SNAPSHOT_RECEIPT_SCHEMA,
    STATIONXML_STORE_VERIFICATION_SCHEMA, STATIONXML_TRANSITION_RECEIPT_SCHEMA,
    STATIONXML_TRANSITION_RECORD_SCHEMA, StationXmlImmutableWriteDisposition,
    StationXmlSnapshotReceipt, StationXmlStoreError, StationXmlStoreLimits,
    StationXmlStoreVerificationSummary, StationXmlTransitionReceipt,
    VerifiedStoredStationXmlSnapshot, VerifiedStoredStationXmlTransition,
    verify_stationxml_snapshot_bytes, verify_stationxml_transition_bytes,
};
pub use waveform_health::{
    CausalNoiseState, CausalSpikeAssessment, ChannelWaveformHealthSummary,
    DEFAULT_CLIPPING_MIN_DURATION_NANOS, DEFAULT_NOISE_ADAPTATION_LIMIT_RATIO,
    DEFAULT_NOISE_BASELINE_MAX_RECORDS, DEFAULT_NOISE_BASELINE_MIN_RECORDS,
    DEFAULT_NOISE_ELEVATED_RATIO, DEFAULT_NOISE_QUIET_RATIO, DEFAULT_NOISE_WARMUP_DURATION_NANOS,
    DEFAULT_SPIKE_MAD_MULTIPLIER, DEFAULT_SPIKE_MAX_DURATION_NANOS,
    DEFAULT_SPIKE_WINDOW_DURATION_NANOS, DEFAULT_STUCK_MIN_DURATION_NANOS,
    DataQualityFlagAssessment, DataQualityFlagState, EncodingRailAssessment, EncodingRailBasis,
    HealthAssessedComponentWindowSummary, HealthContinuity, HealthResetReason,
    HealthUseRecommendation, MAX_SPIKE_WINDOW_SAMPLES, NoiseUnavailableReason,
    RailUnavailableReason, RepeatedRailAssessment, StationWaveformHealthSummary, StuckAssessment,
    WAVEFORM_HEALTH_ANALYZER_IDENTITY, WaveformHealthAnalyzer, WaveformHealthAvailability,
    WaveformHealthConfig, WaveformHealthError, WaveformHealthLevel, WaveformHealthReason,
    WaveformHealthStatistics, WaveformHealthUnavailableReason,
};

/// Stable machine-readable identifier for the currently authorized release stage.
pub const RELEASE_STAGE_ID: &str = "r0_offline_research";

/// Human-readable label for the currently authorized release stage.
pub const RELEASE_STAGE_LABEL: &str = "R0 - offline research";

pub use wood_anderson::{
    WOOD_ANDERSON_HISTORY, WOOD_ANDERSON_ID, WoodAndersonFrame, WoodAndersonObserver,
};
