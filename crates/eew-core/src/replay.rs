use std::{
    cmp::Ordering,
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

use eew_capture::{CaptureError, CaptureStorage, VerifiedCapture, verify_capture_directory};
use eew_domain::{
    ContentHash, DomainError, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId,
    RawRecordMetadata, RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp,
    SourceIdentity, TransportSessionId, UtcTimestamp,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tempfile::Builder;
use thiserror::Error;

/// Canonical input-ledger schema written and read by this module.
pub const CANONICAL_INPUT_LEDGER_SCHEMA: &str = "eew.canonical-input-ledger/1";
/// Deterministic capture ordering contract.
pub const REPLAY_ORDERING_VERSION: &str = "eew.replay.order/utc-identity-v1";
/// Deterministic virtual-time and pacing contract.
pub const REPLAY_PACING_VERSION: &str = "eew.replay.pacing/1";
/// Released immutable-capture adapter identity.
pub const REPLAY_INPUT_ADAPTER: &str = "eew.capture.manifest-envelope/1";
/// Machine-readable replay-result wrapper.
pub const REPLAY_RESULT_SCHEMA: &str = "eew.capture-replay.result/1";
/// Largest supported replay input.
pub const MAX_REPLAY_RECORDS: usize = 100_000;
/// Largest supported captured UTC span: seven days.
pub const MAX_REPLAY_SPAN_NANOS: u64 = 7 * 24 * 60 * 60 * 1_000_000_000;
/// Largest accelerated speedup factor.
pub const MAX_REPLAY_SPEEDUP: u32 = 1_000_000;
/// Largest canonical ledger accepted by the version-1 reader: 128 MiB.
pub const MAX_CANONICAL_LEDGER_BYTES: usize = 128 * 1024 * 1024;
/// Strict fault-plan schema.
pub const REPLAY_FAULT_PLAN_SCHEMA: &str = "eew.replay.fault-plan/1";
/// Largest accepted fault-plan document: 1 MiB.
pub const MAX_REPLAY_FAULT_PLAN_BYTES: usize = 1024 * 1024;
/// Largest number of registered fault operations.
pub const MAX_REPLAY_FAULTS: usize = 10_000;
/// Largest number of extra deliveries from one duplicate operation.
pub const MAX_REPLAY_DUPLICATE_COPIES: u8 = 16;
/// Largest number of canonical decisions after faults.
pub const MAX_REPLAY_DECISIONS: usize = 200_000;

const DEFAULT_MAX_REPLAY_RECORDS: usize = 10_000;
const DEFAULT_MAX_REPLAY_SPAN_NANOS: u64 = 60 * 60 * 1_000_000_000;
const QUALIFICATION: &str =
    "deterministic input replay only; not scientific or operational qualification";

/// Deterministic replay pacing selected by the caller.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReplayMode {
    /// Preserve captured UTC inter-arrival offsets.
    OriginalTime,
    /// Divide captured UTC offsets by an integer factor.
    Accelerated {
        /// Nonzero integer speedup.
        speedup: u32,
    },
    /// Apply one canonical replay decision for each explicit step call.
    Step,
}

impl ReplayMode {
    /// Constructs a validated accelerated mode.
    pub fn accelerated(speedup: u32) -> Result<Self, ReplayError> {
        let mode = Self::Accelerated { speedup };
        mode.validate()?;
        Ok(mode)
    }

    fn validate(&self) -> Result<(), ReplayError> {
        if let Self::Accelerated { speedup } = self
            && !(1..=MAX_REPLAY_SPEEDUP).contains(speedup)
        {
            return Err(ReplayError::InvalidSpeedup {
                actual: *speedup,
                maximum: MAX_REPLAY_SPEEDUP,
            });
        }
        Ok(())
    }

    fn scheduled_offset(&self, original_offset_nanos: u64) -> Option<u64> {
        match self {
            Self::OriginalTime => Some(original_offset_nanos),
            Self::Accelerated { speedup } => Some(original_offset_nanos / u64::from(*speedup)),
            Self::Step => None,
        }
    }
}

/// Explicit replay resource and time bounds.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayLimits {
    max_records: usize,
    max_capture_span_nanos: u64,
}

impl ReplayLimits {
    /// Validates replay bounds against compiled hard maxima.
    pub fn new(max_records: usize, max_capture_span_nanos: u64) -> Result<Self, ReplayError> {
        let limits = Self {
            max_records,
            max_capture_span_nanos,
        };
        limits.validate()?;
        Ok(limits)
    }

    /// Maximum capture records admitted into one replay.
    #[must_use]
    pub const fn max_records(&self) -> usize {
        self.max_records
    }

    /// Maximum original captured UTC span.
    #[must_use]
    pub const fn max_capture_span_nanos(&self) -> u64 {
        self.max_capture_span_nanos
    }

    fn validate(&self) -> Result<(), ReplayError> {
        if !(1..=MAX_REPLAY_RECORDS).contains(&self.max_records) {
            return Err(ReplayError::InvalidRecordLimit {
                actual: self.max_records,
                maximum: MAX_REPLAY_RECORDS,
            });
        }
        if self.max_capture_span_nanos == 0 || self.max_capture_span_nanos > MAX_REPLAY_SPAN_NANOS {
            return Err(ReplayError::InvalidSpanLimit {
                actual: self.max_capture_span_nanos,
                maximum: MAX_REPLAY_SPAN_NANOS,
            });
        }
        Ok(())
    }
}

impl Default for ReplayLimits {
    fn default() -> Self {
        Self {
            max_records: DEFAULT_MAX_REPLAY_RECORDS,
            max_capture_span_nanos: DEFAULT_MAX_REPLAY_SPAN_NANOS,
        }
    }
}

/// Fully validated replay configuration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayOptions {
    mode: ReplayMode,
    limits: ReplayLimits,
    fault_plan: Option<ReplayFaultPlan>,
}

impl ReplayOptions {
    /// Constructs and validates replay options.
    pub fn new(mode: ReplayMode, limits: ReplayLimits) -> Result<Self, ReplayError> {
        mode.validate()?;
        limits.validate()?;
        Ok(Self {
            mode,
            limits,
            fault_plan: None,
        })
    }

    /// Constructs options with a strict registered deterministic fault plan.
    pub fn with_fault_plan(
        mode: ReplayMode,
        limits: ReplayLimits,
        fault_plan: ReplayFaultPlan,
    ) -> Result<Self, ReplayError> {
        mode.validate()?;
        limits.validate()?;
        fault_plan.validate()?;
        Ok(Self {
            mode,
            limits,
            fault_plan: Some(fault_plan),
        })
    }

    /// Selected pacing mode.
    #[must_use]
    pub const fn mode(&self) -> &ReplayMode {
        &self.mode
    }

    /// Selected replay limits.
    #[must_use]
    pub const fn limits(&self) -> &ReplayLimits {
        &self.limits
    }

    /// Registered fault plan, when this is a synthetic fault-injection replay.
    #[must_use]
    pub const fn fault_plan(&self) -> Option<&ReplayFaultPlan> {
        self.fault_plan.as_ref()
    }
}

/// Strict deterministic replay fault registration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayFaultPlan {
    schema_version: String,
    deterministic_seed: u64,
    faults: Vec<ReplayFault>,
}

impl ReplayFaultPlan {
    /// Constructs and validates a version-1 plan.
    pub fn new(deterministic_seed: u64, faults: Vec<ReplayFault>) -> Result<Self, ReplayError> {
        let plan = Self {
            schema_version: REPLAY_FAULT_PLAN_SCHEMA.to_owned(),
            deterministic_seed,
            faults,
        };
        plan.validate()?;
        Ok(plan)
    }

    /// Reproducibility seed reserved by this exact plan.
    #[must_use]
    pub const fn deterministic_seed(&self) -> u64 {
        self.deterministic_seed
    }

    /// Ordered registered operations.
    #[must_use]
    pub fn faults(&self) -> &[ReplayFault] {
        &self.faults
    }

    fn validate(&self) -> Result<(), ReplayError> {
        compare_version(
            "fault plan schema",
            REPLAY_FAULT_PLAN_SCHEMA,
            &self.schema_version,
        )?;
        if self.faults.is_empty() || self.faults.len() > MAX_REPLAY_FAULTS {
            return Err(ReplayError::InvalidFaultCount {
                actual: self.faults.len(),
                maximum: MAX_REPLAY_FAULTS,
            });
        }
        let mut identifiers = BTreeSet::new();
        for fault in &self.faults {
            validate_fault(fault)?;
            let identifier = fault.fault_id();
            if !identifiers.insert(identifier.to_owned()) {
                return Err(ReplayError::DuplicateFaultId {
                    fault_id: identifier.to_owned(),
                });
            }
        }
        Ok(())
    }
}

/// Registered deterministic transport-level replay fault operations.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReplayFault {
    Delay {
        fault_id: String,
        record_id: String,
        delay_nanos: u64,
    },
    Reorder {
        fault_id: String,
        first_record_id: String,
        second_record_id: String,
    },
    Duplicate {
        fault_id: String,
        record_id: String,
        copies: u8,
    },
    Loss {
        fault_id: String,
        record_id: String,
    },
    CorruptByte {
        fault_id: String,
        record_id: String,
        offset: u64,
        xor_mask: u8,
    },
    ClockOffset {
        fault_id: String,
        record_id: String,
        utc_offset_nanos: i64,
        monotonic_offset_nanos: i64,
    },
    StreamOutage {
        fault_id: String,
        source_canonical: String,
        start_offset_nanos: u64,
        end_offset_nanos: u64,
    },
    ClipBytes {
        fault_id: String,
        record_id: String,
        start: u64,
        length: u64,
        value: u8,
    },
    ConcurrentSynthetic {
        fault_id: String,
        template_record_id: String,
        provider_id: String,
        endpoint_id: String,
        session_id: String,
        source_original: String,
        source_canonical: String,
        sequence: u64,
        utc_offset_nanos: i64,
        monotonic_offset_nanos: i64,
    },
}

impl ReplayFault {
    /// Stable registration identity.
    #[must_use]
    pub fn fault_id(&self) -> &str {
        match self {
            Self::Delay { fault_id, .. }
            | Self::Reorder { fault_id, .. }
            | Self::Duplicate { fault_id, .. }
            | Self::Loss { fault_id, .. }
            | Self::CorruptByte { fault_id, .. }
            | Self::ClockOffset { fault_id, .. }
            | Self::StreamOutage { fault_id, .. }
            | Self::ClipBytes { fault_id, .. }
            | Self::ConcurrentSynthetic { fault_id, .. } => fault_id,
        }
    }
}

/// Parses a bounded strict fault-plan document. Pretty JSON is accepted as configuration.
pub fn read_replay_fault_plan(bytes: &[u8]) -> Result<ReplayFaultPlan, ReplayError> {
    if bytes.len() > MAX_REPLAY_FAULT_PLAN_BYTES {
        return Err(ReplayError::FaultPlanTooLarge {
            actual: bytes.len(),
            maximum: MAX_REPLAY_FAULT_PLAN_BYTES,
        });
    }
    let plan: ReplayFaultPlan =
        serde_json::from_slice(bytes).map_err(|source| ReplayError::Json {
            operation: "parse replay fault plan",
            source,
        })?;
    plan.validate()?;
    Ok(plan)
}

/// Reads and validates one fault-plan file with a pre-allocation size check.
pub fn read_replay_fault_plan_file(path: &Path) -> Result<ReplayFaultPlan, ReplayError> {
    let bytes = read_bounded_file(
        path,
        MAX_REPLAY_FAULT_PLAN_BYTES,
        "inspect_replay_fault_plan",
        "read_replay_fault_plan",
        |actual, maximum| ReplayError::FaultPlanTooLarge { actual, maximum },
    )?;
    read_replay_fault_plan(&bytes)
}

fn read_bounded_file(
    path: &Path,
    maximum: usize,
    inspect_operation: &'static str,
    read_operation: &'static str,
    too_large: impl Fn(usize, usize) -> ReplayError,
) -> Result<Vec<u8>, ReplayError> {
    let file =
        fs::File::open(path).map_err(|source| ReplayError::io(inspect_operation, path, source))?;
    let metadata = file
        .metadata()
        .map_err(|source| ReplayError::io(inspect_operation, path, source))?;
    let byte_length =
        usize::try_from(metadata.len()).map_err(|_| too_large(usize::MAX, maximum))?;
    if byte_length > maximum {
        return Err(too_large(byte_length, maximum));
    }
    let read_limit = u64::try_from(maximum)
        .map_err(|_| ReplayError::Arithmetic {
            operation: "convert bounded document byte limit",
        })?
        .checked_add(1)
        .ok_or(ReplayError::Arithmetic {
            operation: "compute bounded document read limit",
        })?;
    let mut reader = file.take(read_limit);
    let mut bytes = Vec::with_capacity(byte_length);
    reader
        .read_to_end(&mut bytes)
        .map_err(|source| ReplayError::io(read_operation, path, source))?;
    if bytes.len() > maximum {
        return Err(too_large(bytes.len(), maximum));
    }
    Ok(bytes)
}

fn validate_fault(fault: &ReplayFault) -> Result<(), ReplayError> {
    let fault_id = fault.fault_id();
    if fault_id.is_empty()
        || fault_id.len() > 128
        || !fault_id.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(ReplayError::InvalidFault {
            fault_id: fault_id.to_owned(),
            reason: "fault ID must be 1-128 printable ASCII bytes without whitespace",
        });
    }
    match fault {
        ReplayFault::Delay {
            record_id,
            delay_nanos,
            ..
        } => {
            validate_target_hash(fault_id, record_id)?;
            if *delay_nanos == 0 || *delay_nanos > MAX_REPLAY_SPAN_NANOS {
                return Err(ReplayError::InvalidFault {
                    fault_id: fault_id.to_owned(),
                    reason: "delay must be nonzero and no greater than seven days",
                });
            }
        }
        ReplayFault::Reorder {
            first_record_id,
            second_record_id,
            ..
        } => {
            validate_target_hash(fault_id, first_record_id)?;
            validate_target_hash(fault_id, second_record_id)?;
            if first_record_id == second_record_id {
                return Err(ReplayError::InvalidFault {
                    fault_id: fault_id.to_owned(),
                    reason: "reorder targets must be distinct",
                });
            }
        }
        ReplayFault::Duplicate {
            record_id, copies, ..
        } => {
            validate_target_hash(fault_id, record_id)?;
            if !(1..=MAX_REPLAY_DUPLICATE_COPIES).contains(copies) {
                return Err(ReplayError::InvalidFault {
                    fault_id: fault_id.to_owned(),
                    reason: "duplicate copies must be within the compiled bound",
                });
            }
        }
        ReplayFault::Loss { record_id, .. } => validate_target_hash(fault_id, record_id)?,
        ReplayFault::CorruptByte {
            record_id,
            xor_mask,
            ..
        } => {
            validate_target_hash(fault_id, record_id)?;
            if *xor_mask == 0 {
                return Err(ReplayError::InvalidFault {
                    fault_id: fault_id.to_owned(),
                    reason: "corruption XOR mask must be nonzero",
                });
            }
        }
        ReplayFault::ClockOffset {
            record_id,
            utc_offset_nanos,
            monotonic_offset_nanos,
            ..
        } => {
            validate_target_hash(fault_id, record_id)?;
            if *utc_offset_nanos == 0 && *monotonic_offset_nanos == 0 {
                return Err(ReplayError::InvalidFault {
                    fault_id: fault_id.to_owned(),
                    reason: "clock offset must change at least one clock domain",
                });
            }
        }
        ReplayFault::StreamOutage {
            source_canonical,
            start_offset_nanos,
            end_offset_nanos,
            ..
        } => {
            let _source = SourceIdentity::new(source_canonical, source_canonical)?;
            if start_offset_nanos >= end_offset_nanos || *end_offset_nanos > MAX_REPLAY_SPAN_NANOS {
                return Err(ReplayError::InvalidFault {
                    fault_id: fault_id.to_owned(),
                    reason: "outage interval must be nonempty and within seven days",
                });
            }
        }
        ReplayFault::ClipBytes {
            record_id, length, ..
        } => {
            validate_target_hash(fault_id, record_id)?;
            if *length == 0 {
                return Err(ReplayError::InvalidFault {
                    fault_id: fault_id.to_owned(),
                    reason: "clipping byte range must be nonempty",
                });
            }
        }
        ReplayFault::ConcurrentSynthetic {
            template_record_id,
            provider_id,
            endpoint_id,
            session_id,
            source_original,
            source_canonical,
            sequence,
            ..
        } => {
            validate_target_hash(fault_id, template_record_id)?;
            let identity = RecordIdentity::new(
                ProviderId::new(provider_id)?,
                EndpointId::new(endpoint_id)?,
                TransportSessionId::new(session_id)?,
                SourceIdentity::new(source_original, source_canonical)?,
                RecordSequence::new(*sequence)?,
            );
            let _identity = identity;
        }
    }
    Ok(())
}

fn validate_target_hash(fault_id: &str, value: &str) -> Result<(), ReplayError> {
    ContentHash::from_hex(value)
        .map(|_hash| ())
        .map_err(|_| ReplayError::InvalidFault {
            fault_id: fault_id.to_owned(),
            reason: "target record ID must be a canonical lower-case SHA-256",
        })
}

/// Full source identity repeated in capture and decision entries.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayRecordIdentity {
    pub provider_id: String,
    pub endpoint_id: String,
    pub session_id: String,
    pub source_original: String,
    pub source_canonical: String,
    pub sequence: u64,
}

/// Hash and provenance reference to one verified immutable capture.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplayCaptureReference {
    pub capture_ordinal: u64,
    pub record_id: String,
    pub chunk_id: String,
    pub manifest_sha256: String,
    pub payload_sha256: String,
    pub payload_size_bytes: u64,
    pub identity: ReplayRecordIdentity,
    pub arrival_utc_unix_nanos: i64,
    pub arrival_monotonic_nanos: u64,
    pub input_evidence_class: EvidenceClass,
}

/// Canonical replay action, including explicit registered-fault drops.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayAction {
    /// Deliver the verified input payload.
    Deliver,
    /// Deliberately suppress an input under a registered fault.
    Drop,
}

/// Applied-fault reference without raw or mutable payload bytes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppliedReplayFault {
    pub fault_id: String,
    pub kind: String,
    pub parameters_sha256: String,
}

/// One canonical input-delivery decision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalInputDecision {
    pub decision_ordinal: u64,
    pub decision_id: String,
    pub source_capture_ordinal: u64,
    pub input_record_id: String,
    pub input_chunk_id: String,
    pub input_manifest_sha256: String,
    pub input_payload_sha256: String,
    pub output_payload_sha256: String,
    pub input_identity: ReplayRecordIdentity,
    pub output_identity: ReplayRecordIdentity,
    pub arrival_utc_unix_nanos: i64,
    pub arrival_monotonic_nanos: u64,
    pub output_arrival_utc_unix_nanos: i64,
    pub output_arrival_monotonic_nanos: u64,
    pub input_evidence_class: EvidenceClass,
    pub output_evidence_class: EvidenceClass,
    pub original_virtual_offset_nanos: u64,
    pub effective_virtual_offset_nanos: u64,
    pub scheduled_offset_nanos: Option<u64>,
    pub action: ReplayAction,
    pub applied_faults: Vec<AppliedReplayFault>,
}

/// Released canonical input-ledger version 1.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CanonicalInputLedger {
    pub schema_version: String,
    pub ordering_version: String,
    pub pacing_version: String,
    pub input_adapter: String,
    pub replay_id: String,
    pub capture_set_sha256: String,
    pub configuration_sha256: String,
    pub fault_plan_sha256: Option<String>,
    pub fault_plan: Option<ReplayFaultPlan>,
    pub mode: ReplayMode,
    pub limits: ReplayLimits,
    pub replay_evidence_class: EvidenceClass,
    pub input_record_count: u64,
    pub decision_count: u64,
    pub captures: Vec<ReplayCaptureReference>,
    pub decisions: Vec<CanonicalInputDecision>,
    pub warning_capability: bool,
    pub qualification: String,
}

/// Canonical ledger plus the hash of its exact compact JSON bytes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReplayResult {
    pub schema_version: &'static str,
    pub ledger_sha256: String,
    pub canonical_ledger_size_bytes: u64,
    pub ledger: CanonicalInputLedger,
    #[serde(skip)]
    canonical_ledger_bytes: Vec<u8>,
}

impl ReplayResult {
    /// Exact canonical compact JSON bytes covered by `ledger_sha256`.
    #[must_use]
    pub fn canonical_ledger_bytes(&self) -> &[u8] {
        &self.canonical_ledger_bytes
    }
}

/// Verified deterministic plan. Payloads remain memory-private and are not serialized.
#[derive(Clone, Debug)]
pub struct ReplaySchedule {
    options: ReplayOptions,
    replay_id: String,
    capture_set_sha256: String,
    configuration_sha256: String,
    fault_plan_sha256: Option<String>,
    replay_evidence_class: EvidenceClass,
    captures: Vec<ReplayCaptureReference>,
    planned: Vec<ReplayEmission>,
}

impl ReplaySchedule {
    /// Number of canonical replay decisions after registered fault expansion.
    #[must_use]
    pub fn decision_count(&self) -> usize {
        self.planned.len()
    }

    /// Number of verified immutable input records.
    #[must_use]
    pub fn input_record_count(&self) -> usize {
        self.captures.len()
    }

    /// Selected replay mode.
    #[must_use]
    pub const fn mode(&self) -> &ReplayMode {
        self.options.mode()
    }
}

#[derive(Clone, Debug)]
struct PlannedDelivery {
    decision: CanonicalInputDecision,
    input_record: Arc<RawTransportRecord>,
    record: Arc<RawTransportRecord>,
    effective_virtual_offset_nanos: u64,
    order_rank: u64,
    base_capture: bool,
}

/// One canonical replay decision and its optional delivered payload.
#[derive(Clone, Debug)]
pub struct ReplayEmission {
    decision: CanonicalInputDecision,
    record: Option<Arc<RawTransportRecord>>,
}

impl ReplayEmission {
    /// Canonical decision describing this emission.
    #[must_use]
    pub const fn decision(&self) -> &CanonicalInputDecision {
        &self.decision
    }

    /// Delivered replay record, or `None` for an explicit drop decision.
    #[must_use]
    pub fn record(&self) -> Option<&RawTransportRecord> {
        self.record.as_deref()
    }
}

/// Controllable replay state machine used by timed and step executors.
#[derive(Debug)]
pub struct ReplaySession {
    schedule: ReplaySchedule,
    cursor: usize,
    emitted: Vec<CanonicalInputDecision>,
    last_elapsed_nanos: Option<u64>,
}

impl ReplaySession {
    /// Starts a session without releasing a record.
    #[must_use]
    pub fn new(schedule: ReplaySchedule) -> Self {
        let capacity = schedule.planned.len();
        Self {
            schedule,
            cursor: 0,
            emitted: Vec::with_capacity(capacity),
            last_elapsed_nanos: None,
        }
    }

    /// True only after every planned decision has been emitted.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.cursor == self.schedule.planned.len()
    }

    /// Number of canonical decisions still pending.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.schedule.planned.len().saturating_sub(self.cursor)
    }

    /// Next scheduled offset for original-time or accelerated execution.
    #[must_use]
    pub fn next_scheduled_offset_nanos(&self) -> Option<u64> {
        self.schedule
            .planned
            .get(self.cursor)
            .and_then(|planned| planned.decision.scheduled_offset_nanos)
    }

    /// Applies every timed decision due at or before the supplied virtual elapsed time.
    pub fn advance_to(&mut self, elapsed_nanos: u64) -> Result<Vec<ReplayEmission>, ReplayError> {
        if matches!(self.schedule.options.mode(), ReplayMode::Step) {
            return Err(ReplayError::WrongExecutionMethod {
                mode: "step",
                method: "advance_to",
            });
        }
        if let Some(previous) = self.last_elapsed_nanos
            && elapsed_nanos < previous
        {
            return Err(ReplayError::VirtualClockMovedBackwards {
                previous,
                current: elapsed_nanos,
            });
        }
        self.last_elapsed_nanos = Some(elapsed_nanos);
        let mut deliveries = Vec::new();
        while let Some(planned) = self.schedule.planned.get(self.cursor) {
            let scheduled =
                planned
                    .decision
                    .scheduled_offset_nanos
                    .ok_or(ReplayError::LedgerIntegrity {
                        reason: "timed replay decision has no scheduled offset",
                    })?;
            if scheduled > elapsed_nanos {
                break;
            }
            deliveries.push(self.emit_current()?);
        }
        Ok(deliveries)
    }

    /// Applies exactly one pending decision in step mode.
    pub fn step(&mut self) -> Result<Option<ReplayEmission>, ReplayError> {
        if !matches!(self.schedule.options.mode(), ReplayMode::Step) {
            return Err(ReplayError::WrongExecutionMethod {
                mode: "timed",
                method: "step",
            });
        }
        if self.is_complete() {
            return Ok(None);
        }
        self.emit_current().map(Some)
    }

    /// Finalizes the canonical ledger only after every decision was applied.
    pub fn finish(self) -> Result<ReplayResult, ReplayError> {
        if !self.is_complete() {
            return Err(ReplayError::IncompleteReplay {
                remaining: self.remaining(),
            });
        }
        let input_record_count =
            u64::try_from(self.schedule.captures.len()).map_err(|_| ReplayError::Arithmetic {
                operation: "convert input record count",
            })?;
        let decision_count =
            u64::try_from(self.emitted.len()).map_err(|_| ReplayError::Arithmetic {
                operation: "convert decision count",
            })?;
        let ledger = CanonicalInputLedger {
            schema_version: CANONICAL_INPUT_LEDGER_SCHEMA.to_owned(),
            ordering_version: REPLAY_ORDERING_VERSION.to_owned(),
            pacing_version: REPLAY_PACING_VERSION.to_owned(),
            input_adapter: REPLAY_INPUT_ADAPTER.to_owned(),
            replay_id: self.schedule.replay_id,
            capture_set_sha256: self.schedule.capture_set_sha256,
            configuration_sha256: self.schedule.configuration_sha256,
            fault_plan_sha256: self.schedule.fault_plan_sha256,
            fault_plan: self.schedule.options.fault_plan,
            mode: self.schedule.options.mode,
            limits: self.schedule.options.limits,
            replay_evidence_class: self.schedule.replay_evidence_class,
            input_record_count,
            decision_count,
            captures: self.schedule.captures,
            decisions: self.emitted,
            warning_capability: false,
            qualification: QUALIFICATION.to_owned(),
        };
        build_result(ledger)
    }

    fn emit_current(&mut self) -> Result<ReplayEmission, ReplayError> {
        let planned =
            self.schedule
                .planned
                .get(self.cursor)
                .ok_or(ReplayError::LedgerIntegrity {
                    reason: "replay cursor exceeded planned deliveries",
                })?;
        self.emitted.push(planned.decision.clone());
        self.cursor = self.cursor.checked_add(1).ok_or(ReplayError::Arithmetic {
            operation: "advance replay cursor",
        })?;
        Ok(planned.clone())
    }
}

/// Verifies a capture directory and constructs a bounded deterministic schedule.
pub fn plan_capture_replay(
    storage: &dyn CaptureStorage,
    options: ReplayOptions,
) -> Result<ReplaySchedule, ReplayError> {
    options.mode.validate()?;
    options.limits.validate()?;
    let verified = verify_capture_directory(storage)?;
    plan_verified_captures(verified, options)
}

fn plan_verified_captures(
    mut verified: Vec<VerifiedCapture>,
    options: ReplayOptions,
) -> Result<ReplaySchedule, ReplayError> {
    if verified.is_empty() {
        return Err(ReplayError::EmptyInput);
    }
    if verified.len() > options.limits.max_records {
        return Err(ReplayError::RecordLimitExceeded {
            actual: verified.len(),
            maximum: options.limits.max_records,
        });
    }
    verified.sort_by(compare_verified_capture);

    let mut record_ids = BTreeSet::new();
    for capture in &verified {
        if !record_ids.insert(capture.receipt().record_id.clone()) {
            return Err(ReplayError::DuplicateInputRecord {
                record_id: capture.receipt().record_id.clone(),
            });
        }
    }

    let first_utc = verified
        .first()
        .ok_or(ReplayError::EmptyInput)?
        .record()
        .metadata()
        .arrival_utc()
        .utc()
        .unix_nanos();
    let last_utc = verified
        .last()
        .ok_or(ReplayError::EmptyInput)?
        .record()
        .metadata()
        .arrival_utc()
        .utc()
        .unix_nanos();
    let span_i64 = last_utc
        .checked_sub(first_utc)
        .ok_or(ReplayError::Arithmetic {
            operation: "compute capture UTC span",
        })?;
    let capture_span_nanos = u64::try_from(span_i64).map_err(|_| ReplayError::Arithmetic {
        operation: "convert capture UTC span",
    })?;
    if capture_span_nanos > options.limits.max_capture_span_nanos {
        return Err(ReplayError::CaptureSpanExceeded {
            actual: capture_span_nanos,
            maximum: options.limits.max_capture_span_nanos,
        });
    }

    let mut captures = Vec::with_capacity(verified.len());
    let mut records = Vec::with_capacity(verified.len());
    for (index, capture) in verified.into_iter().enumerate() {
        let capture_ordinal = u64::try_from(index).map_err(|_| ReplayError::Arithmetic {
            operation: "convert capture ordinal",
        })?;
        captures.push(capture_reference(capture_ordinal, &capture));
        records.push(Arc::new(capture.record().clone()));
    }

    let capture_set_sha256 = hash_json("capture set", &captures)?;
    let configuration = ReplayConfigurationIdentity {
        ordering_version: REPLAY_ORDERING_VERSION,
        pacing_version: REPLAY_PACING_VERSION,
        input_adapter: REPLAY_INPUT_ADAPTER,
        mode: &options.mode,
        limits: &options.limits,
        fault_plan: options.fault_plan.as_ref(),
    };
    let configuration_sha256 = hash_json("replay configuration", &configuration)?;
    let fault_plan_sha256 = options
        .fault_plan
        .as_ref()
        .map(|plan| hash_json("replay fault plan", plan))
        .transpose()?;
    let replay_id = hash_json(
        "replay identity",
        &ReplayIdentityHashInput {
            schema_version: CANONICAL_INPUT_LEDGER_SCHEMA,
            capture_set_sha256: &capture_set_sha256,
            configuration_sha256: &configuration_sha256,
        },
    )?;
    let replay_evidence_class = if options.fault_plan.is_some() {
        EvidenceClass::SyntheticFaultInjection
    } else {
        derive_replay_evidence(captures.iter().map(|capture| capture.input_evidence_class))
    };

    let mut planned = Vec::with_capacity(captures.len());
    for (capture, record) in captures.iter().zip(records) {
        let original_delta = capture
            .arrival_utc_unix_nanos
            .checked_sub(first_utc)
            .ok_or(ReplayError::Arithmetic {
                operation: "compute record virtual offset",
            })?;
        let original_virtual_offset_nanos =
            u64::try_from(original_delta).map_err(|_| ReplayError::Arithmetic {
                operation: "convert record virtual offset",
            })?;
        let scheduled_offset_nanos = options.mode.scheduled_offset(original_virtual_offset_nanos);
        let decision = CanonicalInputDecision {
            decision_ordinal: capture.capture_ordinal,
            decision_id: String::new(),
            source_capture_ordinal: capture.capture_ordinal,
            input_record_id: capture.record_id.clone(),
            input_chunk_id: capture.chunk_id.clone(),
            input_manifest_sha256: capture.manifest_sha256.clone(),
            input_payload_sha256: capture.payload_sha256.clone(),
            output_payload_sha256: capture.payload_sha256.clone(),
            input_identity: capture.identity.clone(),
            output_identity: capture.identity.clone(),
            arrival_utc_unix_nanos: capture.arrival_utc_unix_nanos,
            arrival_monotonic_nanos: capture.arrival_monotonic_nanos,
            output_arrival_utc_unix_nanos: capture.arrival_utc_unix_nanos,
            output_arrival_monotonic_nanos: capture.arrival_monotonic_nanos,
            input_evidence_class: capture.input_evidence_class,
            output_evidence_class: replay_evidence_class,
            original_virtual_offset_nanos,
            effective_virtual_offset_nanos: original_virtual_offset_nanos,
            scheduled_offset_nanos,
            action: ReplayAction::Deliver,
            applied_faults: Vec::new(),
        };
        let order_rank = capture
            .capture_ordinal
            .checked_mul(
                u64::try_from(MAX_REPLAY_FAULTS)
                    .map_err(|_| ReplayError::Arithmetic {
                        operation: "convert maximum replay fault count",
                    })?
                    .checked_add(1)
                    .ok_or(ReplayError::Arithmetic {
                        operation: "compute replay order-rank stride",
                    })?,
            )
            .ok_or(ReplayError::Arithmetic {
                operation: "compute base replay order rank",
            })?;
        planned.push(PlannedDelivery {
            decision,
            input_record: record.clone(),
            record,
            effective_virtual_offset_nanos: original_virtual_offset_nanos,
            order_rank,
            base_capture: true,
        });
    }
    if let Some(fault_plan) = options.fault_plan.as_ref() {
        apply_fault_plan(&mut planned, fault_plan, &options.mode, &options.limits)?;
    }
    if planned.len() > MAX_REPLAY_DECISIONS {
        return Err(ReplayError::DecisionLimitExceeded {
            actual: planned.len(),
            maximum: MAX_REPLAY_DECISIONS,
        });
    }
    let mut emissions = Vec::with_capacity(planned.len());
    for (index, input) in planned.into_iter().enumerate() {
        let PlannedDelivery {
            mut decision,
            record,
            ..
        } = input;
        decision.decision_ordinal = u64::try_from(index).map_err(|_| ReplayError::Arithmetic {
            operation: "convert final decision ordinal",
        })?;
        decision.decision_id = decision_id(&replay_id, &decision)?;
        let record = match decision.action {
            ReplayAction::Drop => None,
            ReplayAction::Deliver
                if record.metadata().evidence_class() == decision.output_evidence_class =>
            {
                Some(record)
            }
            ReplayAction::Deliver => {
                Some(rebuild_output_record(&decision, record.payload().to_vec())?)
            }
        };
        emissions.push(ReplayEmission { decision, record });
    }

    Ok(ReplaySchedule {
        options,
        replay_id,
        capture_set_sha256,
        configuration_sha256,
        fault_plan_sha256,
        replay_evidence_class,
        captures,
        planned: emissions,
    })
}

#[derive(Clone)]
struct DuplicateRequest {
    record_id: String,
    copies: u8,
    applied: AppliedReplayFault,
}

fn applied_fault(fault: &ReplayFault) -> Result<AppliedReplayFault, ReplayError> {
    Ok(AppliedReplayFault {
        fault_id: fault.fault_id().to_owned(),
        kind: fault_kind(fault).to_owned(),
        parameters_sha256: hash_json("replay fault parameters", fault)?,
    })
}

const fn fault_kind(fault: &ReplayFault) -> &'static str {
    match fault {
        ReplayFault::Delay { .. } => "delay",
        ReplayFault::Reorder { .. } => "reorder",
        ReplayFault::Duplicate { .. } => "duplicate",
        ReplayFault::Loss { .. } => "loss",
        ReplayFault::CorruptByte { .. } => "corrupt_byte",
        ReplayFault::ClockOffset { .. } => "clock_offset",
        ReplayFault::StreamOutage { .. } => "stream_outage",
        ReplayFault::ClipBytes { .. } => "clip_bytes",
        ReplayFault::ConcurrentSynthetic { .. } => "concurrent_synthetic",
    }
}

fn find_base_target(planned: &[PlannedDelivery], record_id: &str) -> Result<usize, ReplayError> {
    planned
        .iter()
        .position(|item| item.base_capture && item.decision.input_record_id == record_id)
        .ok_or_else(|| ReplayError::FaultTargetNotFound {
            record_id: record_id.to_owned(),
        })
}

fn mark_fault(item: &mut PlannedDelivery, applied: AppliedReplayFault) {
    item.decision.output_evidence_class = EvidenceClass::SyntheticFaultInjection;
    item.decision.applied_faults.push(applied);
}

fn replay_identity_to_domain(
    identity: &ReplayRecordIdentity,
) -> Result<RecordIdentity, ReplayError> {
    Ok(RecordIdentity::new(
        ProviderId::new(&identity.provider_id)?,
        EndpointId::new(&identity.endpoint_id)?,
        TransportSessionId::new(&identity.session_id)?,
        SourceIdentity::new(&identity.source_original, &identity.source_canonical)?,
        RecordSequence::new(identity.sequence)?,
    ))
}

fn rebuild_output_record(
    decision: &CanonicalInputDecision,
    payload: Vec<u8>,
) -> Result<Arc<RawTransportRecord>, ReplayError> {
    let metadata = RawRecordMetadata::new(
        replay_identity_to_domain(&decision.output_identity)?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            decision.output_arrival_utc_unix_nanos,
        )?),
        MonotonicTimestamp::from_nanos(decision.output_arrival_monotonic_nanos),
        decision.output_evidence_class,
    );
    Ok(Arc::new(RawTransportRecord::new(metadata, payload)?))
}

fn add_signed_u64(base: u64, offset: i64) -> Option<u64> {
    if offset >= 0 {
        base.checked_add(offset.unsigned_abs())
    } else {
        base.checked_sub(offset.unsigned_abs())
    }
}

fn apply_payload_corruption(
    item: &mut PlannedDelivery,
    offset: u64,
    xor_mask: u8,
    fault_id: &str,
) -> Result<(), ReplayError> {
    let offset = usize::try_from(offset).map_err(|_| ReplayError::FaultRange {
        fault_id: fault_id.to_owned(),
        reason: "corruption offset cannot be represented on this platform",
    })?;
    let mut payload = item.record.payload().to_vec();
    let byte = payload
        .get_mut(offset)
        .ok_or_else(|| ReplayError::FaultRange {
            fault_id: fault_id.to_owned(),
            reason: "corruption offset is outside the verified payload",
        })?;
    *byte ^= xor_mask;
    item.decision.output_payload_sha256 = sha256_hex(&payload);
    item.record = rebuild_output_record(&item.decision, payload)?;
    Ok(())
}

fn apply_payload_clipping(
    item: &mut PlannedDelivery,
    start: u64,
    length: u64,
    value: u8,
    fault_id: &str,
) -> Result<(), ReplayError> {
    let start = usize::try_from(start).map_err(|_| ReplayError::FaultRange {
        fault_id: fault_id.to_owned(),
        reason: "clipping start cannot be represented on this platform",
    })?;
    let length = usize::try_from(length).map_err(|_| ReplayError::FaultRange {
        fault_id: fault_id.to_owned(),
        reason: "clipping length cannot be represented on this platform",
    })?;
    let end = start
        .checked_add(length)
        .ok_or_else(|| ReplayError::FaultRange {
            fault_id: fault_id.to_owned(),
            reason: "clipping byte range overflowed",
        })?;
    let mut payload = item.record.payload().to_vec();
    let range = payload
        .get_mut(start..end)
        .ok_or_else(|| ReplayError::FaultRange {
            fault_id: fault_id.to_owned(),
            reason: "clipping byte range is outside the verified payload",
        })?;
    range.fill(value);
    item.decision.output_payload_sha256 = sha256_hex(&payload);
    item.record = rebuild_output_record(&item.decision, payload)?;
    Ok(())
}

fn recompute_schedule(item: &mut PlannedDelivery, mode: &ReplayMode) {
    item.decision.effective_virtual_offset_nanos = item.effective_virtual_offset_nanos;
    item.decision.scheduled_offset_nanos =
        mode.scheduled_offset(item.effective_virtual_offset_nanos);
}

fn ensure_effective_span(
    item: &PlannedDelivery,
    limits: &ReplayLimits,
    fault_id: &str,
) -> Result<(), ReplayError> {
    if item.effective_virtual_offset_nanos > limits.max_capture_span_nanos {
        return Err(ReplayError::FaultRange {
            fault_id: fault_id.to_owned(),
            reason: "fault-adjusted virtual time exceeds the configured replay span",
        });
    }
    Ok(())
}

fn apply_fault_plan(
    planned: &mut Vec<PlannedDelivery>,
    plan: &ReplayFaultPlan,
    mode: &ReplayMode,
    limits: &ReplayLimits,
) -> Result<(), ReplayError> {
    plan.validate()?;
    for item in planned.iter_mut() {
        item.decision.output_evidence_class = EvidenceClass::SyntheticFaultInjection;
        item.record = rebuild_output_record(&item.decision, item.record.payload().to_vec())?;
    }

    let mut duplicate_requests = Vec::<DuplicateRequest>::new();
    for (fault_index, fault) in plan.faults.iter().enumerate() {
        let applied = applied_fault(fault)?;
        match fault {
            ReplayFault::Delay {
                fault_id,
                record_id,
                delay_nanos,
            } => {
                let target = find_base_target(planned, record_id)?;
                let item = &mut planned[target];
                item.effective_virtual_offset_nanos = item
                    .effective_virtual_offset_nanos
                    .checked_add(*delay_nanos)
                    .ok_or_else(|| ReplayError::FaultRange {
                        fault_id: fault_id.clone(),
                        reason: "delay overflowed virtual time",
                    })?;
                ensure_effective_span(item, limits, fault_id)?;
                recompute_schedule(item, mode);
                mark_fault(item, applied);
            }
            ReplayFault::Reorder {
                first_record_id,
                second_record_id,
                ..
            } => {
                let first = find_base_target(planned, first_record_id)?;
                let second = find_base_target(planned, second_record_id)?;
                mark_fault(&mut planned[first], applied.clone());
                mark_fault(&mut planned[second], applied);
                if matches!(mode, ReplayMode::Step) {
                    planned.swap(first, second);
                } else {
                    let first_effective = planned[first].effective_virtual_offset_nanos;
                    let first_rank = planned[first].order_rank;
                    planned[first].effective_virtual_offset_nanos =
                        planned[second].effective_virtual_offset_nanos;
                    planned[first].order_rank = planned[second].order_rank;
                    planned[second].effective_virtual_offset_nanos = first_effective;
                    planned[second].order_rank = first_rank;
                    recompute_schedule(&mut planned[first], mode);
                    recompute_schedule(&mut planned[second], mode);
                }
            }
            ReplayFault::Duplicate {
                fault_id,
                record_id,
                copies,
            } => {
                if duplicate_requests
                    .iter()
                    .any(|request| request.record_id == *record_id)
                {
                    return Err(ReplayError::FaultConflict {
                        fault_id: fault_id.clone(),
                        reason: "only one duplicate operation may target a record",
                    });
                }
                let target = find_base_target(planned, record_id)?;
                mark_fault(&mut planned[target], applied.clone());
                duplicate_requests.push(DuplicateRequest {
                    record_id: record_id.clone(),
                    copies: *copies,
                    applied,
                });
            }
            ReplayFault::Loss { record_id, .. } => {
                let target = find_base_target(planned, record_id)?;
                planned[target].decision.action = ReplayAction::Drop;
                mark_fault(&mut planned[target], applied);
            }
            ReplayFault::CorruptByte {
                fault_id,
                record_id,
                offset,
                xor_mask,
            } => {
                let target = find_base_target(planned, record_id)?;
                mark_fault(&mut planned[target], applied);
                apply_payload_corruption(&mut planned[target], *offset, *xor_mask, fault_id)?;
            }
            ReplayFault::ClockOffset {
                fault_id,
                record_id,
                utc_offset_nanos,
                monotonic_offset_nanos,
            } => {
                let target = find_base_target(planned, record_id)?;
                let item = &mut planned[target];
                item.decision.output_arrival_utc_unix_nanos = item
                    .decision
                    .output_arrival_utc_unix_nanos
                    .checked_add(*utc_offset_nanos)
                    .ok_or_else(|| ReplayError::FaultRange {
                        fault_id: fault_id.clone(),
                        reason: "UTC clock offset overflowed",
                    })?;
                let _validated_utc =
                    UtcTimestamp::from_unix_nanos(item.decision.output_arrival_utc_unix_nanos)?;
                item.decision.output_arrival_monotonic_nanos = add_signed_u64(
                    item.decision.output_arrival_monotonic_nanos,
                    *monotonic_offset_nanos,
                )
                .ok_or_else(|| ReplayError::FaultRange {
                    fault_id: fault_id.clone(),
                    reason: "monotonic clock offset underflowed or overflowed",
                })?;
                mark_fault(item, applied);
                item.record =
                    rebuild_output_record(&item.decision, item.record.payload().to_vec())?;
            }
            ReplayFault::StreamOutage {
                fault_id,
                source_canonical,
                start_offset_nanos,
                end_offset_nanos,
            } => {
                let mut matched = 0_usize;
                for item in planned.iter_mut().filter(|item| {
                    item.base_capture
                        && item.decision.input_identity.source_canonical == *source_canonical
                        && (*start_offset_nanos..*end_offset_nanos)
                            .contains(&item.decision.original_virtual_offset_nanos)
                }) {
                    item.decision.action = ReplayAction::Drop;
                    mark_fault(item, applied.clone());
                    matched = matched.checked_add(1).ok_or(ReplayError::Arithmetic {
                        operation: "count outage fault matches",
                    })?;
                }
                if matched == 0 {
                    return Err(ReplayError::FaultConflict {
                        fault_id: fault_id.clone(),
                        reason: "stream outage matched no verified input record",
                    });
                }
            }
            ReplayFault::ClipBytes {
                fault_id,
                record_id,
                start,
                length,
                value,
            } => {
                let target = find_base_target(planned, record_id)?;
                mark_fault(&mut planned[target], applied);
                apply_payload_clipping(&mut planned[target], *start, *length, *value, fault_id)?;
            }
            ReplayFault::ConcurrentSynthetic {
                fault_id,
                template_record_id,
                provider_id,
                endpoint_id,
                session_id,
                source_original,
                source_canonical,
                sequence,
                utc_offset_nanos,
                monotonic_offset_nanos,
            } => {
                let target = find_base_target(planned, template_record_id)?;
                let template = planned[target].clone();
                let output_identity = ReplayRecordIdentity {
                    provider_id: provider_id.clone(),
                    endpoint_id: endpoint_id.clone(),
                    session_id: session_id.clone(),
                    source_original: source_original.clone(),
                    source_canonical: source_canonical.clone(),
                    sequence: *sequence,
                };
                if planned
                    .iter()
                    .any(|item| item.decision.output_identity == output_identity)
                {
                    return Err(ReplayError::FaultConflict {
                        fault_id: fault_id.clone(),
                        reason: "concurrent synthetic output identity collides with another record",
                    });
                }
                let output_utc = template
                    .decision
                    .arrival_utc_unix_nanos
                    .checked_add(*utc_offset_nanos)
                    .ok_or_else(|| ReplayError::FaultRange {
                        fault_id: fault_id.clone(),
                        reason: "concurrent synthetic UTC offset overflowed",
                    })?;
                let _validated_utc = UtcTimestamp::from_unix_nanos(output_utc)?;
                let output_monotonic = add_signed_u64(
                    template.decision.arrival_monotonic_nanos,
                    *monotonic_offset_nanos,
                )
                .ok_or_else(|| ReplayError::FaultRange {
                    fault_id: fault_id.clone(),
                    reason: "concurrent synthetic monotonic offset overflowed",
                })?;
                let effective_virtual_offset_nanos = add_signed_u64(
                    template.decision.original_virtual_offset_nanos,
                    *utc_offset_nanos,
                )
                .ok_or_else(|| ReplayError::FaultRange {
                    fault_id: fault_id.clone(),
                    reason: "concurrent synthetic virtual offset became negative or overflowed",
                })?;
                let mut decision = template.decision.clone();
                decision.decision_id.clear();
                decision.output_payload_sha256 = decision.input_payload_sha256.clone();
                decision.output_identity = output_identity;
                decision.output_arrival_utc_unix_nanos = output_utc;
                decision.output_arrival_monotonic_nanos = output_monotonic;
                decision.output_evidence_class = EvidenceClass::SyntheticFaultInjection;
                decision.effective_virtual_offset_nanos = effective_virtual_offset_nanos;
                decision.scheduled_offset_nanos =
                    mode.scheduled_offset(effective_virtual_offset_nanos);
                decision.action = ReplayAction::Deliver;
                decision.applied_faults = vec![applied];
                let record =
                    rebuild_output_record(&decision, template.input_record.payload().to_vec())?;
                let fault_rank =
                    u64::try_from(fault_index).map_err(|_| ReplayError::Arithmetic {
                        operation: "convert fault order",
                    })?;
                let order_rank = template
                    .order_rank
                    .checked_add(fault_rank)
                    .and_then(|value| value.checked_add(1))
                    .ok_or(ReplayError::Arithmetic {
                        operation: "compute concurrent synthetic order rank",
                    })?;
                let inserted = PlannedDelivery {
                    decision,
                    input_record: template.input_record,
                    record,
                    effective_virtual_offset_nanos,
                    order_rank,
                    base_capture: false,
                };
                ensure_effective_span(&inserted, limits, fault_id)?;
                if matches!(mode, ReplayMode::Step) {
                    let insertion = target.checked_add(1).ok_or(ReplayError::Arithmetic {
                        operation: "compute concurrent synthetic insertion point",
                    })?;
                    planned.insert(insertion, inserted);
                } else {
                    planned.push(inserted);
                }
            }
        }
    }

    finalize_fault_order(planned, &duplicate_requests, mode)
}

fn finalize_fault_order(
    planned: &mut Vec<PlannedDelivery>,
    duplicate_requests: &[DuplicateRequest],
    mode: &ReplayMode,
) -> Result<(), ReplayError> {
    if !matches!(mode, ReplayMode::Step) {
        planned.sort_by(|left, right| {
            (
                left.decision.scheduled_offset_nanos,
                left.effective_virtual_offset_nanos,
                left.order_rank,
                left.decision.output_identity.provider_id.as_str(),
                left.decision.output_identity.endpoint_id.as_str(),
                left.decision.output_identity.session_id.as_str(),
                left.decision.output_identity.source_canonical.as_str(),
                left.decision.output_identity.sequence,
                left.decision.input_record_id.as_str(),
            )
                .cmp(&(
                    right.decision.scheduled_offset_nanos,
                    right.effective_virtual_offset_nanos,
                    right.order_rank,
                    right.decision.output_identity.provider_id.as_str(),
                    right.decision.output_identity.endpoint_id.as_str(),
                    right.decision.output_identity.session_id.as_str(),
                    right.decision.output_identity.source_canonical.as_str(),
                    right.decision.output_identity.sequence,
                    right.decision.input_record_id.as_str(),
                ))
        });
    }

    let extra_decisions = duplicate_requests
        .iter()
        .try_fold(0_usize, |total, request| {
            total
                .checked_add(usize::from(request.copies))
                .ok_or(ReplayError::Arithmetic {
                    operation: "count duplicate replay decisions",
                })
        })?;
    let final_count =
        planned
            .len()
            .checked_add(extra_decisions)
            .ok_or(ReplayError::Arithmetic {
                operation: "count fault-adjusted replay decisions",
            })?;
    if final_count > MAX_REPLAY_DECISIONS {
        return Err(ReplayError::DecisionLimitExceeded {
            actual: final_count,
            maximum: MAX_REPLAY_DECISIONS,
        });
    }

    let original = std::mem::take(planned);
    let mut expanded = Vec::with_capacity(final_count);
    for item in original {
        let duplicate = if item.base_capture {
            duplicate_requests
                .iter()
                .find(|request| request.record_id == item.decision.input_record_id)
        } else {
            None
        };
        let template = item.clone();
        expanded.push(item);
        if let Some(request) = duplicate {
            if template.decision.action == ReplayAction::Drop {
                return Err(ReplayError::FaultConflict {
                    fault_id: request.applied.fault_id.clone(),
                    reason: "a record cannot be both duplicated and dropped",
                });
            }
            for copy_index in 0..request.copies {
                let mut copy = template.clone();
                copy.base_capture = false;
                copy.decision.decision_id.clear();
                copy.decision.action = ReplayAction::Deliver;
                if !copy
                    .decision
                    .applied_faults
                    .iter()
                    .any(|fault| fault.fault_id == request.applied.fault_id)
                {
                    copy.decision.applied_faults.push(request.applied.clone());
                }
                copy.order_rank = copy
                    .order_rank
                    .checked_add(u64::from(copy_index))
                    .and_then(|value| value.checked_add(1))
                    .ok_or(ReplayError::Arithmetic {
                        operation: "compute duplicate replay order rank",
                    })?;
                expanded.push(copy);
            }
        }
    }
    *planned = expanded;
    Ok(())
}

fn compare_verified_capture(left: &VerifiedCapture, right: &VerifiedCapture) -> Ordering {
    compare_record_and_id(
        left.record(),
        &left.receipt().record_id,
        right.record(),
        &right.receipt().record_id,
    )
}

fn compare_record_and_id(
    left: &RawTransportRecord,
    left_record_id: &str,
    right: &RawTransportRecord,
    right_record_id: &str,
) -> Ordering {
    let left_metadata = left.metadata();
    let right_metadata = right.metadata();
    let left_identity = left_metadata.identity();
    let right_identity = right_metadata.identity();
    (
        left_metadata.arrival_utc().utc().unix_nanos(),
        left_identity.provider().as_str(),
        left_identity.endpoint().as_str(),
        left_identity.session().as_str(),
        left_metadata.arrival_monotonic().nanos(),
        left_identity.source().canonical(),
        left_identity.source().original(),
        left_identity.sequence().get(),
        left_record_id,
    )
        .cmp(&(
            right_metadata.arrival_utc().utc().unix_nanos(),
            right_identity.provider().as_str(),
            right_identity.endpoint().as_str(),
            right_identity.session().as_str(),
            right_metadata.arrival_monotonic().nanos(),
            right_identity.source().canonical(),
            right_identity.source().original(),
            right_identity.sequence().get(),
            right_record_id,
        ))
}

fn capture_reference(ordinal: u64, capture: &VerifiedCapture) -> ReplayCaptureReference {
    let metadata = capture.record().metadata();
    let identity = metadata.identity();
    ReplayCaptureReference {
        capture_ordinal: ordinal,
        record_id: capture.receipt().record_id.clone(),
        chunk_id: capture.receipt().chunk_id.clone(),
        manifest_sha256: capture.receipt().manifest_sha256.clone(),
        payload_sha256: capture.receipt().payload_sha256.clone(),
        payload_size_bytes: capture.receipt().payload_size_bytes,
        identity: ReplayRecordIdentity {
            provider_id: identity.provider().as_str().to_owned(),
            endpoint_id: identity.endpoint().as_str().to_owned(),
            session_id: identity.session().as_str().to_owned(),
            source_original: identity.source().original().to_owned(),
            source_canonical: identity.source().canonical().to_owned(),
            sequence: identity.sequence().get(),
        },
        arrival_utc_unix_nanos: metadata.arrival_utc().utc().unix_nanos(),
        arrival_monotonic_nanos: metadata.arrival_monotonic().nanos(),
        input_evidence_class: metadata.evidence_class(),
    }
}

#[derive(Serialize)]
struct ReplayConfigurationIdentity<'a> {
    ordering_version: &'static str,
    pacing_version: &'static str,
    input_adapter: &'static str,
    mode: &'a ReplayMode,
    limits: &'a ReplayLimits,
    fault_plan: Option<&'a ReplayFaultPlan>,
}

#[derive(Serialize)]
struct ReplayIdentityHashInput<'a> {
    schema_version: &'static str,
    capture_set_sha256: &'a str,
    configuration_sha256: &'a str,
}

#[derive(Serialize)]
struct DecisionHashInput<'a> {
    replay_id: &'a str,
    decision_ordinal: u64,
    source_capture_ordinal: u64,
    input_record_id: &'a str,
    output_payload_sha256: &'a str,
    output_identity: &'a ReplayRecordIdentity,
    output_arrival_utc_unix_nanos: i64,
    output_arrival_monotonic_nanos: u64,
    output_evidence_class: EvidenceClass,
    original_virtual_offset_nanos: u64,
    effective_virtual_offset_nanos: u64,
    scheduled_offset_nanos: Option<u64>,
    action: ReplayAction,
    applied_faults: &'a [AppliedReplayFault],
}

fn decision_id(replay_id: &str, decision: &CanonicalInputDecision) -> Result<String, ReplayError> {
    hash_json(
        "canonical input decision",
        &DecisionHashInput {
            replay_id,
            decision_ordinal: decision.decision_ordinal,
            source_capture_ordinal: decision.source_capture_ordinal,
            input_record_id: &decision.input_record_id,
            output_payload_sha256: &decision.output_payload_sha256,
            output_identity: &decision.output_identity,
            output_arrival_utc_unix_nanos: decision.output_arrival_utc_unix_nanos,
            output_arrival_monotonic_nanos: decision.output_arrival_monotonic_nanos,
            output_evidence_class: decision.output_evidence_class,
            original_virtual_offset_nanos: decision.original_virtual_offset_nanos,
            effective_virtual_offset_nanos: decision.effective_virtual_offset_nanos,
            scheduled_offset_nanos: decision.scheduled_offset_nanos,
            action: decision.action,
            applied_faults: &decision.applied_faults,
        },
    )
}

fn build_result(ledger: CanonicalInputLedger) -> Result<ReplayResult, ReplayError> {
    validate_ledger(&ledger)?;
    let canonical_ledger_bytes =
        serde_json::to_vec(&ledger).map_err(|source| ReplayError::Json {
            operation: "serialize canonical input ledger",
            source,
        })?;
    if canonical_ledger_bytes.len() > MAX_CANONICAL_LEDGER_BYTES {
        return Err(ReplayError::LedgerTooLarge {
            actual: canonical_ledger_bytes.len(),
            maximum: MAX_CANONICAL_LEDGER_BYTES,
        });
    }
    let canonical_ledger_size_bytes =
        u64::try_from(canonical_ledger_bytes.len()).map_err(|_| ReplayError::Arithmetic {
            operation: "convert canonical ledger byte length",
        })?;
    Ok(ReplayResult {
        schema_version: REPLAY_RESULT_SCHEMA,
        ledger_sha256: sha256_hex(&canonical_ledger_bytes),
        canonical_ledger_size_bytes,
        ledger,
        canonical_ledger_bytes,
    })
}

/// Reads only canonical compact version-1 ledger JSON and revalidates all hashes.
pub fn read_canonical_input_ledger(bytes: &[u8]) -> Result<CanonicalInputLedger, ReplayError> {
    if bytes.len() > MAX_CANONICAL_LEDGER_BYTES {
        return Err(ReplayError::LedgerTooLarge {
            actual: bytes.len(),
            maximum: MAX_CANONICAL_LEDGER_BYTES,
        });
    }
    let ledger: CanonicalInputLedger =
        serde_json::from_slice(bytes).map_err(|source| ReplayError::Json {
            operation: "parse canonical input ledger",
            source,
        })?;
    validate_ledger(&ledger)?;
    let canonical = serde_json::to_vec(&ledger).map_err(|source| ReplayError::Json {
        operation: "reserialize canonical input ledger",
        source,
    })?;
    if canonical != bytes {
        return Err(ReplayError::NonCanonicalLedger);
    }
    Ok(ledger)
}

/// Revalidates canonical bytes and returns the same hash-bearing result wrapper as a replay.
pub fn verify_canonical_input_ledger(bytes: &[u8]) -> Result<ReplayResult, ReplayError> {
    let ledger = read_canonical_input_ledger(bytes)?;
    build_result(ledger)
}

/// Atomically persists canonical ledger bytes without replacing an existing file.
pub fn write_canonical_input_ledger_file(
    path: &Path,
    result: &ReplayResult,
) -> Result<(), ReplayError> {
    let parent = path.parent().filter(|value| !value.as_os_str().is_empty());
    let parent = parent.unwrap_or_else(|| Path::new("."));
    if path.file_name().is_none() {
        return Err(ReplayError::InvalidLedgerPath {
            path: path.to_path_buf(),
        });
    }
    let mut temporary = Builder::new()
        .prefix(".eew-ledger-")
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(|source| ReplayError::io("create_temporary_ledger", parent, source))?;
    temporary
        .as_file_mut()
        .write_all(result.canonical_ledger_bytes())
        .map_err(|source| ReplayError::io("write_temporary_ledger", temporary.path(), source))?;
    temporary
        .as_file_mut()
        .flush()
        .map_err(|source| ReplayError::io("flush_temporary_ledger", temporary.path(), source))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|source| ReplayError::io("sync_temporary_ledger", temporary.path(), source))?;
    let finalized = temporary.persist_noclobber(path).map_err(|error| {
        if error.error.kind() == std::io::ErrorKind::AlreadyExists {
            ReplayError::ImmutableLedgerExists {
                path: path.to_path_buf(),
            }
        } else {
            ReplayError::io("finalize_canonical_ledger", path, error.error)
        }
    })?;
    finalized
        .sync_all()
        .map_err(|source| ReplayError::io("sync_canonical_ledger", path, source))?;
    Ok(())
}

/// Reads and revalidates one canonical ledger file with a pre-allocation size check.
pub fn verify_canonical_input_ledger_file(path: &Path) -> Result<ReplayResult, ReplayError> {
    let bytes = read_bounded_file(
        path,
        MAX_CANONICAL_LEDGER_BYTES,
        "inspect_canonical_ledger",
        "read_canonical_ledger",
        |actual, maximum| ReplayError::LedgerTooLarge { actual, maximum },
    )?;
    verify_canonical_input_ledger(&bytes)
}

/// Replans from independently verified immutable captures and requires exact ledger bytes.
pub fn verify_canonical_input_ledger_file_against_capture(
    path: &Path,
    storage: &dyn CaptureStorage,
) -> Result<ReplayResult, ReplayError> {
    let observed = verify_canonical_input_ledger_file(path)?;
    let options = match observed.ledger.fault_plan.clone() {
        Some(plan) => ReplayOptions::with_fault_plan(
            observed.ledger.mode.clone(),
            observed.ledger.limits.clone(),
            plan,
        )?,
        None => ReplayOptions::new(observed.ledger.mode.clone(), observed.ledger.limits.clone())?,
    };
    let expected = complete_replay_without_wall_time(plan_capture_replay(storage, options)?)?;
    if observed.canonical_ledger_bytes() != expected.canonical_ledger_bytes() {
        return Err(ReplayError::CaptureReplayMismatch {
            expected: expected.ledger_sha256,
            observed: observed.ledger_sha256,
        });
    }
    Ok(observed)
}

fn complete_replay_without_wall_time(
    schedule: ReplaySchedule,
) -> Result<ReplayResult, ReplayError> {
    let mode = schedule.mode().clone();
    let mut session = ReplaySession::new(schedule);
    match mode {
        ReplayMode::Step => while session.step()?.is_some() {},
        ReplayMode::OriginalTime | ReplayMode::Accelerated { .. } => {
            while !session.is_complete() {
                let elapsed_nanos =
                    session
                        .next_scheduled_offset_nanos()
                        .ok_or(ReplayError::LedgerIntegrity {
                            reason: "timed replay has no pending scheduled offset",
                        })?;
                let _emissions = session.advance_to(elapsed_nanos)?;
            }
        }
    }
    session.finish()
}

fn validate_ledger(ledger: &CanonicalInputLedger) -> Result<(), ReplayError> {
    compare_version(
        "ledger schema",
        CANONICAL_INPUT_LEDGER_SCHEMA,
        &ledger.schema_version,
    )?;
    compare_version(
        "ordering",
        REPLAY_ORDERING_VERSION,
        &ledger.ordering_version,
    )?;
    compare_version("pacing", REPLAY_PACING_VERSION, &ledger.pacing_version)?;
    compare_version("input adapter", REPLAY_INPUT_ADAPTER, &ledger.input_adapter)?;
    if ledger.warning_capability || ledger.qualification != QUALIFICATION {
        return Err(ReplayError::LedgerIntegrity {
            reason: "qualification boundary does not match version 1",
        });
    }
    ledger.mode.validate()?;
    ledger.limits.validate()?;
    if ledger.captures.is_empty() {
        return Err(ReplayError::EmptyInput);
    }
    if ledger.captures.len() > ledger.limits.max_records {
        return Err(ReplayError::RecordLimitExceeded {
            actual: ledger.captures.len(),
            maximum: ledger.limits.max_records,
        });
    }
    let capture_count =
        u64::try_from(ledger.captures.len()).map_err(|_| ReplayError::Arithmetic {
            operation: "validate input record count",
        })?;
    let decision_count =
        u64::try_from(ledger.decisions.len()).map_err(|_| ReplayError::Arithmetic {
            operation: "validate decision count",
        })?;
    if ledger.input_record_count != capture_count || ledger.decision_count != decision_count {
        return Err(ReplayError::LedgerIntegrity {
            reason: "declared ledger counts do not match arrays",
        });
    }
    if ledger.decisions.is_empty() || ledger.decisions.len() > MAX_REPLAY_DECISIONS {
        return Err(ReplayError::DecisionLimitExceeded {
            actual: ledger.decisions.len(),
            maximum: MAX_REPLAY_DECISIONS,
        });
    }
    let mut record_ids = BTreeSet::new();
    for (index, capture) in ledger.captures.iter().enumerate() {
        let ordinal = u64::try_from(index).map_err(|_| ReplayError::Arithmetic {
            operation: "validate capture ordinal",
        })?;
        if capture.capture_ordinal != ordinal {
            return Err(ReplayError::LedgerIntegrity {
                reason: "capture ordinals are not contiguous",
            });
        }
        validate_hashes(capture)?;
        let _identity = replay_identity_to_domain(&capture.identity)?;
        let _arrival_utc = UtcTimestamp::from_unix_nanos(capture.arrival_utc_unix_nanos)?;
        if capture.payload_size_bytes == 0 {
            return Err(ReplayError::LedgerIntegrity {
                reason: "capture reference has an empty payload",
            });
        }
        if !record_ids.insert(capture.record_id.clone()) {
            return Err(ReplayError::DuplicateInputRecord {
                record_id: capture.record_id.clone(),
            });
        }
    }
    let captured_span = ledger
        .captures
        .last()
        .ok_or(ReplayError::EmptyInput)?
        .arrival_utc_unix_nanos
        .checked_sub(
            ledger
                .captures
                .first()
                .ok_or(ReplayError::EmptyInput)?
                .arrival_utc_unix_nanos,
        )
        .ok_or(ReplayError::Arithmetic {
            operation: "validate captured UTC span",
        })?;
    let captured_span = u64::try_from(captured_span).map_err(|_| ReplayError::LedgerIntegrity {
        reason: "canonical capture order produced a negative UTC span",
    })?;
    if captured_span > ledger.limits.max_capture_span_nanos {
        return Err(ReplayError::CaptureSpanExceeded {
            actual: captured_span,
            maximum: ledger.limits.max_capture_span_nanos,
        });
    }
    for window in ledger.captures.windows(2) {
        if compare_capture_reference(&window[0], &window[1]) == Ordering::Greater {
            return Err(ReplayError::LedgerIntegrity {
                reason: "capture references violate canonical order",
            });
        }
    }

    let expected_capture_set = hash_json("capture set", &ledger.captures)?;
    compare_hash(
        "capture_set_sha256",
        &expected_capture_set,
        &ledger.capture_set_sha256,
    )?;
    let configuration = ReplayConfigurationIdentity {
        ordering_version: REPLAY_ORDERING_VERSION,
        pacing_version: REPLAY_PACING_VERSION,
        input_adapter: REPLAY_INPUT_ADAPTER,
        mode: &ledger.mode,
        limits: &ledger.limits,
        fault_plan: ledger.fault_plan.as_ref(),
    };
    let expected_configuration = hash_json("replay configuration", &configuration)?;
    compare_hash(
        "configuration_sha256",
        &expected_configuration,
        &ledger.configuration_sha256,
    )?;
    match (&ledger.fault_plan, &ledger.fault_plan_sha256) {
        (Some(plan), Some(observed)) => {
            plan.validate()?;
            let expected = hash_json("replay fault plan", plan)?;
            compare_hash("fault_plan_sha256", &expected, observed)?;
        }
        (None, None) => {}
        _ => {
            return Err(ReplayError::LedgerIntegrity {
                reason: "fault plan and fault-plan hash presence disagree",
            });
        }
    }
    let expected_replay_id = hash_json(
        "replay identity",
        &ReplayIdentityHashInput {
            schema_version: CANONICAL_INPUT_LEDGER_SCHEMA,
            capture_set_sha256: &ledger.capture_set_sha256,
            configuration_sha256: &ledger.configuration_sha256,
        },
    )?;
    compare_hash("replay_id", &expected_replay_id, &ledger.replay_id)?;
    let expected_evidence = if ledger.fault_plan.is_some() {
        EvidenceClass::SyntheticFaultInjection
    } else {
        derive_replay_evidence(
            ledger
                .captures
                .iter()
                .map(|capture| capture.input_evidence_class),
        )
    };
    if ledger.replay_evidence_class != expected_evidence {
        return Err(ReplayError::LedgerIntegrity {
            reason: "replay evidence class does not follow input provenance",
        });
    }

    let mut seen_faults = BTreeSet::new();
    let mut referenced_captures = BTreeSet::new();
    for (index, decision) in ledger.decisions.iter().enumerate() {
        let ordinal = u64::try_from(index).map_err(|_| ReplayError::Arithmetic {
            operation: "validate decision ordinal",
        })?;
        if decision.decision_ordinal != ordinal {
            return Err(ReplayError::LedgerIntegrity {
                reason: "decision ordinals are not contiguous",
            });
        }
        let source_index = usize::try_from(decision.source_capture_ordinal).map_err(|_| {
            ReplayError::LedgerIntegrity {
                reason: "source capture ordinal cannot be represented",
            }
        })?;
        let capture = ledger
            .captures
            .get(source_index)
            .ok_or(ReplayError::LedgerIntegrity {
                reason: "decision references an absent capture",
            })?;
        let _inserted = referenced_captures.insert(decision.source_capture_ordinal);
        validate_decision_input(decision, capture)?;
        let original_delta = capture
            .arrival_utc_unix_nanos
            .checked_sub(ledger.captures[0].arrival_utc_unix_nanos)
            .ok_or(ReplayError::Arithmetic {
                operation: "validate original virtual offset",
            })?;
        let expected_original =
            u64::try_from(original_delta).map_err(|_| ReplayError::LedgerIntegrity {
                reason: "original virtual offset became negative",
            })?;
        if decision.original_virtual_offset_nanos != expected_original
            || decision.effective_virtual_offset_nanos > ledger.limits.max_capture_span_nanos
            || decision.scheduled_offset_nanos
                != ledger
                    .mode
                    .scheduled_offset(decision.effective_virtual_offset_nanos)
            || decision.output_evidence_class != ledger.replay_evidence_class
        {
            return Err(ReplayError::LedgerIntegrity {
                reason: "decision virtual time, schedule, or output evidence is inconsistent",
            });
        }
        validate_applied_faults(decision, ledger.fault_plan.as_ref(), &mut seen_faults)?;
        validate_fault_effects(decision, ledger.fault_plan.as_ref())?;
        if ledger.fault_plan.is_none()
            && (decision.source_capture_ordinal != decision.decision_ordinal
                || decision.action != ReplayAction::Deliver
                || decision.input_payload_sha256 != decision.output_payload_sha256
                || decision.input_identity != decision.output_identity
                || decision.arrival_utc_unix_nanos != decision.output_arrival_utc_unix_nanos
                || decision.arrival_monotonic_nanos != decision.output_arrival_monotonic_nanos
                || decision.original_virtual_offset_nanos
                    != decision.effective_virtual_offset_nanos)
        {
            return Err(ReplayError::LedgerIntegrity {
                reason: "fault-free decision changed verified capture provenance or bytes",
            });
        }
        let expected_decision_id = decision_id(&ledger.replay_id, decision)?;
        compare_hash("decision_id", &expected_decision_id, &decision.decision_id)?;
    }
    if referenced_captures.len() != ledger.captures.len() {
        return Err(ReplayError::LedgerIntegrity {
            reason: "one or more immutable captures have no replay decision",
        });
    }
    if let Some(plan) = &ledger.fault_plan {
        if seen_faults.len() != plan.faults.len()
            || plan
                .faults
                .iter()
                .any(|fault| !seen_faults.contains(fault.fault_id()))
        {
            return Err(ReplayError::LedgerIntegrity {
                reason: "one or more registered replay faults are absent from decisions",
            });
        }
    } else if ledger.decisions.len() != ledger.captures.len() {
        return Err(ReplayError::LedgerIntegrity {
            reason: "fault-free replay must emit exactly one decision per capture",
        });
    }
    if !matches!(ledger.mode, ReplayMode::Step) {
        for window in ledger.decisions.windows(2) {
            if window[0].scheduled_offset_nanos > window[1].scheduled_offset_nanos {
                return Err(ReplayError::LedgerIntegrity {
                    reason: "timed replay decisions are not in scheduled order",
                });
            }
        }
    }
    Ok(())
}

fn validate_hashes(capture: &ReplayCaptureReference) -> Result<(), ReplayError> {
    for value in [
        &capture.record_id,
        &capture.chunk_id,
        &capture.manifest_sha256,
        &capture.payload_sha256,
    ] {
        let _hash = ContentHash::from_hex(value)?;
    }
    Ok(())
}

fn validate_decision_input(
    decision: &CanonicalInputDecision,
    capture: &ReplayCaptureReference,
) -> Result<(), ReplayError> {
    if decision.input_record_id != capture.record_id
        || decision.input_chunk_id != capture.chunk_id
        || decision.input_manifest_sha256 != capture.manifest_sha256
        || decision.input_payload_sha256 != capture.payload_sha256
        || decision.input_identity != capture.identity
        || decision.arrival_utc_unix_nanos != capture.arrival_utc_unix_nanos
        || decision.arrival_monotonic_nanos != capture.arrival_monotonic_nanos
        || decision.input_evidence_class != capture.input_evidence_class
    {
        return Err(ReplayError::LedgerIntegrity {
            reason: "decision input provenance does not match its capture reference",
        });
    }
    let _output_hash = ContentHash::from_hex(&decision.output_payload_sha256)?;
    let _output_identity = replay_identity_to_domain(&decision.output_identity)?;
    let _output_utc = UtcTimestamp::from_unix_nanos(decision.output_arrival_utc_unix_nanos)?;
    Ok(())
}

fn validate_applied_faults(
    decision: &CanonicalInputDecision,
    plan: Option<&ReplayFaultPlan>,
    seen_faults: &mut BTreeSet<String>,
) -> Result<(), ReplayError> {
    let mut decision_faults = BTreeSet::new();
    let mut previous_plan_index = None;
    for applied in &decision.applied_faults {
        if !decision_faults.insert(applied.fault_id.clone()) {
            return Err(ReplayError::LedgerIntegrity {
                reason: "a decision repeats the same applied fault",
            });
        }
        let (plan_index, registered) = plan
            .and_then(|plan| {
                plan.faults
                    .iter()
                    .enumerate()
                    .find(|(_, fault)| fault.fault_id() == applied.fault_id)
            })
            .ok_or(ReplayError::LedgerIntegrity {
                reason: "decision references an unregistered replay fault",
            })?;
        if previous_plan_index.is_some_and(|previous| plan_index <= previous) {
            return Err(ReplayError::LedgerIntegrity {
                reason: "applied faults do not preserve registered plan order",
            });
        }
        previous_plan_index = Some(plan_index);
        let expected_parameters = hash_json("replay fault parameters", registered)?;
        if applied.kind != fault_kind(registered)
            || applied.parameters_sha256 != expected_parameters
        {
            return Err(ReplayError::LedgerIntegrity {
                reason: "applied fault kind or parameter hash does not match registration",
            });
        }
        if !fault_targets_decision(registered, decision) {
            return Err(ReplayError::LedgerIntegrity {
                reason: "applied replay fault does not target this decision input",
            });
        }
        let _inserted = seen_faults.insert(applied.fault_id.clone());
    }
    Ok(())
}

fn fault_targets_decision(fault: &ReplayFault, decision: &CanonicalInputDecision) -> bool {
    match fault {
        ReplayFault::Delay { record_id, .. }
        | ReplayFault::Duplicate { record_id, .. }
        | ReplayFault::Loss { record_id, .. }
        | ReplayFault::CorruptByte { record_id, .. }
        | ReplayFault::ClockOffset { record_id, .. }
        | ReplayFault::ClipBytes { record_id, .. } => decision.input_record_id == *record_id,
        ReplayFault::Reorder {
            first_record_id,
            second_record_id,
            ..
        } => {
            decision.input_record_id == *first_record_id
                || decision.input_record_id == *second_record_id
        }
        ReplayFault::StreamOutage {
            source_canonical,
            start_offset_nanos,
            end_offset_nanos,
            ..
        } => {
            decision.input_identity.source_canonical == *source_canonical
                && (*start_offset_nanos..*end_offset_nanos)
                    .contains(&decision.original_virtual_offset_nanos)
        }
        ReplayFault::ConcurrentSynthetic {
            template_record_id, ..
        } => decision.input_record_id == *template_record_id,
    }
}

fn validate_fault_effects(
    decision: &CanonicalInputDecision,
    plan: Option<&ReplayFaultPlan>,
) -> Result<(), ReplayError> {
    let Some(plan) = plan else {
        return Ok(());
    };
    let mut expected_action = ReplayAction::Deliver;
    let mut expected_utc = decision.arrival_utc_unix_nanos;
    let mut expected_monotonic = decision.arrival_monotonic_nanos;
    let mut expected_effective = decision.original_virtual_offset_nanos;
    let mut payload_may_change = false;
    let mut has_reorder = false;
    let mut concurrent = None;

    for applied in &decision.applied_faults {
        let registered = plan
            .faults
            .iter()
            .find(|fault| fault.fault_id() == applied.fault_id)
            .ok_or(ReplayError::LedgerIntegrity {
                reason: "applied fault disappeared during effect validation",
            })?;
        match registered {
            ReplayFault::Delay {
                fault_id,
                delay_nanos,
                ..
            } => {
                expected_effective =
                    expected_effective
                        .checked_add(*delay_nanos)
                        .ok_or_else(|| ReplayError::FaultRange {
                            fault_id: fault_id.clone(),
                            reason: "delay overflowed during ledger validation",
                        })?;
            }
            ReplayFault::Reorder { .. } => has_reorder = true,
            ReplayFault::Duplicate { .. } => {}
            ReplayFault::Loss { .. } | ReplayFault::StreamOutage { .. } => {
                expected_action = ReplayAction::Drop;
            }
            ReplayFault::CorruptByte { .. } | ReplayFault::ClipBytes { .. } => {
                payload_may_change = true;
            }
            ReplayFault::ClockOffset {
                fault_id,
                utc_offset_nanos,
                monotonic_offset_nanos,
                ..
            } => {
                expected_utc = expected_utc.checked_add(*utc_offset_nanos).ok_or_else(|| {
                    ReplayError::FaultRange {
                        fault_id: fault_id.clone(),
                        reason: "UTC clock offset overflowed during ledger validation",
                    }
                })?;
                let _validated_utc = UtcTimestamp::from_unix_nanos(expected_utc)?;
                expected_monotonic = add_signed_u64(expected_monotonic, *monotonic_offset_nanos)
                    .ok_or_else(|| ReplayError::FaultRange {
                        fault_id: fault_id.clone(),
                        reason: "monotonic offset overflowed during ledger validation",
                    })?;
            }
            ReplayFault::ConcurrentSynthetic { .. } => {
                if concurrent.replace(registered).is_some() {
                    return Err(ReplayError::LedgerIntegrity {
                        reason: "one decision references multiple concurrent synthetic faults",
                    });
                }
            }
        }
    }

    if let Some(ReplayFault::ConcurrentSynthetic {
        fault_id,
        provider_id,
        endpoint_id,
        session_id,
        source_original,
        source_canonical,
        sequence,
        utc_offset_nanos,
        monotonic_offset_nanos,
        ..
    }) = concurrent
    {
        if decision.applied_faults.len() != 1 {
            return Err(ReplayError::LedgerIntegrity {
                reason: "concurrent synthetic decision inherited an unrelated fault",
            });
        }
        let expected_identity = ReplayRecordIdentity {
            provider_id: provider_id.clone(),
            endpoint_id: endpoint_id.clone(),
            session_id: session_id.clone(),
            source_original: source_original.clone(),
            source_canonical: source_canonical.clone(),
            sequence: *sequence,
        };
        let output_utc = decision
            .arrival_utc_unix_nanos
            .checked_add(*utc_offset_nanos)
            .ok_or_else(|| ReplayError::FaultRange {
                fault_id: fault_id.clone(),
                reason: "concurrent synthetic UTC overflowed during ledger validation",
            })?;
        let _validated_utc = UtcTimestamp::from_unix_nanos(output_utc)?;
        let output_monotonic = add_signed_u64(
            decision.arrival_monotonic_nanos,
            *monotonic_offset_nanos,
        )
        .ok_or_else(|| ReplayError::FaultRange {
            fault_id: fault_id.clone(),
            reason: "concurrent synthetic monotonic time overflowed during ledger validation",
        })?;
        let effective = add_signed_u64(decision.original_virtual_offset_nanos, *utc_offset_nanos)
            .ok_or_else(|| ReplayError::FaultRange {
            fault_id: fault_id.clone(),
            reason: "concurrent synthetic virtual time overflowed during ledger validation",
        })?;
        if decision.output_identity != expected_identity
            || decision.output_arrival_utc_unix_nanos != output_utc
            || decision.output_arrival_monotonic_nanos != output_monotonic
            || decision.effective_virtual_offset_nanos != effective
            || decision.output_payload_sha256 != decision.input_payload_sha256
            || decision.action != ReplayAction::Deliver
        {
            return Err(ReplayError::LedgerIntegrity {
                reason: "concurrent synthetic decision does not match its registration",
            });
        }
        return Ok(());
    }

    if decision.output_identity != decision.input_identity
        || decision.output_arrival_utc_unix_nanos != expected_utc
        || decision.output_arrival_monotonic_nanos != expected_monotonic
        || decision.action != expected_action
        || (!has_reorder && decision.effective_virtual_offset_nanos != expected_effective)
        || (!payload_may_change && decision.output_payload_sha256 != decision.input_payload_sha256)
    {
        return Err(ReplayError::LedgerIntegrity {
            reason: "fault-adjusted decision does not match its registered effects",
        });
    }
    Ok(())
}

fn compare_capture_reference(
    left: &ReplayCaptureReference,
    right: &ReplayCaptureReference,
) -> Ordering {
    (
        left.arrival_utc_unix_nanos,
        left.identity.provider_id.as_str(),
        left.identity.endpoint_id.as_str(),
        left.identity.session_id.as_str(),
        left.arrival_monotonic_nanos,
        left.identity.source_canonical.as_str(),
        left.identity.source_original.as_str(),
        left.identity.sequence,
        left.record_id.as_str(),
    )
        .cmp(&(
            right.arrival_utc_unix_nanos,
            right.identity.provider_id.as_str(),
            right.identity.endpoint_id.as_str(),
            right.identity.session_id.as_str(),
            right.arrival_monotonic_nanos,
            right.identity.source_canonical.as_str(),
            right.identity.source_original.as_str(),
            right.identity.sequence,
            right.record_id.as_str(),
        ))
}

fn derive_replay_evidence(values: impl Iterator<Item = EvidenceClass>) -> EvidenceClass {
    values
        .map(replay_evidence_for_input)
        .max_by_key(|value| evidence_weakness(*value))
        .unwrap_or(EvidenceClass::ComponentOnly)
}

const fn replay_evidence_for_input(value: EvidenceClass) -> EvidenceClass {
    match value {
        EvidenceClass::Prospective | EvidenceClass::CapturedLatencyReplay => {
            EvidenceClass::CapturedLatencyReplay
        }
        EvidenceClass::ModeledLatencyReplay => EvidenceClass::ModeledLatencyReplay,
        EvidenceClass::HistoricalScientificReplay => EvidenceClass::HistoricalScientificReplay,
        EvidenceClass::SyntheticFaultInjection => EvidenceClass::SyntheticFaultInjection,
        EvidenceClass::ComponentOnly => EvidenceClass::ComponentOnly,
    }
}

const fn evidence_weakness(value: EvidenceClass) -> u8 {
    match value {
        EvidenceClass::Prospective => 0,
        EvidenceClass::CapturedLatencyReplay => 1,
        EvidenceClass::ModeledLatencyReplay => 2,
        EvidenceClass::HistoricalScientificReplay => 3,
        EvidenceClass::SyntheticFaultInjection => 4,
        EvidenceClass::ComponentOnly => 5,
    }
}

fn compare_version(
    kind: &'static str,
    expected: &'static str,
    observed: &str,
) -> Result<(), ReplayError> {
    if observed == expected {
        Ok(())
    } else {
        Err(ReplayError::UnsupportedVersion {
            kind,
            observed: observed.to_owned(),
            expected,
        })
    }
}

fn compare_hash(field: &'static str, expected: &str, observed: &str) -> Result<(), ReplayError> {
    let _observed_hash = ContentHash::from_hex(observed)?;
    if expected == observed {
        Ok(())
    } else {
        Err(ReplayError::HashMismatch {
            field,
            expected: expected.to_owned(),
            observed: observed.to_owned(),
        })
    }
}

fn hash_json(kind: &'static str, value: &impl Serialize) -> Result<String, ReplayError> {
    let bytes = serde_json::to_vec(value).map_err(|source| ReplayError::Json {
        operation: kind,
        source,
    })?;
    Ok(sha256_hex(&bytes))
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    ContentHash::from_bytes(digest).to_hex()
}

/// Typed deterministic replay failures.
#[derive(Debug, Error)]
pub enum ReplayError {
    #[error(transparent)]
    Capture(#[from] CaptureError),
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error("replay input contains no finalized capture")]
    EmptyInput,
    #[error("replay record limit must be between 1 and {maximum}, not {actual}")]
    InvalidRecordLimit { actual: usize, maximum: usize },
    #[error("replay span limit must be between 1 and {maximum} ns, not {actual} ns")]
    InvalidSpanLimit { actual: u64, maximum: u64 },
    #[error("accelerated replay speedup must be between 1 and {maximum}, not {actual}")]
    InvalidSpeedup { actual: u32, maximum: u32 },
    #[error("replay contains {actual} records, exceeding configured maximum {maximum}")]
    RecordLimitExceeded { actual: usize, maximum: usize },
    #[error("replay captured UTC span {actual} ns exceeds configured maximum {maximum} ns")]
    CaptureSpanExceeded { actual: u64, maximum: u64 },
    #[error("duplicate replay input record identity `{record_id}`")]
    DuplicateInputRecord { record_id: String },
    #[error("replay arithmetic failed while attempting to {operation}")]
    Arithmetic { operation: &'static str },
    #[error("cannot call replay method `{method}` for {mode} mode")]
    WrongExecutionMethod {
        mode: &'static str,
        method: &'static str,
    },
    #[error("virtual replay clock moved backwards from {previous} ns to {current} ns")]
    VirtualClockMovedBackwards { previous: u64, current: u64 },
    #[error("cannot finalize replay with {remaining} decision(s) still pending")]
    IncompleteReplay { remaining: usize },
    #[error("canonical replay ledger is {actual} bytes, exceeding maximum {maximum}")]
    LedgerTooLarge { actual: usize, maximum: usize },
    #[error("replay fault plan is {actual} bytes, exceeding maximum {maximum}")]
    FaultPlanTooLarge { actual: usize, maximum: usize },
    #[error("replay fault count must be between 1 and {maximum}, not {actual}")]
    InvalidFaultCount { actual: usize, maximum: usize },
    #[error("duplicate replay fault ID `{fault_id}`")]
    DuplicateFaultId { fault_id: String },
    #[error("invalid replay fault `{fault_id}`: {reason}")]
    InvalidFault {
        fault_id: String,
        reason: &'static str,
    },
    #[error("replay fault target record `{record_id}` is absent")]
    FaultTargetNotFound { record_id: String },
    #[error("replay fault `{fault_id}` range is invalid: {reason}")]
    FaultRange {
        fault_id: String,
        reason: &'static str,
    },
    #[error("replay fault `{fault_id}` conflicts with the plan: {reason}")]
    FaultConflict {
        fault_id: String,
        reason: &'static str,
    },
    #[error("fault-adjusted replay contains {actual} decisions, exceeding maximum {maximum}")]
    DecisionLimitExceeded { actual: usize, maximum: usize },
    #[error("canonical ledger output path is not a file path: {path}")]
    InvalidLedgerPath { path: PathBuf },
    #[error("immutable canonical ledger already exists: {path}")]
    ImmutableLedgerExists { path: PathBuf },
    #[error("ledger filesystem operation `{operation}` failed for `{path}`: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not {operation}: {source}")]
    Json {
        operation: &'static str,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported {kind} `{observed}`; expected `{expected}`")]
    UnsupportedVersion {
        kind: &'static str,
        observed: String,
        expected: &'static str,
    },
    #[error("canonical replay ledger integrity failure: {reason}")]
    LedgerIntegrity { reason: &'static str },
    #[error("canonical replay ledger bytes are valid JSON but not canonical compact JSON")]
    NonCanonicalLedger,
    #[error(
        "canonical ledger does not match replay regenerated from immutable captures: expected {expected}, observed {observed}"
    )]
    CaptureReplayMismatch { expected: String, observed: String },
    #[error(
        "canonical replay hash field `{field}` mismatch: expected {expected}, observed {observed}"
    )]
    HashMismatch {
        field: &'static str,
        expected: String,
        observed: String,
    },
}

impl ReplayError {
    fn io(operation: &'static str, path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            operation,
            path: path.into(),
            source,
        }
    }
}
