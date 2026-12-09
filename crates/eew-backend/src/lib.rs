//! The headless authoritative backend.
//!
//! One process owns the scientific state: the product store, the revision
//! journal, the replay clock, and the command surface. A client connects,
//! receives a coherent snapshot, and follows ordered deltas. It does not
//! compute products, and it does not advance scientific time.
//!
//! The bundled scenario lives here rather than in the console. That is most of
//! the point of the cutover: a console that could build its own products would
//! be a second producer that happens to agree with the backend, and the day it
//! stopped agreeing nothing would say so.
//!
//! # Claim boundary
//!
//! Nothing this backend publishes is a warning. The bundled scenario is a
//! synthetic fixture, every product it emits says so, and every snapshot
//! carries the qualification.

pub mod archive;
pub mod decision;
pub mod demo_session;
pub mod demo_stations;
pub mod detection;
pub mod diagnostics;
pub mod execution;
pub mod external_phase;
pub mod feed;
pub mod frame;
pub mod historical;
pub mod lifecycle;
pub mod live_station;
pub mod local_endpoint;
pub mod nowcast;
pub mod post_event;
mod preparation;
mod publication;
pub mod reconstruction;
mod replay_schedule;
pub mod scenario;
pub mod service;
pub mod session;
pub mod site;
pub mod source;
pub mod station_motion;
pub mod waveform;

use eew_protocol::{BackendPublicationError, IdentityError, JournalError, OpaqueId, StoreError};

pub use archive::{ArchiveRead, MAX_RECORDS_PER_OBJECT, read_session};
pub use diagnostics::{
    DIAGNOSTIC_BUNDLE_SCHEMA, DIAGNOSTIC_BUNDLE_SCHEMA_V1, DiagnosticBundle, REDACTION_STATEMENT,
    RedactedFile, RedactedSession, bundle,
};
pub use feed::{
    ClockQuality, FEED_HEALTH_SCHEMA, FeedHealth, LatencyBasis, LatencyDecomposition, LinkState,
    SourceKind, StationCensus,
};
pub use frame::{DEFAULT_MAX_FRAME_BYTES, FrameError, read_frame, write_frame};
pub use historical::{
    ExternalReference, FileReference, HISTORICAL_EXPECTED_STREAM_REGISTRY_SCHEMA,
    HISTORICAL_SESSION_SCHEMA, HISTORICAL_SESSION_SCHEMA_V1, HISTORICAL_SESSION_SCHEMA_V3,
    HISTORICAL_SESSION_SCHEMA_V4, HISTORICAL_SESSION_SCHEMA_V5, HISTORICAL_SESSION_SCHEMA_V6,
    HistoricalComponentRole, HistoricalExpectedStream, HistoricalExpectedStreamRegistry,
    HistoricalSession, HistoricalStationProcessing, HistoricalStreamRequirement,
    HistoricalTimingBasis, ReferenceKind, ScientificRegistryError, VerifiedFile, VerifiedSession,
};
pub use scenario::{BundledScenario, DURATION_NS, EVIDENCE_CLASS, NAME, ScheduledProduct};
pub use service::{
    BackendService, CLOCK_UNCERTAINTY_NS, CommandOutcome, QUALIFICATION, RetentionStats,
};
pub use session::{ClientSession, Served, SessionError, client_hello};
pub use site::{
    MAX_SITE_REGISTRY_BYTES, SITE_REGISTRY_SCHEMA, SiteRegistry, SiteRegistryError,
    site_product_envelopes,
};
pub use waveform::{
    AppliedDisplayFilter, AppliedRatio, DISPLAY_FILTER_PREROLL_NANOS, DISPLAY_FILTER_WARMUP_NANOS,
    DisplayFilter, ENVELOPE_METHOD, EnvelopeColumn, GapSpan, MAX_VIEWPORT_POINTS, RATIO_HOLD,
    RATIO_LONG_WINDOW_NANOS, RATIO_METHOD, RATIO_SHORT_WINDOW_NANOS, RATIO_UNITS, Reduction,
    Representation, SampleRun, ViewportError, ViewportRequest, WAVEFORM_VIEWPORT_SCHEMA,
    WaveformViewport, build_viewport,
};

/// Why the backend could not do something.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum BackendError {
    #[error("prepared publication refused: {reason}")]
    Publication { reason: String },
    #[error("historical preparation cancelled; no partial result admitted")]
    PreparationCancelled,
    #[error("development station processing: {reason}")]
    DevelopmentStation { reason: String },
    #[error("development source track resource refusal: {reason}")]
    DevelopmentSourceCapacity { reason: String },
    #[error("development direct motion track resource refusal: {reason}")]
    DevelopmentDirectMotionCapacity { reason: String },
    #[error("development direct motion inputs reached their lease during projection")]
    DevelopmentDirectMotionLeaseExpired {
        checked: eew_core::ClockReading,
        completed: eew_core::ClockReading,
        expiry: eew_domain::MonotonicTimestamp,
    },
    #[error("replay reconstruction: {reason}")]
    Reconstruction { reason: String },
    #[error("the bundled scenario could not build its {part}")]
    ScenarioUnavailable { part: &'static str },
    #[error("{path} could not be read: {reason}")]
    ArchiveUnreadable { path: String, reason: String },
    #[error("verified bytes for {path} were already consumed")]
    VerifiedBytesConsumed { path: String },
    #[error("{path} declared {declared} but contains {observed}")]
    ArchiveSourceMismatch {
        path: String,
        declared: String,
        observed: String,
    },
    #[error("the verified archive contains no admitted samples for {canonical_source}")]
    ArchiveChannelEmpty { canonical_source: String },
    #[error("the verified historical session became invalid: {reason}")]
    HistoricalSessionInvalid { reason: String },
    #[error("identity: {0}")]
    Identity(#[from] IdentityError),
    #[error("journal: {0}")]
    Journal(#[from] JournalError),
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("monitored site: {0}")]
    Site(#[from] SiteRegistryError),
    #[error("backend publication clock: {0}")]
    PublicationClock(#[from] eew_core::ClockError),
    #[error("backend publication contract: {0}")]
    BackendPublication(#[from] BackendPublicationError),
    #[error(
        "backend publication monotonic clock moved backwards from {previous_nanos} ns to {observed_nanos} ns"
    )]
    PublicationClockMovedBackwards {
        previous_nanos: u64,
        observed_nanos: u64,
    },
    #[error("backend publication clock gate unavailable")]
    PublicationGateUnavailable,
    #[error("backend replay clock: {0}")]
    ReplayClock(eew_core::ClockError),
    #[error(
        "backend replay monotonic clock moved backwards from {previous_nanos} ns to {observed_nanos} ns"
    )]
    ReplayClockMovedBackwards {
        previous_nanos: u64,
        observed_nanos: u64,
    },
    #[error("stream epoch generation exhausted")]
    StreamEpochExhausted,
    #[error("lifecycle: {reason}")]
    Lifecycle { reason: String },
    #[error("decision lifecycle: {reason}")]
    Decision { reason: String },
    #[error("lifecycle publication exceeds the configured message/product bounds")]
    LifecyclePublicationBound,
}

impl From<crate::lifecycle::BackendLifecycleError> for BackendError {
    fn from(error: crate::lifecycle::BackendLifecycleError) -> Self {
        Self::Lifecycle {
            reason: error.to_string(),
        }
    }
}

impl From<crate::decision::BackendDecisionError> for BackendError {
    fn from(error: crate::decision::BackendDecisionError) -> Self {
        Self::Decision {
            reason: error.to_string(),
        }
    }
}

/// Builds one protocol identifier, naming the field for the error.
///
/// # Errors
///
/// Returns [`BackendError::Identity`] when the value is not a usable
/// identifier.
pub fn identity(value: &str) -> Result<OpaqueId, BackendError> {
    Ok(OpaqueId::new("backend identifier", value)?)
}

#[cfg(test)]
pub(crate) mod test_support {
    use eew_protocol::{BuildIdentity, Limits, ProducerIdentity, ProtocolTimestamp, Sha256Hex};

    pub fn origin() -> ProtocolTimestamp {
        ProtocolTimestamp::parse("2026-08-20T00:00:00Z").expect("a valid fixture instant")
    }

    pub fn producer() -> ProducerIdentity {
        ProducerIdentity {
            component: "eew-backend".to_owned(),
            build: BuildIdentity {
                build_id: super::identity("build.test").expect("valid"),
                commit_sha: "0".repeat(40),
                version: "0.1.0-dev".to_owned(),
                target: "x86_64-pc-windows-msvc".to_owned(),
                dirty: false,
            },
            configuration_sha256: Sha256Hex::parse(&"0".repeat(64)).expect("valid digest"),
        }
    }

    pub const fn limits() -> Limits {
        Limits {
            maximum_message_bytes: 16_777_216,
            maximum_snapshot_products: 10_000,
            maximum_delta_changes: 1_024,
            maximum_waveform_viewport_samples: 262_144,
            journal_capacity: 100_000,
            maximum_monitored_sites: 32,
        }
    }
}
