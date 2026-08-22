//! The expected-stream registry and the two frontiers ADR-0041 requires.
//!
//! ADR-0040 replay decides a component window when a wall-clock deadline
//! expires. That is the right rule for a live feed and the wrong one for an
//! archive, where a record becomes available only at its own end and unrelated
//! streams end at unrelated instants. The successor decides a window when
//! coverage proves it decidable instead, and this module owns the two pieces of
//! state that make "decidable" a fact rather than a guess.
//!
//! ## Why a declared registry rather than observed streams
//!
//! A stager that learns which streams exist by watching them arrive cannot
//! distinguish "this station has two components" from "the third component's
//! first record has not arrived yet". It would decide the window either way,
//! and the second case is a silently truncated station. ADR-0041 decision 3
//! therefore requires the caller to declare the expected streams before
//! execution: runtime arrival order and channel suffix can neither create nor
//! remove a dependency.
//!
//! ## Why two frontiers rather than one
//!
//! `observed_through` answers "how far has this stream been *decided* about",
//! and it advances on coverage *and* on typed barriers, because a proven gap is
//! knowledge. `contiguous_coverage_through` answers "how far is every exact
//! sample available on one compatible grid", and it advances only on coverage
//! that abuts what came before.
//!
//! Collapsing them into one frontier loses one of the two questions. A single
//! frontier that stops at a gap stalls the run forever; a single frontier that
//! advances through a gap declares the missing samples present. The pair says
//! "decided through here, complete through there", which is what ADR-0041
//! decision 5 needs to emit a coverage-ready window for one interval and typed
//! unavailability for the next.
//!
//! ## What this module does not do
//!
//! It holds no samples and copies no payload. It knows sample *times* and
//! nothing about sample values, so no summary it emits can leak a private
//! waveform. It also decides nothing: it answers questions, and
//! [`crate::CoverageWatermarkStager`] makes the decisions.

use std::collections::{BTreeMap, BTreeSet};

use eew_domain::{ContentHash, UtcTimestamp};
use eew_ingest::TimingPrecisionBasis;
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Stable identity of the registry contract.
pub const EXPECTED_STREAM_REGISTRY_IDENTITY: &str = "eew.coverage-watermark.expected-streams/1";

/// Compiled ceiling on declared streams in one execution.
pub const MAX_EXPECTED_STREAMS: usize = 64;
/// Compiled ceiling on declared component groups in one execution.
pub const MAX_EXPECTED_GROUPS: usize = 24;

/// The part a stream plays in its component group.
///
/// Declared rather than derived from the channel suffix. A suffix-derived role
/// would let a renamed or unexpected channel silently become the vertical, and
/// ADR-0041 decision 3 rules that out. It also gives a missing component a name:
/// "the vertical never arrived" is actionable and "a stream is missing" is not.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentRole {
    Vertical,
    NorthHorizontal,
    EastHorizontal,
}

impl ComponentRole {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vertical => "vertical",
            Self::NorthHorizontal => "north_horizontal",
            Self::EastHorizontal => "east_horizontal",
        }
    }
}

/// Session-independent FDSN identity of one expected stream.
///
/// Deliberately not the provider/endpoint/session identity the transport uses.
/// The same stream replayed from a second capture session is the same expected
/// stream, and a registry keyed on the session would have to be rewritten every
/// time the capture was repeated.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ExpectedStreamIdentity {
    network: String,
    station: String,
    location: String,
    channel: String,
}

impl ExpectedStreamIdentity {
    /// # Errors
    ///
    /// Returns [`ExpectedStreamError`] when a field is not a legal FDSN code.
    pub fn new(
        network: &str,
        station: &str,
        location: &str,
        channel: &str,
    ) -> Result<Self, ExpectedStreamError> {
        check_code("network", network, 1, 2)?;
        check_code("station", station, 1, 5)?;
        // An empty location is the FDSN "--" convention and is legal.
        check_code("location", location, 0, 2)?;
        check_code("channel", channel, 3, 3)?;
        Ok(Self {
            network: network.to_owned(),
            station: station.to_owned(),
            location: location.to_owned(),
            channel: channel.to_owned(),
        })
    }

    #[must_use]
    pub fn network(&self) -> &str {
        &self.network
    }

    #[must_use]
    pub fn station(&self) -> &str {
        &self.station
    }

    #[must_use]
    pub fn location(&self) -> &str {
        &self.location
    }

    #[must_use]
    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// `NET.STA.LOC.CHA`, with an empty location written as two dashes.
    #[must_use]
    pub fn fdsn(&self) -> String {
        let location = if self.location.is_empty() {
            "--"
        } else {
            &self.location
        };
        format!(
            "{}.{}.{}.{}",
            self.network, self.station, location, self.channel
        )
    }

    /// The group this stream belongs to, by construction rather than by lookup.
    #[must_use]
    pub fn group(&self) -> ExpectedGroupIdentity {
        ExpectedGroupIdentity {
            network: self.network.clone(),
            station: self.station.clone(),
            location: self.location.clone(),
            // A three-character channel code is checked on construction, so the
            // first two characters exist.
            channel_family: self.channel.chars().take(2).collect(),
        }
    }
}

/// Session-independent identity of one component group.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub struct ExpectedGroupIdentity {
    network: String,
    station: String,
    location: String,
    channel_family: String,
}

impl ExpectedGroupIdentity {
    #[must_use]
    pub fn network(&self) -> &str {
        &self.network
    }

    #[must_use]
    pub fn station(&self) -> &str {
        &self.station
    }

    #[must_use]
    pub fn location(&self) -> &str {
        &self.location
    }

    #[must_use]
    pub fn channel_family(&self) -> &str {
        &self.channel_family
    }

    /// `NET.STA.LOC.CF`, with an empty location written as two dashes.
    #[must_use]
    pub fn label(&self) -> String {
        let location = if self.location.is_empty() {
            "--"
        } else {
            &self.location
        };
        format!(
            "{}.{}.{}.{}",
            self.network, self.station, location, self.channel_family
        )
    }
}

/// One declared expectation, complete enough to detect an incompatible record.
///
/// The rate, phase, timing basis, snapshot and epoch are declared, not learned,
/// for the same reason the identity is: a stream that changes any of them mid
/// run has produced a barrier, and a stager that adopted the new value would
/// record the change as normal operation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExpectedStream {
    pub identity: ExpectedStreamIdentity,
    pub role: ComponentRole,
    pub metadata_snapshot_sha256: ContentHash,
    /// Exact admitted metadata-epoch SHA-256 in canonical lower-case hex.
    pub metadata_epoch_id: String,
    pub sample_rate_hz: u32,
    /// Offset of the sample grid from the whole second, in nanoseconds.
    pub phase_nanos: i64,
    pub timing_basis: TimingPrecisionBasis,
}

/// Why a registry or an identity was refused.
#[derive(Clone, Debug, Eq, PartialEq, Error)]
pub enum ExpectedStreamError {
    #[error("{field} code {value:?} must be {minimum}..={maximum} alphanumeric characters")]
    InvalidCode {
        field: &'static str,
        value: String,
        minimum: usize,
        maximum: usize,
    },
    #[error("an expected-stream registry must declare at least one stream")]
    Empty,
    #[error("registry declares {actual} streams; the compiled maximum is {maximum}")]
    TooManyStreams { actual: usize, maximum: usize },
    #[error("registry declares {actual} groups; the compiled maximum is {maximum}")]
    TooManyGroups { actual: usize, maximum: usize },
    #[error("stream {fdsn} is declared more than once")]
    DuplicateStream { fdsn: String },
    #[error("group {group} declares role {role} more than once")]
    DuplicateRole { group: String, role: &'static str },
    #[error("stream {fdsn} declares sample rate {actual} Hz; 1..={maximum} is required")]
    InvalidSampleRate {
        fdsn: String,
        actual: u32,
        maximum: u32,
    },
    #[error("stream {fdsn} declares phase {actual} ns outside 0..{period} ns")]
    InvalidPhase {
        fdsn: String,
        actual: i64,
        period: i64,
    },
    #[error("stream {fdsn} declares an empty metadata epoch")]
    EmptyMetadataEpoch { fdsn: String },
    #[error("stream {fdsn} declares an invalid metadata epoch digest: {reason}")]
    InvalidMetadataEpoch { fdsn: String, reason: String },
    #[error("expected-stream registry summary could not be serialized: {message}")]
    SummarySerialization { message: String },
}

fn check_code(
    field: &'static str,
    value: &str,
    minimum: usize,
    maximum: usize,
) -> Result<(), ExpectedStreamError> {
    let length = value.chars().count();
    if length < minimum
        || length > maximum
        || !value
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
    {
        return Err(ExpectedStreamError::InvalidCode {
            field,
            value: value.to_owned(),
            minimum,
            maximum,
        });
    }
    Ok(())
}

/// Value-free description of one declared stream.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExpectedStreamSummary {
    pub fdsn: String,
    pub group: String,
    pub role: ComponentRole,
    pub metadata_snapshot_sha256: String,
    pub metadata_epoch_id: String,
    pub sample_rate_hz: u32,
    pub phase_nanos: i64,
    pub timing_basis: TimingPrecisionBasis,
}

/// Value-free description of a complete registry.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ExpectedStreamRegistrySummary {
    pub schema_version: &'static str,
    pub registry_identity: &'static str,
    pub stream_count: usize,
    pub group_count: usize,
    pub streams: Vec<ExpectedStreamSummary>,
    /// Hash of the declared expectations, so a later result can prove which
    /// registry produced it without restating the registry.
    pub registry_sha256: String,
}

/// The bounded set of streams one execution depends on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpectedStreamRegistry {
    streams: BTreeMap<ExpectedStreamIdentity, ExpectedStream>,
    groups: BTreeMap<ExpectedGroupIdentity, BTreeSet<ExpectedStreamIdentity>>,
    summary: ExpectedStreamRegistrySummary,
}

impl ExpectedStreamRegistry {
    /// Validates and freezes a declaration.
    ///
    /// # Errors
    ///
    /// Returns [`ExpectedStreamError`] when the declaration is empty, exceeds a
    /// compiled bound, repeats a stream or a role within one group, or declares
    /// a rate or phase no grid could have.
    pub fn new(declared: Vec<ExpectedStream>) -> Result<Self, ExpectedStreamError> {
        if declared.is_empty() {
            return Err(ExpectedStreamError::Empty);
        }
        if declared.len() > MAX_EXPECTED_STREAMS {
            return Err(ExpectedStreamError::TooManyStreams {
                actual: declared.len(),
                maximum: MAX_EXPECTED_STREAMS,
            });
        }

        let mut streams = BTreeMap::new();
        let mut groups: BTreeMap<ExpectedGroupIdentity, BTreeSet<ExpectedStreamIdentity>> =
            BTreeMap::new();
        let mut roles: BTreeMap<ExpectedGroupIdentity, BTreeSet<ComponentRole>> = BTreeMap::new();
        for stream in declared {
            let fdsn = stream.identity.fdsn();
            validate_stream(&stream, &fdsn)?;
            let group = stream.identity.group();
            if !roles.entry(group.clone()).or_default().insert(stream.role) {
                return Err(ExpectedStreamError::DuplicateRole {
                    group: group.label(),
                    role: stream.role.as_str(),
                });
            }
            groups
                .entry(group)
                .or_default()
                .insert(stream.identity.clone());
            if streams.insert(stream.identity.clone(), stream).is_some() {
                return Err(ExpectedStreamError::DuplicateStream { fdsn });
            }
        }
        if groups.len() > MAX_EXPECTED_GROUPS {
            return Err(ExpectedStreamError::TooManyGroups {
                actual: groups.len(),
                maximum: MAX_EXPECTED_GROUPS,
            });
        }

        let stream_summaries = streams
            .values()
            .map(|stream| ExpectedStreamSummary {
                fdsn: stream.identity.fdsn(),
                group: stream.identity.group().label(),
                role: stream.role,
                metadata_snapshot_sha256: stream.metadata_snapshot_sha256.to_hex(),
                metadata_epoch_id: stream.metadata_epoch_id.clone(),
                sample_rate_hz: stream.sample_rate_hz,
                phase_nanos: stream.phase_nanos,
                timing_basis: stream.timing_basis,
            })
            .collect::<Vec<_>>();
        let registry_sha256 = hash_expectations(&stream_summaries)?;
        let summary = ExpectedStreamRegistrySummary {
            schema_version: "eew.coverage-watermark.expected-streams.summary/1",
            registry_identity: EXPECTED_STREAM_REGISTRY_IDENTITY,
            stream_count: streams.len(),
            group_count: groups.len(),
            streams: stream_summaries,
            registry_sha256,
        };
        Ok(Self {
            streams,
            groups,
            summary,
        })
    }

    #[must_use]
    pub const fn summary(&self) -> &ExpectedStreamRegistrySummary {
        &self.summary
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.streams.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.streams.is_empty()
    }

    #[must_use]
    pub fn get(&self, identity: &ExpectedStreamIdentity) -> Option<&ExpectedStream> {
        self.streams.get(identity)
    }

    /// Every declared stream, in canonical identity order.
    pub fn streams(&self) -> impl Iterator<Item = &ExpectedStream> {
        self.streams.values()
    }

    /// Every declared group, in canonical identity order.
    pub fn groups(&self) -> impl Iterator<Item = &ExpectedGroupIdentity> {
        self.groups.keys()
    }

    /// The streams one group depends on, in canonical identity order.
    #[must_use]
    pub fn group_streams(
        &self,
        group: &ExpectedGroupIdentity,
    ) -> Option<&BTreeSet<ExpectedStreamIdentity>> {
        self.groups.get(group)
    }
}

fn validate_stream(stream: &ExpectedStream, fdsn: &str) -> Result<(), ExpectedStreamError> {
    if stream.sample_rate_hz == 0 || stream.sample_rate_hz > crate::MAX_SAMPLE_RATE_HZ {
        return Err(ExpectedStreamError::InvalidSampleRate {
            fdsn: fdsn.to_owned(),
            actual: stream.sample_rate_hz,
            maximum: crate::MAX_SAMPLE_RATE_HZ,
        });
    }
    let period = crate::WINDOW_DURATION_NANOS / i64::from(stream.sample_rate_hz);
    if stream.phase_nanos < 0 || stream.phase_nanos >= period {
        return Err(ExpectedStreamError::InvalidPhase {
            fdsn: fdsn.to_owned(),
            actual: stream.phase_nanos,
            period,
        });
    }
    if stream.metadata_epoch_id.is_empty() {
        return Err(ExpectedStreamError::EmptyMetadataEpoch {
            fdsn: fdsn.to_owned(),
        });
    }
    eew_domain::ContentHash::from_hex(&stream.metadata_epoch_id).map_err(|error| {
        ExpectedStreamError::InvalidMetadataEpoch {
            fdsn: fdsn.to_owned(),
            reason: error.to_string(),
        }
    })?;
    Ok(())
}

fn hash_expectations(streams: &[ExpectedStreamSummary]) -> Result<String, ExpectedStreamError> {
    let bytes =
        serde_json::to_vec(streams).map_err(|error| ExpectedStreamError::SummarySerialization {
            message: error.to_string(),
        })?;
    let mut hasher = Sha256::new();
    hasher.update(b"eew-coverage-watermark-expected-streams-v1\0");
    hasher.update(bytes);
    Ok(ContentHash::from_bytes(hasher.finalize().into()).to_hex())
}

/// Why observation of a stream ended without usable coverage.
///
/// Every variant is a different thing to know. A stager that reported one
/// "unavailable" for all of them would leave a reader unable to tell a station
/// that stopped transmitting from one whose response model changed mid record.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BarrierReason {
    /// Samples are proven absent between two observed spans.
    ProvenGap,
    /// The stream's processing state cannot carry across the boundary.
    ProcessingReset,
    /// The admitted metadata epoch changed.
    MetadataEpochChanged,
    /// The admitted metadata snapshot changed.
    MetadataSnapshotChanged,
    /// The record's grid rate is not the declared rate.
    SampleRateMismatch,
    /// The record's grid phase is not the declared phase.
    PhaseMismatch,
    /// The record's representational timing precision changed.
    TimingBasisChanged,
    /// Two records claim the same span with different content.
    DuplicateConflict,
    /// Input ended. The one barrier that is not a fault.
    EndOfInput,
}

impl BarrierReason {
    /// Whether this barrier makes coverage after it discontinuous with coverage
    /// before it.
    ///
    /// True for every fault: each says the samples on the two sides cannot be
    /// treated as one continuous interval, so the run must restart.
    ///
    /// False for end of input, and the distinction matters. End of input says
    /// no further record exists — it says nothing about the records already
    /// seen. A stream whose coverage ran to the end of the input still holds
    /// that coverage, and clearing it would turn every complete window in a
    /// finished run into a missing-component report at the moment the run
    /// finished.
    #[must_use]
    pub const fn ends_contiguous_run(self) -> bool {
        !matches!(self, Self::EndOfInput)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProvenGap => "proven_gap",
            Self::ProcessingReset => "processing_reset",
            Self::MetadataEpochChanged => "metadata_epoch_changed",
            Self::MetadataSnapshotChanged => "metadata_snapshot_changed",
            Self::SampleRateMismatch => "sample_rate_mismatch",
            Self::PhaseMismatch => "phase_mismatch",
            Self::TimingBasisChanged => "timing_basis_changed",
            Self::DuplicateConflict => "duplicate_conflict",
            Self::EndOfInput => "end_of_input",
        }
    }
}

/// One thing an available record proved about one stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "observation", rename_all = "snake_case")]
pub enum StreamObservation {
    /// Every sample in this half-open span is available on the declared grid.
    Coverage {
        start_utc: UtcTimestamp,
        end_exclusive_utc: UtcTimestamp,
    },
    /// Observation reached this instant without coverage through it.
    Barrier {
        through_utc: UtcTimestamp,
        reason: BarrierReason,
    },
}

/// What one observation did to a stream's frontiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "advance", rename_all = "snake_case")]
pub enum FrontierAdvance {
    /// The contiguous run grew. `overlap_nanos` is how much of the observation
    /// repeated samples the run already held, which a caller needs in order to
    /// avoid processing them twice.
    Extended {
        observed_through_utc: UtcTimestamp,
        contiguous_through_utc: UtcTimestamp,
        overlap_nanos: u64,
    },
    /// A gap was proven and a new run began after it. The old run is not
    /// extended across the gap, which is the whole point of holding two
    /// frontiers rather than one.
    GapProven {
        gap_start_utc: UtcTimestamp,
        gap_end_utc: UtcTimestamp,
        observed_through_utc: UtcTimestamp,
    },
    /// The run ended without coverage.
    BarrierRecorded {
        reason: BarrierReason,
        observed_through_utc: UtcTimestamp,
    },
    /// The observation ended at or before the frontier and changed nothing.
    ///
    /// Not an error: an overlapping or repeated archive record is ordinary. It
    /// is reported rather than ignored because a run full of them means the
    /// input is not what the caller thought it was.
    Late { observed_through_utc: UtcTimestamp },
}

/// Why an observation could not be applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum FrontierError {
    #[error(
        "coverage span end {end_nanos} is not after start {start_nanos}; a span must hold at least one sample"
    )]
    EmptyCoverage { start_nanos: i64, end_nanos: i64 },
    #[error(
        "barrier at {barrier_nanos} would move observed_through backwards from {observed_nanos}"
    )]
    BarrierBehindFrontier {
        barrier_nanos: i64,
        observed_nanos: i64,
    },
    #[error("frontier arithmetic overflowed at {nanos}")]
    TimestampOverflow { nanos: i64 },
}

/// The two frontiers of one expected stream.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StreamFrontiers {
    observed_through: Option<UtcTimestamp>,
    contiguous_from: Option<UtcTimestamp>,
    contiguous_through: Option<UtcTimestamp>,
    last_barrier: Option<BarrierReason>,
    proven_gaps: u64,
    barriers: u64,
    late_observations: u64,
}

impl StreamFrontiers {
    /// Through which instant this stream has been decided, coverage or barrier.
    #[must_use]
    pub const fn observed_through(&self) -> Option<UtcTimestamp> {
        self.observed_through
    }

    /// Where the current contiguous run begins, if one is open.
    #[must_use]
    pub const fn contiguous_from(&self) -> Option<UtcTimestamp> {
        self.contiguous_from
    }

    /// Through which instant every exact sample of the current run is available.
    #[must_use]
    pub const fn contiguous_coverage_through(&self) -> Option<UtcTimestamp> {
        self.contiguous_through
    }

    #[must_use]
    pub const fn last_barrier(&self) -> Option<BarrierReason> {
        self.last_barrier
    }

    #[must_use]
    pub const fn proven_gaps(&self) -> u64 {
        self.proven_gaps
    }

    #[must_use]
    pub const fn barriers(&self) -> u64 {
        self.barriers
    }

    #[must_use]
    pub const fn late_observations(&self) -> u64 {
        self.late_observations
    }

    /// Whether the current run holds every sample of a half-open span.
    ///
    /// Both ends are checked against the run, not against `observed_through`.
    /// Checking the decided frontier instead would call a span complete when a
    /// gap inside it had been proven, which is the exact failure the second
    /// frontier exists to prevent.
    #[must_use]
    pub fn covers(&self, start: UtcTimestamp, end_exclusive: UtcTimestamp) -> bool {
        match (self.contiguous_from, self.contiguous_through) {
            (Some(from), Some(through)) => {
                from.unix_nanos() <= start.unix_nanos()
                    && end_exclusive.unix_nanos() <= through.unix_nanos()
            }
            _ => false,
        }
    }

    /// Applies one observation.
    ///
    /// # Errors
    ///
    /// Returns [`FrontierError`] for an empty span, a barrier behind the
    /// decided frontier, or timestamp arithmetic that would overflow.
    pub fn observe(
        &mut self,
        observation: StreamObservation,
    ) -> Result<FrontierAdvance, FrontierError> {
        match observation {
            StreamObservation::Coverage {
                start_utc,
                end_exclusive_utc,
            } => self.observe_coverage(start_utc, end_exclusive_utc),
            StreamObservation::Barrier {
                through_utc,
                reason,
            } => self.observe_barrier(through_utc, reason),
        }
    }

    fn observe_coverage(
        &mut self,
        start: UtcTimestamp,
        end_exclusive: UtcTimestamp,
    ) -> Result<FrontierAdvance, FrontierError> {
        if end_exclusive.unix_nanos() <= start.unix_nanos() {
            return Err(FrontierError::EmptyCoverage {
                start_nanos: start.unix_nanos(),
                end_nanos: end_exclusive.unix_nanos(),
            });
        }

        // Everything already decided. A late record cannot reopen a decided
        // interval, which is ADR-0041 decision 4's "cannot silently bridge" in
        // its most consequential form: the window it would have changed may
        // already have been emitted.
        if let Some(observed) = self.observed_through
            && end_exclusive.unix_nanos() <= observed.unix_nanos()
        {
            self.late_observations = self.late_observations.saturating_add(1);
            return Ok(FrontierAdvance::Late {
                observed_through_utc: observed,
            });
        }

        match (self.contiguous_from, self.contiguous_through) {
            // The run continues: the span abuts it exactly, or overlaps it.
            (Some(_), Some(through)) if start.unix_nanos() <= through.unix_nanos() => {
                let overlap_nanos = through
                    .unix_nanos()
                    .checked_sub(start.unix_nanos())
                    .and_then(|value| u64::try_from(value).ok())
                    .ok_or(FrontierError::TimestampOverflow {
                        nanos: start.unix_nanos(),
                    })?;
                self.contiguous_through = Some(end_exclusive);
                self.observed_through = Some(end_exclusive);
                Ok(FrontierAdvance::Extended {
                    observed_through_utc: end_exclusive,
                    contiguous_through_utc: end_exclusive,
                    overlap_nanos,
                })
            }
            // A run is open and the span starts after it ends: samples between
            // are proven absent. The run restarts at the new span rather than
            // stretching over the hole.
            (Some(_), Some(through)) => {
                self.proven_gaps = self.proven_gaps.saturating_add(1);
                self.last_barrier = Some(BarrierReason::ProvenGap);
                self.contiguous_from = Some(start);
                self.contiguous_through = Some(end_exclusive);
                self.observed_through = Some(end_exclusive);
                Ok(FrontierAdvance::GapProven {
                    gap_start_utc: through,
                    gap_end_utc: start,
                    observed_through_utc: end_exclusive,
                })
            }
            // No run is open: the first coverage, or the first after a barrier.
            _ => {
                let previously_observed = self.observed_through;
                self.contiguous_from = Some(start);
                self.contiguous_through = Some(end_exclusive);
                self.observed_through = Some(end_exclusive);
                match previously_observed {
                    // A barrier already ended the previous run, so the distance
                    // from it to this span is not a newly proven gap; the
                    // barrier is the record of what happened.
                    Some(observed) if observed.unix_nanos() < start.unix_nanos() => {
                        Ok(FrontierAdvance::GapProven {
                            gap_start_utc: observed,
                            gap_end_utc: start,
                            observed_through_utc: end_exclusive,
                        })
                    }
                    _ => Ok(FrontierAdvance::Extended {
                        observed_through_utc: end_exclusive,
                        contiguous_through_utc: end_exclusive,
                        overlap_nanos: 0,
                    }),
                }
            }
        }
    }

    fn observe_barrier(
        &mut self,
        through: UtcTimestamp,
        reason: BarrierReason,
    ) -> Result<FrontierAdvance, FrontierError> {
        if let Some(observed) = self.observed_through
            && through.unix_nanos() < observed.unix_nanos()
        {
            return Err(FrontierError::BarrierBehindFrontier {
                barrier_nanos: through.unix_nanos(),
                observed_nanos: observed.unix_nanos(),
            });
        }
        self.observed_through = Some(through);
        if reason.ends_contiguous_run() {
            self.contiguous_from = None;
            self.contiguous_through = None;
        }
        self.last_barrier = Some(reason);
        self.barriers = self.barriers.saturating_add(1);
        Ok(FrontierAdvance::BarrierRecorded {
            reason,
            observed_through_utc: through,
        })
    }
}

/// Value-free frontier state of one stream.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StreamFrontierSummary {
    pub fdsn: String,
    pub group: String,
    pub role: ComponentRole,
    pub observed_through_utc: Option<UtcTimestamp>,
    pub contiguous_from_utc: Option<UtcTimestamp>,
    pub contiguous_coverage_through_utc: Option<UtcTimestamp>,
    pub last_barrier: Option<BarrierReason>,
    pub proven_gaps: u64,
    pub barriers: u64,
    pub late_observations: u64,
}

/// Value-free frontier state of one group, including its decision watermark.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct GroupWatermarkSummary {
    pub group: String,
    pub expected_stream_count: usize,
    /// The minimum `observed_through` of every expected stream, or `None` while
    /// any of them has never been observed at all.
    pub decision_watermark_utc: Option<UtcTimestamp>,
    /// Which stream currently holds the watermark back. Naming it is what makes
    /// a stalled group diagnosable without re-running the input.
    pub limiting_stream: Option<String>,
}

/// Value-free state of every declared frontier.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CoverageFrontierSummary {
    pub schema_version: &'static str,
    pub registry: ExpectedStreamRegistrySummary,
    pub streams: Vec<StreamFrontierSummary>,
    pub groups: Vec<GroupWatermarkSummary>,
    pub unexpected_stream_observations: u64,
}

/// The declared registry plus the live frontier of every stream in it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoverageFrontiers {
    registry: ExpectedStreamRegistry,
    frontiers: BTreeMap<ExpectedStreamIdentity, StreamFrontiers>,
    unexpected_observations: u64,
}

impl CoverageFrontiers {
    #[must_use]
    pub fn new(registry: ExpectedStreamRegistry) -> Self {
        let frontiers = registry
            .streams()
            .map(|stream| (stream.identity.clone(), StreamFrontiers::default()))
            .collect();
        Self {
            registry,
            frontiers,
            unexpected_observations: 0,
        }
    }

    #[must_use]
    pub const fn registry(&self) -> &ExpectedStreamRegistry {
        &self.registry
    }

    #[must_use]
    pub fn frontiers(&self, identity: &ExpectedStreamIdentity) -> Option<&StreamFrontiers> {
        self.frontiers.get(identity)
    }

    /// How many observations named a stream the registry does not declare.
    ///
    /// Counted rather than applied. ADR-0041 decision 3 forbids runtime from
    /// creating a dependency, so an undeclared stream cannot gain a frontier —
    /// but it must not vanish either, because a run full of them means the
    /// registry describes a different station than the input does.
    #[must_use]
    pub const fn unexpected_stream_observations(&self) -> u64 {
        self.unexpected_observations
    }

    /// Applies one observation to one declared stream.
    ///
    /// Returns `Ok(None)` when the stream is not declared.
    ///
    /// # Errors
    ///
    /// Returns [`FrontierError`] when the observation itself is inconsistent.
    pub fn observe(
        &mut self,
        identity: &ExpectedStreamIdentity,
        observation: StreamObservation,
    ) -> Result<Option<FrontierAdvance>, FrontierError> {
        let Some(frontiers) = self.frontiers.get_mut(identity) else {
            self.unexpected_observations = self.unexpected_observations.saturating_add(1);
            return Ok(None);
        };
        frontiers.observe(observation).map(Some)
    }

    /// Records a barrier on every declared stream that reached `through`.
    ///
    /// This is how end of input is expressed: ADR-0041 decision 5 makes EOF an
    /// explicit barrier so that a group whose third component never arrived is
    /// decided once and reported, rather than left pending in a finite run.
    ///
    /// # Errors
    ///
    /// Returns [`FrontierError`] when a stream's frontier already stands past
    /// `through`.
    pub fn barrier_all(
        &mut self,
        through: UtcTimestamp,
        reason: BarrierReason,
    ) -> Result<(), FrontierError> {
        self.barrier_all_counted(through, reason).map(|_| ())
    }

    /// Internal counted form used by the value-free replay summary.
    pub(crate) fn barrier_all_counted(
        &mut self,
        through: UtcTimestamp,
        reason: BarrierReason,
    ) -> Result<u64, FrontierError> {
        let mut recorded = 0_u64;
        for frontiers in self.frontiers.values_mut() {
            let already_past = frontiers
                .observed_through()
                .is_some_and(|observed| observed.unix_nanos() > through.unix_nanos());
            if already_past {
                continue;
            }
            frontiers.observe(StreamObservation::Barrier {
                through_utc: through,
                reason,
            })?;
            recorded = recorded.saturating_add(1);
        }
        Ok(recorded)
    }

    /// Records one barrier on every declared stream in exactly one group.
    ///
    /// Historical EOF is station-local: a longer unrelated station cannot
    /// extend the interval a shorter station is asked to decide. The all-stream
    /// form remains available for callers whose barrier instant is genuinely
    /// common to the complete registry.
    pub(crate) fn barrier_group_counted(
        &mut self,
        group: &ExpectedGroupIdentity,
        through: UtcTimestamp,
        reason: BarrierReason,
    ) -> Result<u64, FrontierError> {
        let identities = self
            .registry
            .group_streams(group)
            .map(|streams| streams.iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();
        let mut recorded = 0_u64;
        for identity in identities {
            let Some(frontiers) = self.frontiers.get_mut(&identity) else {
                continue;
            };
            let already_past = frontiers
                .observed_through()
                .is_some_and(|observed| observed.unix_nanos() > through.unix_nanos());
            if already_past {
                continue;
            }
            frontiers.observe(StreamObservation::Barrier {
                through_utc: through,
                reason,
            })?;
            recorded = recorded.saturating_add(1);
        }
        Ok(recorded)
    }

    /// The instant through which a group may decide windows.
    ///
    /// The minimum `observed_through` of every expected stream, per ADR-0041
    /// decision 5. `None` when the group is not declared, or while any of its
    /// streams has never been observed: an unobserved expected stream is
    /// exactly the case a watermark must refuse to decide past.
    #[must_use]
    pub fn decision_watermark(&self, group: &ExpectedGroupIdentity) -> Option<UtcTimestamp> {
        self.limiting(group).map(|(_, watermark)| watermark)
    }

    /// The watermark and the stream currently holding it back.
    #[must_use]
    pub fn limiting(
        &self,
        group: &ExpectedGroupIdentity,
    ) -> Option<(ExpectedStreamIdentity, UtcTimestamp)> {
        let members = self.registry.group_streams(group)?;
        let mut limiting: Option<(ExpectedStreamIdentity, UtcTimestamp)> = None;
        for identity in members {
            let observed = self.frontiers.get(identity)?.observed_through()?;
            let replace = limiting
                .as_ref()
                .is_none_or(|(_, current)| observed.unix_nanos() < current.unix_nanos());
            if replace {
                limiting = Some((identity.clone(), observed));
            }
        }
        limiting
    }

    /// Whether every expected stream of a group holds every sample of a span.
    #[must_use]
    pub fn group_covers(
        &self,
        group: &ExpectedGroupIdentity,
        start: UtcTimestamp,
        end_exclusive: UtcTimestamp,
    ) -> bool {
        let Some(members) = self.registry.group_streams(group) else {
            return false;
        };
        members.iter().all(|identity| {
            self.frontiers
                .get(identity)
                .is_some_and(|frontiers| frontiers.covers(start, end_exclusive))
        })
    }

    /// The declared streams of a group that do not hold every sample of a span.
    #[must_use]
    pub fn group_uncovered(
        &self,
        group: &ExpectedGroupIdentity,
        start: UtcTimestamp,
        end_exclusive: UtcTimestamp,
    ) -> Vec<(ExpectedStreamIdentity, Option<BarrierReason>)> {
        let Some(members) = self.registry.group_streams(group) else {
            return Vec::new();
        };
        members
            .iter()
            .filter_map(|identity| {
                let frontiers = self.frontiers.get(identity)?;
                if frontiers.covers(start, end_exclusive) {
                    return None;
                }
                Some((identity.clone(), frontiers.last_barrier()))
            })
            .collect()
    }

    #[must_use]
    pub fn summary(&self) -> CoverageFrontierSummary {
        let streams = self
            .registry
            .streams()
            .filter_map(|stream| {
                let frontiers = self.frontiers.get(&stream.identity)?;
                Some(StreamFrontierSummary {
                    fdsn: stream.identity.fdsn(),
                    group: stream.identity.group().label(),
                    role: stream.role,
                    observed_through_utc: frontiers.observed_through(),
                    contiguous_from_utc: frontiers.contiguous_from(),
                    contiguous_coverage_through_utc: frontiers.contiguous_coverage_through(),
                    last_barrier: frontiers.last_barrier(),
                    proven_gaps: frontiers.proven_gaps(),
                    barriers: frontiers.barriers(),
                    late_observations: frontiers.late_observations(),
                })
            })
            .collect();
        let groups = self
            .registry
            .groups()
            .map(|group| {
                let limiting = self.limiting(group);
                GroupWatermarkSummary {
                    group: group.label(),
                    expected_stream_count: self
                        .registry
                        .group_streams(group)
                        .map_or(0, BTreeSet::len),
                    decision_watermark_utc: limiting.as_ref().map(|(_, watermark)| *watermark),
                    limiting_stream: limiting.map(|(identity, _)| identity.fdsn()),
                }
            })
            .collect();
        CoverageFrontierSummary {
            schema_version: "eew.coverage-watermark.frontiers.summary/1",
            registry: self.registry.summary().clone(),
            streams,
            groups,
            unexpected_stream_observations: self.unexpected_observations,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use super::*;

    const SECOND: i64 = 1_000_000_000;

    fn utc(nanos: i64) -> Result<UtcTimestamp, Box<dyn Error>> {
        Ok(UtcTimestamp::from_unix_nanos(nanos)?)
    }

    fn stream(channel: &str, role: ComponentRole) -> Result<ExpectedStream, Box<dyn Error>> {
        Ok(ExpectedStream {
            identity: ExpectedStreamIdentity::new("CI", "GSC", "", channel)?,
            role,
            metadata_snapshot_sha256: ContentHash::from_bytes([7_u8; 32]),
            metadata_epoch_id: ContentHash::from_bytes([8_u8; 32]).to_hex(),
            sample_rate_hz: 100,
            phase_nanos: 0,
            timing_basis: TimingPrecisionBasis::MiniSeed2Blockette1001,
        })
    }

    fn three_component() -> Result<ExpectedStreamRegistry, Box<dyn Error>> {
        Ok(ExpectedStreamRegistry::new(vec![
            stream("HHZ", ComponentRole::Vertical)?,
            stream("HHN", ComponentRole::NorthHorizontal)?,
            stream("HHE", ComponentRole::EastHorizontal)?,
        ])?)
    }

    fn cover(
        frontiers: &mut StreamFrontiers,
        start: i64,
        end: i64,
    ) -> Result<FrontierAdvance, Box<dyn Error>> {
        Ok(frontiers.observe(StreamObservation::Coverage {
            start_utc: utc(start)?,
            end_exclusive_utc: utc(end)?,
        })?)
    }

    #[test]
    fn a_registry_declares_a_group_from_its_channel_codes() -> Result<(), Box<dyn Error>> {
        let registry = three_component()?;
        assert_eq!(registry.len(), 3);
        let groups: Vec<_> = registry
            .groups()
            .map(ExpectedGroupIdentity::label)
            .collect();
        assert_eq!(groups, vec!["CI.GSC.--.HH".to_owned()]);
        Ok(())
    }

    #[test]
    fn two_streams_cannot_hold_the_same_role_in_one_group() -> Result<(), Box<dyn Error>> {
        // A duplicated role means one component is declared twice and another
        // not at all, and the watermark would then be blind to the missing one.
        let error = ExpectedStreamRegistry::new(vec![
            stream("HHZ", ComponentRole::Vertical)?,
            stream("HHN", ComponentRole::Vertical)?,
        ])
        .expect_err("a duplicated role must be refused");
        assert_eq!(
            error,
            ExpectedStreamError::DuplicateRole {
                group: "CI.GSC.--.HH".to_owned(),
                role: "vertical",
            }
        );
        Ok(())
    }

    #[test]
    fn a_registry_hash_ignores_declaration_order() -> Result<(), Box<dyn Error>> {
        // The same expectations declared in a different order are the same
        // expectations. A hash that disagreed would make an execution's
        // provenance depend on how the caller typed its configuration.
        let forward = three_component()?;
        let reverse = ExpectedStreamRegistry::new(vec![
            stream("HHE", ComponentRole::EastHorizontal)?,
            stream("HHN", ComponentRole::NorthHorizontal)?,
            stream("HHZ", ComponentRole::Vertical)?,
        ])?;
        assert_eq!(
            forward.summary().registry_sha256,
            reverse.summary().registry_sha256
        );
        Ok(())
    }

    #[test]
    fn an_impossible_phase_is_refused() -> Result<(), Box<dyn Error>> {
        let mut declared = stream("HHZ", ComponentRole::Vertical)?;
        // One whole sample period at 100 Hz. A phase equal to the period is the
        // next sample, not this one.
        declared.phase_nanos = 10_000_000;
        let error = ExpectedStreamRegistry::new(vec![declared])
            .expect_err("a phase outside the sample period must be refused");
        assert!(matches!(error, ExpectedStreamError::InvalidPhase { .. }));
        Ok(())
    }

    #[test]
    fn contiguous_coverage_extends_both_frontiers() -> Result<(), Box<dyn Error>> {
        let mut frontiers = StreamFrontiers::default();
        cover(&mut frontiers, 0, SECOND)?;
        let advance = cover(&mut frontiers, SECOND, 2 * SECOND)?;
        assert!(matches!(
            advance,
            FrontierAdvance::Extended {
                overlap_nanos: 0,
                ..
            }
        ));
        assert_eq!(frontiers.observed_through(), Some(utc(2 * SECOND)?));
        assert_eq!(
            frontiers.contiguous_coverage_through(),
            Some(utc(2 * SECOND)?)
        );
        assert!(frontiers.covers(utc(0)?, utc(2 * SECOND)?));
        Ok(())
    }

    #[test]
    fn a_gap_advances_the_decided_frontier_but_not_across_the_hole() -> Result<(), Box<dyn Error>> {
        // The property the second frontier exists for. After a gap the stream is
        // decided through the later span, but the span containing the hole is
        // not covered and must never be reported complete.
        let mut frontiers = StreamFrontiers::default();
        cover(&mut frontiers, 0, SECOND)?;
        let advance = cover(&mut frontiers, 2 * SECOND, 3 * SECOND)?;
        assert_eq!(
            advance,
            FrontierAdvance::GapProven {
                gap_start_utc: utc(SECOND)?,
                gap_end_utc: utc(2 * SECOND)?,
                observed_through_utc: utc(3 * SECOND)?,
            }
        );
        assert_eq!(frontiers.observed_through(), Some(utc(3 * SECOND)?));
        assert!(!frontiers.covers(utc(0)?, utc(3 * SECOND)?));
        assert!(!frontiers.covers(utc(SECOND)?, utc(2 * SECOND)?));
        // The run that began after the gap is intact.
        assert!(frontiers.covers(utc(2 * SECOND)?, utc(3 * SECOND)?));
        assert_eq!(frontiers.proven_gaps(), 1);
        Ok(())
    }

    #[test]
    fn a_late_record_cannot_bridge_a_gap_that_was_already_proven() -> Result<(), Box<dyn Error>> {
        // ADR-0041 decision 4 in its most consequential form. The window this
        // record would have completed may already have been emitted, so
        // accepting it would revise an emitted window.
        let mut frontiers = StreamFrontiers::default();
        cover(&mut frontiers, 0, SECOND)?;
        cover(&mut frontiers, 2 * SECOND, 3 * SECOND)?;
        let advance = cover(&mut frontiers, SECOND, 2 * SECOND)?;
        assert_eq!(
            advance,
            FrontierAdvance::Late {
                observed_through_utc: utc(3 * SECOND)?,
            }
        );
        assert!(!frontiers.covers(utc(0)?, utc(3 * SECOND)?));
        assert_eq!(frontiers.late_observations(), 1);
        Ok(())
    }

    #[test]
    fn an_overlapping_record_extends_the_run_and_reports_the_repeat() -> Result<(), Box<dyn Error>>
    {
        let mut frontiers = StreamFrontiers::default();
        cover(&mut frontiers, 0, 2 * SECOND)?;
        let advance = cover(&mut frontiers, SECOND, 3 * SECOND)?;
        assert_eq!(
            advance,
            FrontierAdvance::Extended {
                observed_through_utc: utc(3 * SECOND)?,
                contiguous_through_utc: utc(3 * SECOND)?,
                overlap_nanos: u64::try_from(SECOND)?,
            }
        );
        assert!(frontiers.covers(utc(0)?, utc(3 * SECOND)?));
        Ok(())
    }

    #[test]
    fn a_barrier_ends_the_run_without_claiming_coverage() -> Result<(), Box<dyn Error>> {
        let mut frontiers = StreamFrontiers::default();
        cover(&mut frontiers, 0, SECOND)?;
        let advance = frontiers.observe(StreamObservation::Barrier {
            through_utc: utc(2 * SECOND)?,
            reason: BarrierReason::MetadataEpochChanged,
        })?;
        assert_eq!(
            advance,
            FrontierAdvance::BarrierRecorded {
                reason: BarrierReason::MetadataEpochChanged,
                observed_through_utc: utc(2 * SECOND)?,
            }
        );
        assert_eq!(frontiers.observed_through(), Some(utc(2 * SECOND)?));
        assert_eq!(frontiers.contiguous_coverage_through(), None);
        assert!(!frontiers.covers(utc(0)?, utc(SECOND)?));
        Ok(())
    }

    #[test]
    fn end_of_input_decides_without_discarding_coverage_a_fault_would_break()
    -> Result<(), Box<dyn Error>> {
        // The asymmetry between the two kinds of barrier. A fault says the
        // samples on either side are not one interval, so the run restarts. End
        // of input says only that no further record exists, and a run that
        // reached the end of the input is still a run -- clearing it would turn
        // every complete window into a missing-component report at the exact
        // moment the input finished.
        let mut faulted = StreamFrontiers::default();
        cover(&mut faulted, 0, SECOND)?;
        faulted.observe(StreamObservation::Barrier {
            through_utc: utc(SECOND)?,
            reason: BarrierReason::SampleRateMismatch,
        })?;
        assert!(!faulted.covers(utc(0)?, utc(SECOND)?));

        let mut finished = StreamFrontiers::default();
        cover(&mut finished, 0, SECOND)?;
        finished.observe(StreamObservation::Barrier {
            through_utc: utc(SECOND)?,
            reason: BarrierReason::EndOfInput,
        })?;
        assert!(finished.covers(utc(0)?, utc(SECOND)?));
        assert_eq!(finished.observed_through(), Some(utc(SECOND)?));
        Ok(())
    }

    #[test]
    fn end_of_input_past_the_last_record_decides_the_uncovered_tail() -> Result<(), Box<dyn Error>>
    {
        // Decided through the end of input, covered only through the last
        // record. The interval between is exactly what typed unavailability is
        // for, and it is reachable only because the two frontiers disagree.
        let mut frontiers = StreamFrontiers::default();
        cover(&mut frontiers, 0, 2 * SECOND)?;
        frontiers.observe(StreamObservation::Barrier {
            through_utc: utc(5 * SECOND)?,
            reason: BarrierReason::EndOfInput,
        })?;
        assert_eq!(frontiers.observed_through(), Some(utc(5 * SECOND)?));
        assert!(frontiers.covers(utc(SECOND)?, utc(2 * SECOND)?));
        assert!(!frontiers.covers(utc(2 * SECOND)?, utc(3 * SECOND)?));
        Ok(())
    }

    #[test]
    fn coverage_after_a_barrier_starts_a_new_run_rather_than_resuming_the_old_one()
    -> Result<(), Box<dyn Error>> {
        let mut frontiers = StreamFrontiers::default();
        cover(&mut frontiers, 0, SECOND)?;
        frontiers.observe(StreamObservation::Barrier {
            through_utc: utc(SECOND)?,
            reason: BarrierReason::ProcessingReset,
        })?;
        cover(&mut frontiers, SECOND, 2 * SECOND)?;
        // The new run holds its own span and nothing before the barrier.
        assert!(frontiers.covers(utc(SECOND)?, utc(2 * SECOND)?));
        assert!(!frontiers.covers(utc(0)?, utc(2 * SECOND)?));
        Ok(())
    }

    #[test]
    fn a_barrier_cannot_move_the_decided_frontier_backwards() -> Result<(), Box<dyn Error>> {
        let mut frontiers = StreamFrontiers::default();
        cover(&mut frontiers, 0, 2 * SECOND)?;
        let error = frontiers
            .observe(StreamObservation::Barrier {
                through_utc: utc(SECOND)?,
                reason: BarrierReason::EndOfInput,
            })
            .expect_err("a frontier must not regress");
        assert!(matches!(error, FrontierError::BarrierBehindFrontier { .. }));
        Ok(())
    }

    #[test]
    fn an_empty_span_is_refused() -> Result<(), Box<dyn Error>> {
        let mut frontiers = StreamFrontiers::default();
        let error = cover(&mut frontiers, SECOND, SECOND)
            .expect_err("a span holding no sample proves nothing");
        assert_eq!(
            error.to_string(),
            FrontierError::EmptyCoverage {
                start_nanos: SECOND,
                end_nanos: SECOND,
            }
            .to_string()
        );
        Ok(())
    }

    #[test]
    fn a_group_watermark_is_held_back_by_its_slowest_stream() -> Result<(), Box<dyn Error>> {
        let mut coverage = CoverageFrontiers::new(three_component()?);
        let group = ExpectedStreamIdentity::new("CI", "GSC", "", "HHZ")?.group();

        // Two components observed, one not. Nothing may be decided: the third
        // component's first record has not arrived, which is indistinguishable
        // from a two-component station unless the registry says otherwise.
        for channel in ["HHZ", "HHN"] {
            coverage.observe(
                &ExpectedStreamIdentity::new("CI", "GSC", "", channel)?,
                StreamObservation::Coverage {
                    start_utc: utc(0)?,
                    end_exclusive_utc: utc(5 * SECOND)?,
                },
            )?;
        }
        assert_eq!(coverage.decision_watermark(&group), None);

        coverage.observe(
            &ExpectedStreamIdentity::new("CI", "GSC", "", "HHE")?,
            StreamObservation::Coverage {
                start_utc: utc(0)?,
                end_exclusive_utc: utc(2 * SECOND)?,
            },
        )?;
        assert_eq!(coverage.decision_watermark(&group), Some(utc(2 * SECOND)?));
        let (limiting, _) = coverage
            .limiting(&group)
            .ok_or("a decided group must name its limiting stream")?;
        assert_eq!(limiting.fdsn(), "CI.GSC.--.HHE");
        Ok(())
    }

    #[test]
    fn end_of_input_decides_a_group_whose_component_never_arrived() -> Result<(), Box<dyn Error>> {
        // Without an explicit EOF barrier a finite run would end with this
        // group's windows pending and uncounted, which is how a missing station
        // disappears from a denominator.
        let mut coverage = CoverageFrontiers::new(three_component()?);
        let group = ExpectedStreamIdentity::new("CI", "GSC", "", "HHZ")?.group();
        for channel in ["HHZ", "HHN"] {
            coverage.observe(
                &ExpectedStreamIdentity::new("CI", "GSC", "", channel)?,
                StreamObservation::Coverage {
                    start_utc: utc(0)?,
                    end_exclusive_utc: utc(2 * SECOND)?,
                },
            )?;
        }
        assert_eq!(coverage.decision_watermark(&group), None);

        coverage.barrier_all(utc(2 * SECOND)?, BarrierReason::EndOfInput)?;
        assert_eq!(coverage.decision_watermark(&group), Some(utc(2 * SECOND)?));
        // Decided, but the window is not covered: the missing component is
        // reported rather than assumed present.
        assert!(!coverage.group_covers(&group, utc(0)?, utc(SECOND)?));
        let uncovered = coverage.group_uncovered(&group, utc(0)?, utc(SECOND)?);
        assert_eq!(uncovered.len(), 1);
        assert_eq!(uncovered[0].0.fdsn(), "CI.GSC.--.HHE");
        Ok(())
    }

    #[test]
    fn end_of_input_does_not_pull_a_further_advanced_stream_backwards() -> Result<(), Box<dyn Error>>
    {
        let mut coverage = CoverageFrontiers::new(three_component()?);
        coverage.observe(
            &ExpectedStreamIdentity::new("CI", "GSC", "", "HHZ")?,
            StreamObservation::Coverage {
                start_utc: utc(0)?,
                end_exclusive_utc: utc(9 * SECOND)?,
            },
        )?;
        coverage.barrier_all(utc(2 * SECOND)?, BarrierReason::EndOfInput)?;
        let frontiers = coverage
            .frontiers(&ExpectedStreamIdentity::new("CI", "GSC", "", "HHZ")?)
            .ok_or("a declared stream must have frontiers")?;
        assert_eq!(frontiers.observed_through(), Some(utc(9 * SECOND)?));
        // And its coverage survived, because no barrier was applied to it.
        assert!(frontiers.covers(utc(0)?, utc(9 * SECOND)?));
        Ok(())
    }

    #[test]
    fn an_undeclared_stream_gains_no_frontier_and_is_still_counted() -> Result<(), Box<dyn Error>> {
        // ADR-0041 decision 3: runtime cannot create a dependency. It also must
        // not hide one that the registry failed to declare.
        let mut coverage = CoverageFrontiers::new(three_component()?);
        let advance = coverage.observe(
            &ExpectedStreamIdentity::new("CI", "PASC", "", "HHZ")?,
            StreamObservation::Coverage {
                start_utc: utc(0)?,
                end_exclusive_utc: utc(SECOND)?,
            },
        )?;
        assert_eq!(advance, None);
        assert_eq!(coverage.unexpected_stream_observations(), 1);
        assert_eq!(coverage.summary().groups.len(), 1);
        Ok(())
    }

    #[test]
    fn one_station_cannot_hold_back_another() -> Result<(), Box<dyn Error>> {
        let mut coverage = CoverageFrontiers::new(ExpectedStreamRegistry::new(vec![
            stream("HHZ", ComponentRole::Vertical)?,
            ExpectedStream {
                identity: ExpectedStreamIdentity::new("CI", "PASC", "", "HHZ")?,
                ..stream("HHZ", ComponentRole::Vertical)?
            },
        ])?);
        coverage.observe(
            &ExpectedStreamIdentity::new("CI", "GSC", "", "HHZ")?,
            StreamObservation::Coverage {
                start_utc: utc(0)?,
                end_exclusive_utc: utc(4 * SECOND)?,
            },
        )?;
        let gsc = ExpectedStreamIdentity::new("CI", "GSC", "", "HHZ")?.group();
        let pasc = ExpectedStreamIdentity::new("CI", "PASC", "", "HHZ")?.group();
        assert_eq!(coverage.decision_watermark(&gsc), Some(utc(4 * SECOND)?));
        assert_eq!(coverage.decision_watermark(&pasc), None);
        Ok(())
    }

    #[test]
    fn the_summary_carries_no_sample_values() -> Result<(), Box<dyn Error>> {
        // The summary is the only thing that leaves this module, so this is
        // where the no-payload rule is enforceable by inspection.
        let mut coverage = CoverageFrontiers::new(three_component()?);
        coverage.observe(
            &ExpectedStreamIdentity::new("CI", "GSC", "", "HHZ")?,
            StreamObservation::Coverage {
                start_utc: utc(0)?,
                end_exclusive_utc: utc(SECOND)?,
            },
        )?;
        let rendered = serde_json::to_string(&coverage.summary())?;
        for forbidden in ["values", "samples", "counts", "payload"] {
            assert!(
                !rendered.contains(forbidden),
                "the frontier summary mentions {forbidden}"
            );
        }
        Ok(())
    }
}
