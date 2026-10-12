//! Bounded exact transport ingestion for the experimental EEW platform.
//!
//! Complete wire frames remain authoritative. Protocol and waveform decoders
//! operate only after project-owned length, identity, and resource checks.

#![forbid(unsafe_code)]

mod bounded_https;
mod entity_tag;
mod error;
mod frame;
mod mseed;
mod sequence;
mod stationxml;
pub mod stp_phase;
mod transport;

pub use bounded_https::{
    BoundedHttpBodyFraming, BoundedHttpsAttempt, BoundedHttpsBodySink, BoundedHttpsClient,
    BoundedHttpsClientBuildError, BoundedHttpsEvidence, BoundedHttpsFailure,
    BoundedHttpsFailureClass, BoundedHttpsLimits, BoundedHttpsPhaseTiming,
    BoundedHttpsPhaseTimings, BoundedHttpsRequest, BoundedHttpsResponse, BoundedHttpsSinkError,
    BoundedHttpsStreamAttempt, BoundedHttpsStreamOutcome, sha256_lower_hex, utc_now_rfc3339,
    validate_bounded_https_request,
};
pub use entity_tag::{EntityTag, EntityTagAgreement};
pub use error::{FrameError, FrameReadError, MiniSeedError, SequenceError, StationXmlError};
pub use frame::{
    DEFAULT_MAX_SEEDLINK_FRAME_BYTES, DEFAULT_MAX_V4_PAYLOAD_BYTES, ExactSeedLinkFrame,
    FrameLimits, SeedLinkPayloadFormat, SeedLinkPayloadSubformat, SeedLinkProtocol,
    parse_exact_frame, read_exact_frame,
};
pub use mseed::{
    AdmittedMiniSeedRecord, DEFAULT_MAX_MINISEED_RECORD_BYTES, DEFAULT_MAX_MINISEED_SAMPLES,
    MINISEED_PROFILE_INSPECTION_IDENTITY, MiniSeed2ProfileFields, MiniSeedAdmissionProfile,
    MiniSeedByteOrder, MiniSeedEncoding, MiniSeedLimits, MiniSeedProfileInspection,
    MiniSeedSamples, MiniSeedTimingQuality, MiniSeedVersion,
    NORMALIZED_MINISEED_HEADER_PROFILE_IDENTITY, TimingPrecision, TimingPrecisionBasis,
    WaveformSourceIdentity, admit_miniseed, admit_miniseed_with_profile, admit_seedlink_waveform,
    admit_seedlink_waveform_with_profile, declared_record_length, inspect_miniseed_profile,
    normalized_miniseed_header_profile_sha256,
};
pub use sequence::{SequenceDisposition, SequenceTracker};
pub use stationxml::{
    ADMITTED_INSTRUMENT_RESPONSE_SCHEMA, AdmittedChannelEpoch, AdmittedInstrumentResponse,
    AdmittedInstrumentSensitivity, AdmittedPoleZero, AdmittedResponseDecimation,
    AdmittedResponseStage, AdmittedResponseStageGain, AdmittedResponseTransferFunction,
    AdmittedStationXmlSnapshot, CalibrationSupport, ChannelEpochCatalog, ChannelExclusionReason,
    ExcludedChannel, HARD_MAX_STATIONXML_DOCUMENT_BYTES, ResponseCoefficientTransferFunction,
    ResponseFirSymmetry, ResponsePoleZeroTransferFunction, ResponseTransferFunctionKind,
    StationXmlAdmissionConventions, StationXmlAdmissionProfile, StationXmlCounts,
    StationXmlLimitConfig, StationXmlLimits, StationXmlSnapshotProvenance, StationXmlSupportIssue,
    admit_stationxml,
};
pub use transport::{
    BoxedSeedLinkIo, ReconnectDecision, ReconnectPolicy, ReconnectSchedule, ResumeState,
    SeedLinkEndpoint, SeedLinkIo, SeedLinkServerGreeting, SeedLinkSession, SeedLinkSessionConfig,
    SeedLinkStationKey, SeedLinkStationSubscription, SeedLinkTransportError,
    SeedLinkTransportSecurity, TransportSecurityState, connect_seedlink, negotiate_seedlink_stream,
};
