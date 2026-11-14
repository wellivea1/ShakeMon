//! Runs frozen private archive records through ADR-0041 Stage 1.
//!
//! The wrapper is deliberately value-free. It verifies the frozen acquisition
//! receipt and every selected object, admits and normalizes the first 400
//! records per explicitly declared stream through production seams, then uses
//! the production coverage-watermark runner and shared detector-input pipeline.
//! It reports eligibility denominators and the frozen comparison-edge floor;
//! it never serializes samples, StationXML bodies, or local paths.
//!
//! Legacy EXP-0005 usage (one or more exact station specifications):
//!
//! ```text
//! cargo run -p eew-core --example gate_a_coverage -- \
//!   <corpus-root> \
//!   <stationxml-object> <phase-nanos> <vertical-object> <north-horizontal-object> <east-horizontal-object> \
//!   [<stationxml-object> <phase-nanos> <vertical-object> <north-horizontal-object> <east-horizontal-object> ...]
//! ```
//!
//! Object arguments are receipt-relative paths without the `.ms` suffix for
//! waveform objects. The station-local phase is explicit frozen configuration,
//! not inferred from the first record. Roles are supplied by argument position
//! and checked against exact StationXML geometry. They are never inferred from
//! a channel suffix or runtime arrival order.
//!
//! `EEW_GATE_A_RESULT_PATH` is mandatory and must name a new absolute file
//! outside every Git worktree. The result is written atomically without
//! overwriting an existing file.
//!
//! Registered event-rich usage is hash-bound rather than positional:
//!
//! ```text
//! cargo run --locked --release -p eew-core --example gate_a_coverage -- \
//!   event-rich <private-object-root> <private-acquisition-receipt> \
//!   <run-configuration-json> <run-configuration-sha256> <registered-run-id>
//! ```
//!
//! The strict `eew.gate-a-event-rich-run-configuration/1` document owns the
//! exact intervals, stations, roles, provider keys, object hashes, four run
//! orders, corpus receipt, limits, and claim boundary. It contains no local
//! paths. The object root and acquisition receipt must be outside every Git
//! worktree; result output continues to use `EEW_GATE_A_RESULT_PATH`.
//!
//! After all four independently written results exist, evaluate them without
//! opening a partial result:
//!
//! ```text
//! cargo run --locked --release -p eew-core --example gate_a_coverage -- \
//!   event-rich-evaluate <run-configuration-json> <run-configuration-sha256> \
//!   <stage-1-result-1> <stage-1-result-2> <stage-1-result-3> <stage-1-result-4>
//! ```
//!
//! `EEW_GATE_A_EVALUATION_PATH` is mandatory for the atomic, no-clobber,
//! outside-Git evaluation output. An individual run can never authorize Stage
//! 2; only the evaluator checks both floors and every registered cross-run
//! equality.
//!
//! Once that evaluation authorizes Stage 2, export the exact production values
//! and coefficient lineage for the separately locked offline reference tool:
//!
//! ```text
//! cargo run --locked --release -p eew-core --example gate_a_coverage -- \
//!   event-rich-stage-2-export <private-object-root> <private-acquisition-receipt> \
//!   <run-configuration-json> <run-configuration-sha256> \
//!   <stage-1-evaluation-json> <stage-1-evaluation-sha256>
//! ```
//!
//! `EEW_GATE_A_STAGE_2_PRODUCTION_PATH` must name a new absolute file outside
//! every Git worktree. Unlike Stage 1, this private artifact contains derived
//! production values. It is capped at 256 MiB and is never publishable.
//!
//! EXP-0012 uses its separately frozen value-free record plan and the native
//! sensitivity/passband production seam:
//!
//! ```text
//! cargo run --locked --release -p eew-core --example gate_a_coverage -- \
//!   event-rich-exp0012-native-passband-export <private-object-root> \
//!   <private-acquisition-receipt> <run-configuration-json> \
//!   <run-configuration-sha256> <value-free-plan-json> \
//!   <value-free-plan-sha256> <exp0012-registration-sha256>
//! ```
//!
//! `EEW_GATE_A_EXP0012_PRODUCTION_PATH` must name a new absolute file outside
//! every Git worktree. The command retains derived scalar/passband values and
//! exact raw-record/source-sample owners, but no provider raw sample values.
//!
//! EXP-0013 preserves GSC acceleration and PASC velocity as distinct typed
//! native quantities under a new plan and registration:
//!
//! ```text
//! cargo run --locked --offline --release -p eew-core --example gate_a_coverage -- \
//!   event-rich-exp0013-typed-native-passband-export <private-object-root> \
//!   <private-acquisition-receipt> <run-configuration-json> \
//!   <run-configuration-sha256> <value-free-plan-json> \
//!   <value-free-plan-sha256> <exp0013-registration-sha256>
//! ```
//!
//! `EEW_GATE_A_EXP0013_PRODUCTION_PATH` has the same fresh, outside-Git,
//! no-clobber boundary. The new export carries the exact per-stream physical
//! unit and never converts or pools acceleration and velocity.
//!
//! ADR-0077 adds a project-authored composed public contract through the same
//! EXP-0013 production planner/exporter without authorizing another private
//! attempt:
//!
//! ```text
//! cargo run --locked -p eew-core --example gate_a_coverage -- \
//!   event-rich-adr0077-public-fixture <new-absolute-output-directory>
//! ```
//!
//! The output must be outside every Git worktree and is no-clobber. It binds
//! miniSEED 2 Steim-2 big-endian multi-frame and INT16 big-endian records,
//! authored StationXML, production-admitted integer samples, and the exact
//! deterministic Rust artifact for the locked Python reference evaluator.
//! It contains no provider or private data and proves no natural-waveform,
//! detector, latency, warning, or operational property.
//!
//! EXP-0014 first runs its separately registered exact-profile header preflight:
//!
//! ```text
//! EEW_GATE_A_EXP0014_PROFILE_PREFLIGHT_PATH=/absolute/new/preflight.json \
//! cargo run --locked --offline --release -p eew-core --example gate_a_coverage -- \
//!   event-rich-exp0014-profile-preflight <private-object-root> \
//!   <private-acquisition-receipt> <run-configuration-json> \
//!   <run-configuration-sha256> <exp0014-registration-sha256>
//! ```
//!
//! This command inspects only immutable identities and strictly bounded
//! miniSEED headers. It emits no sample amplitude and records
//! `insufficient_evidence` for an unknown or unqualified profile.
//!
//! EXP-0015 inventories the exact observed normalized header profiles without
//! decoding or interpreting a sample payload:
//!
//! ```text
//! EEW_GATE_A_EXP0015_PROFILE_INVENTORY_PATH=/absolute/new/inventory.json \
//! cargo run --locked --offline --release -p eew-core --example gate_a_coverage -- \
//!   event-rich-exp0015-observed-miniseed-header-profile-inventory \
//!   <private-object-root> <private-acquisition-receipt> \
//!   <run-configuration-json> <run-configuration-sha256> \
//!   <exp0015-registration-sha256>
//! ```
//!
//! Its one atomic artifact is profile-discovery evidence only. It cannot
//! qualify a profile or establish DSP, detector, latency, warning, or
//! operational behavior.
//!
//! EXP-0017 retains its terminal fresh preflight, plan, and production readers:
//!
//! ```text
//!   event-rich-exp0017-observed-profile-preflight \
//!   <private-object-root> <private-acquisition-receipt> \
//!   <run-configuration-json> <run-configuration-sha256> \
//!   <exp0017-registration-sha256>
//!   event-rich-exp0017-observed-profile-qualified-admitted-sample-plan \
//!   <private-object-root> <private-acquisition-receipt> \
//!   <run-configuration-json> <run-configuration-sha256> \
//!   <profile-preflight-json> <profile-preflight-sha256> \
//!   <exp0017-registration-sha256>
//!   event-rich-exp0017-observed-profile-qualified-admitted-sample-export \
//!   <private-object-root> <private-acquisition-receipt> \
//!   <run-configuration-json> <run-configuration-sha256> \
//!   <profile-preflight-json> <profile-preflight-sha256> \
//!   <value-free-plan-json> <value-free-plan-sha256> \
//!   <exp0017-registration-sha256>
//! ```
//!
//! EXP-0018 adds distinct header-only count-domain commitments. Both output
//! paths must be new, absolute, outside Git, and share one otherwise-empty
//! parent. Their combined serialized size is capped at 8 MiB:
//!
//! ```text
//! EEW_GATE_A_EXP0018_PROFILE_PREFLIGHT_PATH=/absolute/new/preflight.json \
//!   event-rich-exp0018-qualified-count-profile-preflight \
//!   <private-object-root> <private-acquisition-receipt> \
//!   <run-configuration-json> <run-configuration-sha256> \
//!   <exp0018-registration-sha256>
//! EEW_GATE_A_EXP0018_PLAN_PATH=/absolute/new/plan.json \
//!   event-rich-exp0018-qualified-count-domain-plan \
//!   <private-object-root> <private-acquisition-receipt> \
//!   <run-configuration-json> <run-configuration-sha256> \
//!   <profile-preflight-json> <profile-preflight-sha256> \
//!   <exp0018-registration-sha256>
//! EEW_GATE_A_EXP0018_PRODUCTION_DIRECTORY=/absolute/new/production \
//!   event-rich-exp0018-qualified-count-domain-export \
//!   <private-object-root> <private-acquisition-receipt> \
//!   <run-configuration-json> <run-configuration-sha256> \
//!   <profile-preflight-json> <profile-preflight-sha256> \
//!   <value-free-plan-json> <value-free-plan-sha256> \
//!   <exp0018-registration-sha256>
//! ```
//!
//! The preflight and plan contain only header identities, topology commitments,
//! metadata provenance, and count-domain claim limits; they decode no samples.
//! The production export performs the full decode and keeps admitted integers
//! separate from filtered candidate values for the independent reference.
//! The commands do not authorize private execution by themselves.
//!
//! Ordinary development uses a distinct command and artifact identity, with
//! the same qualified production path and an explicit development request:
//!
//! ```text
//! event-rich-qualified-count-development-export <object-root> <receipt-json> \
//!   <configuration-json> <configuration-sha256> \
//!   <development-request-json> <development-request-sha256> <new-output-directory> \
//!   [first_sample_anchor|zero_state]
//!
//! `event-rich-qualified-count-candidate-development` takes the same arguments,
//! requires first_sample_anchor, and records the two unselected Rust methods
//! with frame health, timing, ownership and exclusions. It selects no baseline.
//! ```
//!
//! It validates declared stations/channels/days before samples, does not contact
//! a provider, and does not constitute a registered EXP-0018 execution.
//! Development defaults to the versioned first-sample anchor; zero_state retains
//! the previous development baseline without changing its frozen experiment.
//!
//! The separate physical development exporter retains admitted bits, scalar
//! values, exact corrected/resampled/canonical series, metadata, slice owners,
//! validity and unavailable states through the picker-consumed production path:
//!
//! ```text
//! event-rich-physical-detector-input-development-export <object-root> <receipt-json> \
//!   <physical-configuration-json> <configuration-sha256> \
//!   <development-request-json> <development-request-sha256> <new-absolute-result-json> [declared-run-id]
//! ```
//!
//! Its distinct configuration uses schema
//! `eew.physical-detector-input-development-run-configuration/1`, runner
//! `eew-core/physical-detector-input-development/1` and result
//! `eew.physical-detector-input-development-production/1`. It reuses the bounded
//! native 100 Hz/target 50 Hz three-component configuration fields, ordinary
//! development request/receipt checks and coverage-watermark production replay.
//! It permits at most two intervals, 16,384 frames, 32,768 records, 16,384 samples
//! per record and 128 MiB. Output is atomic, outside Git and no-clobber. It
//! authorizes no registered trial, physical/vector Gate A, tuning or selection.
//! `event-rich-physical-station-input-development-check` accepts the same bounded
//! arguments and wraps that exact export with a real StationProcessor input-mask
//! check. Its engineering probe hashes consumed values and emits no candidates
//! or picks; it does not select or evaluate a detector on natural data.
//! `event-rich-physical-station-products-development` takes the same arguments
//! as the physical export. `event-rich-physical-station-diagnostics-development`
//! also takes these arguments and returns a /2 wrapper with opt-in actual
//! detector state ranges, noise updates, typed pick rejections, refinement waits
//! and pending candidates discarded by resets. Ranges are half-open original
//! canonical array indices. Numeric rejection fields retain exact f64 bits,
//! including nonfinite values.
//! Accepted picks additionally retain their actual polarization, crossing-split
//! amplitude evolution, P-path first motion, history and sample-index bounds,
//! with exact f64 bits; these measurements explain unselected phase assessments.
//! These are observed algorithm states, with no
//! selected/calibrated readiness, phase truth or latency claim. The original
//! /1 products mode remains available with its unchanged output contract.
//! For separately acquired metadata, bind its original receipt in
//! `corpus.metadata_acquisition_receipt_sha256` and append
//! `--metadata-receipt <prior-receipt-json>`. The waveform receipt must bind
//! that same prior hash; both receipts and their distinct times are checked.
//!
//! Both products modes require explicit configuration /5 or /6 and feed all admitted physical frames to
//! independent StationProcessor owners with fixed unselected recursive STA/LTA
//! and Baer-Kradolfer configurations. Complete products, parent-frame references,
//! cumulative/per-frame statistics, resets and precision receipts are retained.
//! Whole-record padding is marked separately from the requested interval.
//! In the /1 products mode, individual declined-pick reasons and method noise/warmup ranges are unavailable;
//! no labels or readiness denominators are inferred. Any scientific error refuses
//! the complete output. Synthetic processing clocks establish no warning latency.
//! Existing value exports and input probes retain their earlier formats/behavior.

//! Configuration/runner/result generation /2 explicitly selects the versioned
//! CompleteAnchorV4 corrector, which admits positive sub-Nyquist sensitivity
//! anchors outside the target band and a bounded two-zero/five-pole family.
//! Generation /1 retains LegacyV3 and its prior bytes/refusals. Both generations
//! retain the same target, limits, clocks and scientific qualification boundary.
//! Generation /3 retains the /2 numerical path and stores one full processing
//! summary per frame with shared corrected/resampled bases. The offline
//! eew_reference.physical_development reader reconstructs the /2 frame structure
//! without changing any values, clocks, validity, unavailable states or lineage.
//! Generation /4 retains /3 values and uses admitted semantic continuity for
//! readiness segments, including precision-bounded reported phase changes.
//! Older generations retain their exact reported-time segmentation. The edge
//! guard and sample floor are unchanged; this does not qualify the full path.
//! Generation /5 explicitly selects CompensatedAnchorV5 and equalizer /3,
//! which compensate normal-system sums. Generations /1–/4 retain their prior
//! arithmetic. The target, candidate registry and acceptance limits stay fixed.
//! Generation /6 explicitly selects NyquistRegularizedV6 and equalizer /4 for
//! its restricted six-zero/eleven-pole response family. It retains /5 compact
//! bases and admitted continuity, without admitting old response families or
//! activating this profile in the backend. Station input checks and unselected
//! product/diagnostic modes consume its actual frames under the same bounds.
//! The optional final run ID selects one of the configuration's declared
//! isolated or combined station orders. Omission preserves the original ordinal
//! run and released output layout; undeclared IDs fail before payload admission.

#[path = "gate_a_coverage/event_rich.rs"]
mod event_rich;

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use eew_capture::{CaptureWriter, FilesystemCaptureStorage};
use eew_core::{
    ArchiveOrigin, ArchiveRecordWalker, BarrierReason, CanonicalOrientationConfig,
    CausalArchiveReplayLimits, CausalPassbandConfig, CausalResamplingConfig,
    ComponentAssemblyConfig, ComponentCoherenceConfig, ComponentEligibility, ComponentRole,
    CoverageWatermarkReplayResult, CoverageWatermarkReplaySummary, CoverageWindowOutcome,
    DetectorInputFrame, DetectorInputPipelineConfig, ExpectedStream, ExpectedStreamIdentity,
    ExpectedStreamRegistry, NormalizedWaveformRecord, PhysicalSampleState, PhysicalUnit,
    ResamplingContinuity, WaveformHealthConfig, classify_component_orientation,
    find_repository_root, normalize_archive_record, plan_causal_archive_replay,
    run_coverage_watermark_replay,
};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance, TimingPrecisionBasis,
    admit_stationxml,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_RECORDS_PER_CHANNEL: u64 = 400;
const MAX_RESULT_BYTES: usize = 16 * 1024 * 1024;
// Version 1 inferred the declared phase from the first record and is retained
// only in the immutable failed-attempt output; version 2 requires configuration.
const RESULT_SCHEMA: &str = "eew.gate-a-coverage-stage-1/2";
const ACQUISITION_RECEIPT_FILE: &str = "acquisition-receipt-smoke.json";
const ACQUISITION_RECEIPT_SCHEMA: &str = "eew.scedc-corpus-plan.acquisition-receipt/1";
const ACQUISITION_RECEIPT_SHA256: &str =
    "ca47ee5bd161d55163a2fb92400b2b43f9aeff6b86dc77657583a43ac5c5cdc0";
const MANIFEST_SHA256: &str = "0d6cabdd2bae8144139a6958ba66be8a563c7e00595c428575940303786b8cc1";
const PLAN_ID: &str = "ci-gate-a-smoke-2017-010-011-v1";
const NATIVE_SAMPLE_RATE_HZ: u32 = 100;
const TARGET_SAMPLE_RATE_HZ: u32 = 50;
const SAMPLE_FLOOR: u64 = 30_000;
const EDGE_FIXED_SECONDS: u64 = 60;

#[derive(Debug)]
struct StationInput {
    stationxml_object: String,
    phase_nanos: i64,
    vertical_object: String,
    north_horizontal_object: String,
    east_horizontal_object: String,
}

impl StationInput {
    fn streams(&self) -> [(ComponentRole, &str); 3] {
        [
            (ComponentRole::Vertical, &self.vertical_object),
            (
                ComponentRole::NorthHorizontal,
                &self.north_horizontal_object,
            ),
            (ComponentRole::EastHorizontal, &self.east_horizontal_object),
        ]
    }
}

#[derive(Debug, Deserialize)]
struct AcquisitionReceipt {
    schema_version: String,
    plan_id: String,
    manifest_sha256: String,
    objects: Vec<ReceiptObject>,
}

#[derive(Clone, Debug, Deserialize)]
struct ReceiptObject {
    status: String,
    received_size_bytes: u64,
    content_sha256: String,
    storage_relative_path: String,
}

#[derive(Debug)]
struct VerifiedReceipt {
    objects: BTreeMap<String, ReceiptObject>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct UnsignedDistribution {
    count: u64,
    minimum: u64,
    median: u64,
    nearest_rank_p95: u64,
    maximum: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct SignedDistribution {
    count: u64,
    minimum: i64,
    median: i64,
    nearest_rank_p95: i64,
    maximum: i64,
}

#[derive(Clone, Debug, Serialize)]
struct ObjectInputSummary {
    canonical_source: String,
    object_content_sha256: String,
    admitted_records: u64,
    earliest_record_start_utc: UtcTimestamp,
    earliest_complete_record_availability_utc: UtcTimestamp,
    latest_complete_record_availability_utc: UtcTimestamp,
    record_duration_nanos: UnsignedDistribution,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct StreamRegistrationSummary {
    fdsn: String,
    group: String,
    role: ComponentRole,
    metadata_snapshot_sha256: String,
    metadata_epoch_sha256: String,
    response_sha256: Option<String>,
    physical_unit: Option<PhysicalUnit>,
    sample_rate_hz: u32,
    observed_phase_nanos: i64,
    phase_nanos: i64,
    timing_basis: TimingPrecisionBasis,
    timing_quantum_nanos: u64,
    azimuth_degrees: f64,
    dip_degrees: f64,
}

#[derive(Debug)]
struct RegisteredStream {
    expected: ExpectedStream,
    summary: StreamRegistrationSummary,
}

#[derive(Clone, Debug)]
struct FrameMetric {
    window_index: i64,
    window_start_nanos: i64,
    window_end_nanos: i64,
    eligibility: ComponentEligibility,
    first_observed: bool,
    reset: bool,
    sequence_continuous: bool,
    timing_quantum_nanos: u64,
    input_sample_period_nanos: u64,
    output_start_nanos: Option<i64>,
    output_sample_count: u64,
    valid_from_output_sample_index: Option<u64>,
    valid_sample_count: u64,
    output_sample_period_nanos: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CandidateSegmentProfile {
    ExactReportedTimeV1,
    AdmittedPrecisionContinuityV2,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
struct CandidateSampleSummary {
    comparison_segments: u64,
    valid_sample_upper_bound: u64,
    edge_excluded_samples: u64,
    remaining_candidate_valid_samples: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct StationStageOneSummary {
    group: String,
    decided_windows: u64,
    complete_windows: u64,
    unavailable_windows: u64,
    frames: u64,
    available_frames: u64,
    unavailable_frames: u64,
    undecidable_eof_frames: u64,
    eligible_frames: u64,
    degraded_frames: u64,
    ineligible_frames: u64,
    startup_frames: u64,
    reset_frames: u64,
    startup_invalid_samples: u64,
    reset_invalid_samples: u64,
    other_invalid_samples: u64,
    degraded_output_samples: u64,
    ineligible_output_samples: u64,
    proven_gap_observations: u64,
    barrier_observations: u64,
    late_observations: u64,
    gap_affected_decisions: u64,
    recordization_wait_nanos: SignedDistribution,
    component_availability_spread_nanos: UnsignedDistribution,
    release_batch_size: UnsignedDistribution,
    candidate_samples: CandidateSampleSummary,
    frozen_sample_floor: u64,
    meets_station_sample_floor: bool,
    scientific_output_sha256: String,
}

#[derive(Debug, Serialize)]
struct CorpusIdentity {
    acquisition_receipt_schema: &'static str,
    acquisition_receipt_sha256: &'static str,
    manifest_sha256: &'static str,
    plan_id: &'static str,
}

#[derive(Debug, Serialize)]
struct GateACoverageStageOneResult {
    schema_version: &'static str,
    evidence_class: &'static str,
    qualification: &'static str,
    corpus: CorpusIdentity,
    records_per_channel_limit: u64,
    native_sample_rate_hz: u32,
    target_sample_rate_hz: u32,
    frozen_edge_rule: &'static str,
    object_inputs: Vec<ObjectInputSummary>,
    stream_registrations: Vec<StreamRegistrationSummary>,
    stations: BTreeMap<String, StationStageOneSummary>,
    all_reported_stations_meet_floor: bool,
    stage_two_authorized: bool,
    stage_two_authorization_note: &'static str,
    deterministic_summary_sha256: String,
    wall_execution_duration_nanos: u64,
    replay: CoverageWatermarkReplaySummary,
}

fn main() -> Result<(), Box<dyn Error>> {
    match std::env::args().nth(1).as_deref() {
        Some("event-rich") => event_rich::run(std::env::args().skip(2)),
        Some("event-rich-evaluate") => event_rich::evaluate(std::env::args().skip(2)),
        Some("event-rich-stage-2-export") => event_rich::export_stage_two(std::env::args().skip(2)),
        Some("event-rich-stage-2-semantic-export") => {
            event_rich::export_stage_two_semantic(std::env::args().skip(2))
        }
        Some("event-rich-stage-2-record-sample-export") => {
            event_rich::export_stage_two_record_sample(std::env::args().skip(2))
        }
        Some("event-rich-exp0010-public-fixture") => {
            event_rich::export_exp0010_public_fixture(std::env::args().skip(2))
        }
        Some("event-rich-adr0077-public-fixture") => {
            event_rich::export_adr0077_public_fixture(std::env::args().skip(2))
        }
        Some("event-rich-exp0012-native-passband-export") => {
            event_rich::export_exp0012_native_passband(std::env::args().skip(2))
        }
        Some("event-rich-exp0013-typed-native-passband-export") => {
            event_rich::export_exp0013_typed_native_passband(std::env::args().skip(2))
        }
        Some("event-rich-exp0014-profile-preflight") => {
            event_rich::export_exp0014_profile_preflight(std::env::args().skip(2))
        }
        Some("event-rich-exp0014-qualified-admitted-sample-export") => {
            event_rich::export_exp0014_qualified_admitted_samples(std::env::args().skip(2))
        }
        Some("event-rich-exp0015-observed-miniseed-header-profile-inventory") => {
            event_rich::export_exp0015_observed_profile_inventory(std::env::args().skip(2))
        }
        Some("event-rich-exp0017-observed-profile-preflight") => {
            event_rich::export_exp0017_profile_preflight(std::env::args().skip(2))
        }
        Some("event-rich-exp0017-observed-profile-qualified-admitted-sample-plan") => {
            event_rich::export_exp0017_value_free_plan(std::env::args().skip(2))
        }
        Some("event-rich-exp0017-observed-profile-qualified-admitted-sample-export") => {
            event_rich::export_exp0017_qualified_admitted_samples(std::env::args().skip(2))
        }
        Some("event-rich-exp0018-qualified-count-profile-preflight") => {
            event_rich::export_exp0018_profile_preflight(std::env::args().skip(2))
        }
        Some("event-rich-exp0018-qualified-count-domain-plan") => {
            event_rich::export_exp0018_value_free_plan(std::env::args().skip(2))
        }
        Some("event-rich-exp0018-qualified-count-domain-export") => {
            event_rich::export_exp0018_qualified_count_values(std::env::args().skip(2))
        }
        Some("event-rich-qualified-count-development-export") => {
            event_rich::export_qualified_count_development(std::env::args().skip(2))
        }
        Some("event-rich-qualified-count-candidate-development") => {
            event_rich::export_qualified_count_candidate_development(std::env::args().skip(2))
        }
        Some("event-rich-physical-detector-input-development-export") => {
            event_rich::export_physical_development(std::env::args().skip(2))
        }
        Some("event-rich-physical-station-products-development") => {
            event_rich::export_physical_station_products(std::env::args().skip(2))
        }
        Some("event-rich-physical-station-diagnostics-development") => {
            event_rich::export_physical_station_diagnostics(std::env::args().skip(2))
        }
        Some("event-rich-physical-station-input-development-check") => {
            event_rich::check_physical_station_input(std::env::args().skip(2))
        }
        _ => run_legacy(),
    }
}

fn run_legacy() -> Result<(), Box<dyn Error>> {
    let (root, station_inputs) = parse_arguments()?;
    let receipt = verify_receipt(&root)?;
    let scratch = tempfile::tempdir()?;
    let writer = CaptureWriter::new(Arc::new(FilesystemCaptureStorage::new(
        scratch.path().to_path_buf(),
    )?));

    let mut all_records = Vec::new();
    let mut object_inputs = Vec::new();
    let mut registrations = Vec::new();
    for station_input in &station_inputs {
        let xml_bytes = read_verified_object(&root, &station_input.stationxml_object, &receipt)?;
        let provenance = StationXmlSnapshotProvenance::new(
            ProviderId::new("scedc-pds")?,
            EndpointId::new("ARCHIVE:stationxml")?,
            TransportSessionId::new(format!("RECEIPT:{ACQUISITION_RECEIPT_SHA256}"))?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_483_920_000_000_000_000)?),
            "https://scedc-pds.s3.us-west-2.amazonaws.com/FDSNstationXML",
        )?;
        let snapshot = admit_stationxml(&xml_bytes, provenance, StationXmlLimits::default())?;

        let mut station_registrations = Vec::new();
        for (role, object_without_suffix) in station_input.streams() {
            let relative_path = format!("continuous_waveforms/{object_without_suffix}.ms");
            let object = read_verified_object(&root, &relative_path, &receipt)?;
            let object_sha256 = sha256_hex(&object);
            let origin = ArchiveOrigin {
                provider: "scedc-pds".to_owned(),
                endpoint: "scedc-pds".to_owned(),
                object_key: object_without_suffix.to_owned(),
                receipt_sha256: ACQUISITION_RECEIPT_SHA256.to_owned(),
            };
            let mut walker = ArchiveRecordWalker::new(&object);
            let mut object_records = Vec::new();
            while let Some(next) = walker.next_record() {
                let (ordinal, bytes) = next?;
                if ordinal >= MAX_RECORDS_PER_CHANNEL {
                    break;
                }
                object_records.push(normalize_archive_record(
                    &writer,
                    &origin,
                    bytes,
                    ordinal,
                    MiniSeedLimits::default(),
                    &[&snapshot],
                )?);
            }
            object_inputs.push(summarize_object(&object_records, object_sha256)?);
            station_registrations.push(register_stream(role, &object_records)?);
            all_records.extend(object_records);
        }
        freeze_station_registry(&mut station_registrations, station_input.phase_nanos)?;
        registrations.extend(station_registrations);
    }

    let expected = registrations
        .iter()
        .map(|registration| registration.expected.clone())
        .collect();
    let registry = ExpectedStreamRegistry::new(expected)?;
    object_inputs.sort_by(|left, right| left.canonical_source.cmp(&right.canonical_source));
    let mut stream_registrations = registrations
        .into_iter()
        .map(|registration| registration.summary)
        .collect::<Vec<_>>();
    stream_registrations.sort_by(|left, right| left.fdsn.cmp(&right.fdsn));

    let pipeline_config = DetectorInputPipelineConfig::new(
        ComponentAssemblyConfig::new(250_000_000, 512, 2_048, 64, 32, 128, 512)?,
        WaveformHealthConfig::default(),
        CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 64, 4_096)?,
        CausalResamplingConfig::new(TARGET_SAMPLE_RATE_HZ, 64, 32, 4_096, 4_096)?,
        CanonicalOrientationConfig::bounded(),
        ComponentCoherenceConfig::new(2, 32, 32, 4_096)?,
    );
    let plan = plan_causal_archive_replay(all_records, CausalArchiveReplayLimits::default())?;
    let started = Instant::now();
    let execution = run_coverage_watermark_replay(
        plan,
        registry,
        pipeline_config,
        CausalArchiveReplayLimits::default(),
    )?;
    let wall_execution_duration_nanos = u64::try_from(started.elapsed().as_nanos())?;
    let stations = summarize_stations(&execution)?;
    let all_reported_stations_meet_floor = !stations.is_empty()
        && stations
            .values()
            .all(|station| station.meets_station_sample_floor);
    let stage_two_authorized = stations.len() == 2 && all_reported_stations_meet_floor;
    let deterministic_summary_sha256 = deterministic_hash(&(
        &object_inputs,
        &stream_registrations,
        &stations,
        execution.summary(),
    ))?;

    let result = GateACoverageStageOneResult {
        schema_version: RESULT_SCHEMA,
        evidence_class: "historical_scientific_replay_without_latency_claim",
        qualification: concat!(
            "EXP-0005 value-free Stage 1 only; no response comparison, detector accuracy, ",
            "live latency, warning, or operational qualification"
        ),
        corpus: CorpusIdentity {
            acquisition_receipt_schema: ACQUISITION_RECEIPT_SCHEMA,
            acquisition_receipt_sha256: ACQUISITION_RECEIPT_SHA256,
            manifest_sha256: MANIFEST_SHA256,
            plan_id: PLAN_ID,
        },
        records_per_channel_limit: MAX_RECORDS_PER_CHANNEL,
        native_sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
        target_sample_rate_hz: TARGET_SAMPLE_RATE_HZ,
        frozen_edge_rule: "ceil(0.05 * uninterrupted segment duration) + 60 seconds from both ends",
        object_inputs,
        stream_registrations,
        stations,
        all_reported_stations_meet_floor,
        stage_two_authorized,
        stage_two_authorization_note: concat!(
            "true only for a combined result containing both registered stations when each ",
            "retains at least 30,000 candidate-valid 50 Hz samples; this wrapper never runs Stage 2"
        ),
        deterministic_summary_sha256,
        wall_execution_duration_nanos,
        replay: execution.summary().clone(),
    };
    let json = serde_json::to_vec_pretty(&result)?;
    if json.len() > MAX_RESULT_BYTES {
        return Err(format!(
            "value-free result is {} bytes; configured maximum is {MAX_RESULT_BYTES}",
            json.len()
        )
        .into());
    }
    emit_result(&json)?;
    Ok(())
}

fn verify_receipt(root: &Path) -> Result<VerifiedReceipt, Box<dyn Error>> {
    let bytes = fs::read(root.join(ACQUISITION_RECEIPT_FILE))?;
    let observed = sha256_hex(&bytes);
    if observed != ACQUISITION_RECEIPT_SHA256 {
        return Err(format!(
            "the acquisition receipt hash is {observed}, not the frozen {ACQUISITION_RECEIPT_SHA256}"
        )
        .into());
    }
    let receipt: AcquisitionReceipt = serde_json::from_slice(&bytes)?;
    if receipt.schema_version != ACQUISITION_RECEIPT_SCHEMA
        || receipt.plan_id != PLAN_ID
        || receipt.manifest_sha256 != MANIFEST_SHA256
    {
        return Err("the acquisition receipt identity does not match frozen EXP-0005".into());
    }
    let mut objects = BTreeMap::new();
    for object in receipt.objects {
        let relative = normalize_relative_path(&object.storage_relative_path)?;
        if objects.insert(relative.clone(), object).is_some() {
            return Err(format!("the acquisition receipt repeats object {relative}").into());
        }
    }
    Ok(VerifiedReceipt { objects })
}

fn read_verified_object(
    root: &Path,
    relative_path: &str,
    receipt: &VerifiedReceipt,
) -> Result<Vec<u8>, Box<dyn Error>> {
    let relative = normalize_relative_path(relative_path)?;
    let registered = receipt
        .objects
        .get(&relative)
        .ok_or_else(|| format!("the frozen receipt does not register object {relative}"))?;
    if !matches!(registered.status.as_str(), "retrieved" | "already_present") {
        return Err(format!("receipt object {relative} has status {}", registered.status).into());
    }
    let bytes = fs::read(root.join(Path::new(&relative)))?;
    if u64::try_from(bytes.len())? != registered.received_size_bytes {
        return Err(format!("receipt object {relative} does not have its registered size").into());
    }
    if sha256_hex(&bytes) != registered.content_sha256 {
        return Err(format!("receipt object {relative} does not have its registered hash").into());
    }
    Ok(bytes)
}

fn normalize_relative_path(value: &str) -> Result<String, Box<dyn Error>> {
    let normalized = value.replace('\\', "/");
    let path = Path::new(&normalized);
    if normalized.is_empty()
        || path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err("receipt object paths must be relative normal components".into());
    }
    Ok(normalized)
}

fn register_stream(
    role: ComponentRole,
    records: &[NormalizedWaveformRecord],
) -> Result<RegisteredStream, Box<dyn Error>> {
    let first = records
        .first()
        .ok_or("archive object contained no admitted records")?;
    let admitted = first.admitted_miniseed();
    let source = admitted.source();
    let identity = ExpectedStreamIdentity::new(
        source.network(),
        source.station(),
        source.location(),
        source.channel(),
    )?;
    if records.iter().any(|record| {
        let observed = record.admitted_miniseed().source();
        observed.network() != source.network()
            || observed.station() != source.station()
            || observed.location() != source.location()
            || observed.channel() != source.channel()
    }) {
        return Err(format!(
            "object for {} contains more than one stream identity",
            identity.fdsn()
        )
        .into());
    }
    let rate = admitted.effective_sample_rate_hz();
    if (rate - f64::from(NATIVE_SAMPLE_RATE_HZ)).abs() > f64::EPSILON * rate.max(1.0) {
        return Err(format!("{} is not on the frozen 100 Hz input grid", identity.fdsn()).into());
    }
    let sample_period_nanos = 1_000_000_000_i64 / i64::from(NATIVE_SAMPLE_RATE_HZ);
    let phase_nanos = admitted
        .start_time_utc()
        .unix_nanos()
        .rem_euclid(sample_period_nanos);
    let timing = admitted.timing_precision();
    let epoch = first.metadata().epoch();
    validate_role_geometry(role, epoch.azimuth_degrees(), epoch.dip_degrees())?;
    let physical_unit = match first.physical() {
        PhysicalSampleState::Available(samples) => Some(samples.unit()),
        PhysicalSampleState::Unavailable { .. } => None,
    };
    let snapshot = first.metadata().snapshot().raw_sha256();
    let epoch_sha256 = epoch.epoch_sha256().to_hex();
    let expected = ExpectedStream {
        identity: identity.clone(),
        role,
        metadata_snapshot_sha256: snapshot,
        metadata_epoch_id: epoch_sha256.clone(),
        sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
        phase_nanos,
        timing_basis: timing.basis(),
    };
    Ok(RegisteredStream {
        expected,
        summary: StreamRegistrationSummary {
            fdsn: identity.fdsn(),
            group: identity.group().label(),
            role,
            metadata_snapshot_sha256: snapshot.to_hex(),
            metadata_epoch_sha256: epoch_sha256,
            response_sha256: epoch.response_sha256().map(|hash| hash.to_hex()),
            physical_unit,
            sample_rate_hz: NATIVE_SAMPLE_RATE_HZ,
            observed_phase_nanos: phase_nanos,
            phase_nanos,
            timing_basis: timing.basis(),
            timing_quantum_nanos: timing.quantum_nanos(),
            azimuth_degrees: epoch.azimuth_degrees(),
            dip_degrees: epoch.dip_degrees(),
        },
    })
}

fn validate_role_geometry(
    role: ComponentRole,
    azimuth_degrees: f64,
    dip_degrees: f64,
) -> Result<(), Box<dyn Error>> {
    if !azimuth_degrees.is_finite() || !dip_degrees.is_finite() {
        return Err("declared role geometry must be finite".into());
    }
    let class = classify_component_orientation(dip_degrees);
    let compatible = matches!(
        (role, class),
        (
            ComponentRole::Vertical,
            eew_core::ComponentOrientationClass::Vertical
        ) | (
            ComponentRole::NorthHorizontal | ComponentRole::EastHorizontal,
            eew_core::ComponentOrientationClass::Horizontal
        )
    );
    if !compatible {
        return Err(
            format!("declared role {role:?} is incompatible with exact metadata geometry").into(),
        );
    }
    Ok(())
}

fn validate_horizontal_assignment(
    registrations: &[StreamRegistrationSummary],
) -> Result<(), Box<dyn Error>> {
    let north = registrations
        .iter()
        .find(|stream| stream.role == ComponentRole::NorthHorizontal)
        .ok_or("station registration has no north-horizontal role")?;
    let east = registrations
        .iter()
        .find(|stream| stream.role == ComponentRole::EastHorizontal)
        .ok_or("station registration has no east-horizontal role")?;
    let north_radians = north.azimuth_degrees.to_radians();
    let east_radians = east.azimuth_degrees.to_radians();
    let declared_score = north_radians.cos().abs() + east_radians.sin().abs();
    let swapped_score = north_radians.sin().abs() + east_radians.cos().abs();
    if declared_score <= swapped_score + 1.0e-12 {
        return Err(
            "north/east role assignment is ambiguous or contradicted by exact geometry".into(),
        );
    }
    Ok(())
}

fn freeze_station_registry(
    registrations: &mut [RegisteredStream],
    declared_phase_nanos: i64,
) -> Result<(), Box<dyn Error>> {
    if registrations.len() != 3 {
        return Err("each frozen station registry must contain exactly three streams".into());
    }
    let groups = registrations
        .iter()
        .map(|registration| registration.summary.group.as_str())
        .collect::<BTreeSet<_>>();
    let snapshots = registrations
        .iter()
        .map(|registration| registration.summary.metadata_snapshot_sha256.as_str())
        .collect::<BTreeSet<_>>();
    let roles = registrations
        .iter()
        .map(|registration| registration.summary.role)
        .collect::<BTreeSet<_>>();
    if groups.len() != 1 || snapshots.len() != 1 || roles.len() != 3 {
        return Err("station streams do not form one exact three-role metadata group".into());
    }
    validate_declared_phase(declared_phase_nanos)?;
    for registration in registrations.iter_mut() {
        registration.expected.phase_nanos = declared_phase_nanos;
        registration.summary.phase_nanos = declared_phase_nanos;
    }
    let summaries = registrations
        .iter()
        .map(|registration| registration.summary.clone())
        .collect::<Vec<_>>();
    validate_horizontal_assignment(&summaries)
}

fn validate_declared_phase(phase_nanos: i64) -> Result<(), Box<dyn Error>> {
    let period = 1_000_000_000_i64 / i64::from(NATIVE_SAMPLE_RATE_HZ);
    if !(0..period).contains(&phase_nanos) {
        return Err("declared station phase is outside one frozen sample period".into());
    }
    Ok(())
}

fn summarize_stations(
    execution: &CoverageWatermarkReplayResult,
) -> Result<BTreeMap<String, StationStageOneSummary>, Box<dyn Error>> {
    summarize_stations_within(execution, SAMPLE_FLOOR, None)
}

fn summarize_stations_within(
    execution: &CoverageWatermarkReplayResult,
    sample_floor: u64,
    interval: Option<(i64, i64)>,
) -> Result<BTreeMap<String, StationStageOneSummary>, Box<dyn Error>> {
    summarize_stations_within_profile(
        execution,
        sample_floor,
        interval,
        CandidateSegmentProfile::ExactReportedTimeV1,
    )
}

fn summarize_stations_within_profile(
    execution: &CoverageWatermarkReplayResult,
    sample_floor: u64,
    interval: Option<(i64, i64)>,
    profile: CandidateSegmentProfile,
) -> Result<BTreeMap<String, StationStageOneSummary>, Box<dyn Error>> {
    let mut frames: BTreeMap<String, Vec<FrameMetric>> = BTreeMap::new();
    for frame in execution.frames() {
        frames
            .entry(frame_group(frame))
            .or_default()
            .push(frame_metric(frame)?);
    }

    let mut stations = BTreeMap::new();
    for group in &execution.summary().groups {
        let all_group_frames = frames.remove(&group.group).unwrap_or_default();
        if u64::try_from(all_group_frames.len())? != group.frames {
            return Err(format!(
                "group {} frame count disagrees with replay summary",
                group.group
            )
            .into());
        }
        let group_frames = all_group_frames
            .into_iter()
            .filter(|frame| {
                interval.is_none_or(|(start, end)| {
                    frame.window_start_nanos >= start && frame.window_end_nanos <= end
                })
            })
            .collect::<Vec<_>>();
        let frame_count = u64::try_from(group_frames.len())?;
        let eligible_frames = count_eligibility(&group_frames, ComponentEligibility::Eligible)?;
        let degraded_frames = count_eligibility(&group_frames, ComponentEligibility::Degraded)?;
        let ineligible_frames = count_eligibility(&group_frames, ComponentEligibility::Ineligible)?;
        if eligible_frames
            .checked_add(degraded_frames)
            .and_then(|count| count.checked_add(ineligible_frames))
            != Some(frame_count)
        {
            return Err(format!(
                "group {} eligibility denominator is incomplete",
                group.group
            )
            .into());
        }

        let candidate_samples = if profile == CandidateSegmentProfile::ExactReportedTimeV1 {
            summarize_candidate_samples(&group_frames)?
        } else {
            summarize_candidate_samples_with_profile(&group_frames, profile)?
        };
        let startup_frames = u64::try_from(
            group_frames
                .iter()
                .filter(|frame| frame.first_observed)
                .count(),
        )?;
        let reset_frames = u64::try_from(group_frames.iter().filter(|frame| frame.reset).count())?;
        let mut startup_invalid_samples = 0_u64;
        let mut reset_invalid_samples = 0_u64;
        let mut other_invalid_samples = 0_u64;
        let mut degraded_output_samples = 0_u64;
        let mut ineligible_output_samples = 0_u64;
        for frame in &group_frames {
            let invalid = frame
                .output_sample_count
                .checked_sub(frame.valid_sample_count)
                .ok_or("valid sample count exceeds output sample count")?;
            if frame.first_observed {
                startup_invalid_samples = startup_invalid_samples
                    .checked_add(invalid)
                    .ok_or("sample counter overflow")?;
            } else if frame.reset {
                reset_invalid_samples = reset_invalid_samples
                    .checked_add(invalid)
                    .ok_or("sample counter overflow")?;
            } else {
                other_invalid_samples = other_invalid_samples
                    .checked_add(invalid)
                    .ok_or("sample counter overflow")?;
            }
            match frame.eligibility {
                ComponentEligibility::Eligible => {}
                ComponentEligibility::Degraded => {
                    degraded_output_samples = degraded_output_samples
                        .checked_add(frame.output_sample_count)
                        .ok_or("sample counter overflow")?;
                }
                ComponentEligibility::Ineligible => {
                    ineligible_output_samples = ineligible_output_samples
                        .checked_add(frame.output_sample_count)
                        .ok_or("sample counter overflow")?;
                }
            }
        }

        let group_decisions = execution
            .decisions()
            .iter()
            .filter(|decision| {
                decision.group == group.group
                    && interval.is_none_or(|(start, end)| {
                        decision.window_start_utc.unix_nanos() >= start
                            && decision.window_end_exclusive_utc.unix_nanos() <= end
                    })
            })
            .collect::<Vec<_>>();
        let (decided_windows, complete_windows, unavailable_windows) = interval.map_or_else(
            || {
                Ok((
                    group.decided_windows,
                    group.coverage_ready_windows,
                    group.unavailable_windows,
                ))
            },
            |_| -> Result<_, Box<dyn Error>> {
                let decided = u64::try_from(group_decisions.len())?;
                let complete = u64::try_from(
                    group_decisions
                        .iter()
                        .filter(|decision| {
                            matches!(decision.outcome, CoverageWindowOutcome::CoverageReady)
                        })
                        .count(),
                )?;
                let unavailable = decided
                    .checked_sub(complete)
                    .ok_or("complete decision count exceeds total")?;
                Ok((decided, complete, unavailable))
            },
        )?;
        let waits = group_decisions
            .iter()
            .map(|decision| decision.recordization_wait_nanos)
            .collect::<Vec<_>>();
        let spreads = group_decisions
            .iter()
            .filter_map(|decision| decision.component_availability_spread_nanos)
            .collect::<Vec<_>>();
        let mut batches: BTreeMap<i64, u64> = BTreeMap::new();
        for decision in &group_decisions {
            let count = batches
                .entry(decision.release_availability_utc.unix_nanos())
                .or_default();
            *count = count
                .checked_add(1)
                .ok_or("release batch counter overflow")?;
        }
        let gap_affected_decisions = u64::try_from(
            group_decisions
                .iter()
                .filter(|decision| {
                    matches!(
                        &decision.outcome,
                        CoverageWindowOutcome::Unavailable(
                            eew_core::CoverageUnavailable::IncompleteCoverage { missing }
                        ) if missing.iter().any(|component| component.last_barrier == Some(BarrierReason::ProvenGap))
                    )
                })
                .count(),
        )?;
        let frontier_streams = execution
            .summary()
            .frontiers
            .streams
            .iter()
            .filter(|stream| stream.group == group.group)
            .collect::<Vec<_>>();
        let proven_gap_observations = frontier_streams
            .iter()
            .try_fold(0_u64, |total, stream| total.checked_add(stream.proven_gaps))
            .ok_or("gap counter overflow")?;
        let barrier_observations = frontier_streams
            .iter()
            .try_fold(0_u64, |total, stream| total.checked_add(stream.barriers))
            .ok_or("barrier counter overflow")?;
        let late_observations = frontier_streams
            .iter()
            .try_fold(0_u64, |total, stream| {
                total.checked_add(stream.late_observations)
            })
            .ok_or("late counter overflow")?;
        let meets_station_sample_floor =
            candidate_samples.remaining_candidate_valid_samples >= sample_floor;
        let (available_frames, undecidable_eof_frames) = interval.map_or_else(
            || Ok((group.available_frames, group.undecidable_eof_frames)),
            |_| -> Result<_, Box<dyn Error>> {
                let available = u64::try_from(
                    group_frames
                        .iter()
                        .filter(|frame| frame.output_start_nanos.is_some())
                        .count(),
                )?;
                let decided_indices = group_decisions
                    .iter()
                    .map(|decision| decision.window_index)
                    .collect::<BTreeSet<_>>();
                let undecidable = u64::try_from(
                    group_frames
                        .iter()
                        .filter(|frame| !decided_indices.contains(&frame.window_index))
                        .count(),
                )?;
                Ok((available, undecidable))
            },
        )?;
        stations.insert(
            group.group.clone(),
            StationStageOneSummary {
                group: group.group.clone(),
                decided_windows,
                complete_windows,
                unavailable_windows,
                frames: frame_count,
                available_frames,
                unavailable_frames: frame_count
                    .checked_sub(available_frames)
                    .ok_or("available frame count exceeds total")?,
                undecidable_eof_frames,
                eligible_frames,
                degraded_frames,
                ineligible_frames,
                startup_frames,
                reset_frames,
                startup_invalid_samples,
                reset_invalid_samples,
                other_invalid_samples,
                degraded_output_samples,
                ineligible_output_samples,
                proven_gap_observations,
                barrier_observations,
                late_observations,
                gap_affected_decisions,
                recordization_wait_nanos: signed_distribution(&waits)?,
                component_availability_spread_nanos: unsigned_distribution(&spreads)?,
                release_batch_size: unsigned_distribution(
                    &batches.into_values().collect::<Vec<_>>(),
                )?,
                candidate_samples,
                frozen_sample_floor: sample_floor,
                meets_station_sample_floor,
                scientific_output_sha256: group.scientific_output_sha256.clone(),
            },
        );
    }
    if !frames.is_empty() {
        return Err("frames were emitted for a group absent from the replay summary".into());
    }
    Ok(stations)
}

fn frame_group(frame: &DetectorInputFrame) -> String {
    let group = &frame.component_window().summary().group;
    group_label(
        group.network(),
        group.station(),
        group.location(),
        group.channel_family(),
    )
}

fn group_label(network: &str, station: &str, location: &str, channel_family: &str) -> String {
    let location = if location.is_empty() { "--" } else { location };
    format!("{}.{}.{}.{}", network, station, location, channel_family)
}

fn frame_metric(frame: &DetectorInputFrame) -> Result<FrameMetric, Box<dyn Error>> {
    let component = frame.component_window().summary();
    let basis = &component.window_timing_basis;
    let orientation = frame.orientation().summary();
    let first_observed = orientation
        .input_components
        .iter()
        .any(|input| matches!(input.continuity, ResamplingContinuity::FirstObserved));
    let reset = orientation
        .input_components
        .iter()
        .any(|input| matches!(input.continuity, ResamplingContinuity::Reset { .. }));
    let (output_start_nanos, output_sample_count, valid_from, valid_count, period) = match frame
        .canonical()
    {
        Some(canonical) => {
            let rate = canonical.basis().target_sample_rate_hz;
            if rate != TARGET_SAMPLE_RATE_HZ || !1_000_000_000_u64.is_multiple_of(u64::from(rate)) {
                return Err("canonical output is not on the frozen exact 50 Hz grid".into());
            }
            let output_start = canonical
                .output_start_utc()
                .ok_or("canonical samples have no output start")?
                .unix_nanos();
            let output_count = u64::try_from(canonical.values().len())?;
            let validity = canonical.validity();
            let valid_from = validity
                .valid_from_output_sample_index
                .map(u64::try_from)
                .transpose()?;
            let valid_count = u64::try_from(validity.valid_sample_count)?;
            if valid_from.unwrap_or(output_count).checked_add(valid_count) != Some(output_count) {
                return Err("canonical validity is not an exact suffix of its output".into());
            }
            (
                Some(output_start),
                output_count,
                valid_from,
                valid_count,
                Some(1_000_000_000_u64 / u64::from(rate)),
            )
        }
        None => (None, 0, None, 0, None),
    };
    Ok(FrameMetric {
        window_index: basis.window_index,
        window_start_nanos: basis.window_start_utc.unix_nanos(),
        window_end_nanos: basis.window_end_exclusive_utc.unix_nanos(),
        eligibility: component.eligibility,
        first_observed,
        reset,
        sequence_continuous: orientation.input_components.len() == 3
            && orientation
                .input_components
                .iter()
                .all(|input| matches!(input.continuity, ResamplingContinuity::Continuous)),
        timing_quantum_nanos: basis.timing_quantum_nanos,
        input_sample_period_nanos: basis.sample_period_nanos,
        output_start_nanos,
        output_sample_count,
        valid_from_output_sample_index: valid_from,
        valid_sample_count: valid_count,
        output_sample_period_nanos: period,
    })
}

fn summarize_candidate_samples(
    frames: &[FrameMetric],
) -> Result<CandidateSampleSummary, Box<dyn Error>> {
    summarize_candidate_samples_with_profile(frames, CandidateSegmentProfile::ExactReportedTimeV1)
}

fn frames_share_candidate_segment(
    previous: &FrameMetric,
    current: &FrameMetric,
    profile: CandidateSegmentProfile,
) -> bool {
    if previous.window_index.checked_add(1) != Some(current.window_index) || current.reset {
        return false;
    }
    if profile == CandidateSegmentProfile::ExactReportedTimeV1 {
        return previous.window_end_nanos == current.window_start_nanos;
    }
    // ADR-0036/0039 retain reported phase jitter while continuing the admitted
    // semantic sequence. Neither UTC equality alone nor a timestamp allowance
    // can override missing upstream continuity, a reset or sample ambiguity.
    if !current.sequence_continuous
        || current.first_observed
        || previous.input_sample_period_nanos != current.input_sample_period_nanos
        || current.input_sample_period_nanos == 0
        || previous.output_sample_period_nanos != current.output_sample_period_nanos
        || previous.timing_quantum_nanos == 0
        || current.timing_quantum_nanos == 0
        || previous
            .window_end_nanos
            .checked_sub(previous.window_start_nanos)
            != Some(1_000_000_000)
        || current
            .window_end_nanos
            .checked_sub(current.window_start_nanos)
            != Some(1_000_000_000)
    {
        return false;
    }
    let Some(residual) = current
        .window_start_nanos
        .checked_sub(previous.window_end_nanos)
        .and_then(i64::checked_abs)
        .and_then(|value| u64::try_from(value).ok())
    else {
        return false;
    };
    let Some(permitted) = previous
        .timing_quantum_nanos
        .checked_add(current.timing_quantum_nanos)
        .and_then(|value| value.checked_add(1))
    else {
        return false;
    };
    residual <= permitted && residual < current.input_sample_period_nanos / 2
}

fn summarize_candidate_samples_with_profile(
    frames: &[FrameMetric],
    profile: CandidateSegmentProfile,
) -> Result<CandidateSampleSummary, Box<dyn Error>> {
    if frames.is_empty() {
        return Ok(CandidateSampleSummary::default());
    }
    let mut ordered = frames.to_vec();
    ordered.sort_by_key(|frame| frame.window_index);
    let valid_sample_upper_bound = ordered
        .iter()
        .filter(|frame| frame.eligibility == ComponentEligibility::Eligible)
        .try_fold(0_u64, |total, frame| {
            total.checked_add(frame.valid_sample_count)
        })
        .ok_or("candidate sample counter overflow")?;

    let mut segments: Vec<&[FrameMetric]> = Vec::new();
    let mut first = 0_usize;
    for index in 1..ordered.len() {
        let previous = &ordered[index - 1];
        let current = &ordered[index];
        if !frames_share_candidate_segment(previous, current, profile) {
            segments.push(&ordered[first..index]);
            first = index;
        }
    }
    segments.push(&ordered[first..]);

    let mut candidate = 0_u64;
    for segment in &segments {
        let start = segment[0].window_start_nanos;
        let end = segment[segment.len() - 1].window_end_nanos;
        let guard = frozen_edge_guard_nanos(start, end)?;
        let interior_start = start.checked_add(guard).ok_or("edge guard overflow")?;
        let interior_end = end.checked_sub(guard).ok_or("edge guard overflow")?;
        if interior_end <= interior_start {
            continue;
        }
        for frame in *segment {
            if frame.eligibility != ComponentEligibility::Eligible || frame.valid_sample_count == 0
            {
                continue;
            }
            let output_start = frame
                .output_start_nanos
                .ok_or("valid samples have no start")?;
            let period = frame
                .output_sample_period_nanos
                .ok_or("valid samples have no period")?;
            let valid_from = frame
                .valid_from_output_sample_index
                .ok_or("positive valid count has no first valid index")?;
            let first_valid = output_start
                .checked_add(i64::try_from(
                    valid_from
                        .checked_mul(period)
                        .ok_or("sample offset overflow")?,
                )?)
                .ok_or("sample timestamp overflow")?;
            candidate = candidate
                .checked_add(count_grid_samples_in_interval(
                    first_valid,
                    frame.valid_sample_count,
                    period,
                    interior_start,
                    interior_end,
                )?)
                .ok_or("candidate sample counter overflow")?;
        }
    }
    Ok(CandidateSampleSummary {
        comparison_segments: u64::try_from(segments.len())?,
        valid_sample_upper_bound,
        edge_excluded_samples: valid_sample_upper_bound
            .checked_sub(candidate)
            .ok_or("edge exclusion exceeds valid sample upper bound")?,
        remaining_candidate_valid_samples: candidate,
    })
}

fn frozen_edge_guard_nanos(start: i64, end: i64) -> Result<i64, Box<dyn Error>> {
    let duration = end.checked_sub(start).ok_or("segment duration overflow")?;
    if duration <= 0 {
        return Err("comparison segment must have positive duration".into());
    }
    let numerator = u128::try_from(duration)?
        .checked_mul(5)
        .ok_or("edge guard overflow")?;
    let denominator = 100_u128 * 1_000_000_000_u128;
    let five_percent_seconds = numerator.div_ceil(denominator);
    let guard_seconds = five_percent_seconds
        .checked_add(u128::from(EDGE_FIXED_SECONDS))
        .ok_or("edge guard overflow")?;
    let nanos = guard_seconds
        .checked_mul(1_000_000_000)
        .ok_or("edge guard overflow")?;
    Ok(i64::try_from(nanos)?)
}

fn count_grid_samples_in_interval(
    first_sample_nanos: i64,
    sample_count: u64,
    period_nanos: u64,
    interval_start_nanos: i64,
    interval_end_nanos: i64,
) -> Result<u64, Box<dyn Error>> {
    if sample_count == 0 || interval_end_nanos <= interval_start_nanos || period_nanos == 0 {
        return Ok(0);
    }
    let period = i128::from(period_nanos);
    let first = i128::from(first_sample_nanos);
    let lower = i128::from(interval_start_nanos);
    let upper = i128::from(interval_end_nanos);
    let lower_delta = lower.saturating_sub(first).max(0);
    let first_index = u64::try_from((lower_delta + period - 1) / period)?.min(sample_count);
    let upper_delta = upper.saturating_sub(first).max(0);
    let end_index = u64::try_from((upper_delta + period - 1) / period)?.min(sample_count);
    Ok(end_index.saturating_sub(first_index))
}

fn count_eligibility(
    frames: &[FrameMetric],
    eligibility: ComponentEligibility,
) -> Result<u64, Box<dyn Error>> {
    Ok(u64::try_from(
        frames
            .iter()
            .filter(|frame| frame.eligibility == eligibility)
            .count(),
    )?)
}

fn unsigned_distribution(values: &[u64]) -> Result<UnsignedDistribution, Box<dyn Error>> {
    if values.is_empty() {
        return Ok(UnsignedDistribution {
            count: 0,
            minimum: 0,
            median: 0,
            nearest_rank_p95: 0,
            maximum: 0,
        });
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    Ok(UnsignedDistribution {
        count: u64::try_from(sorted.len())?,
        minimum: sorted[0],
        median: sorted[sorted.len() / 2],
        nearest_rank_p95: sorted[nearest_rank_index(sorted.len(), 95)?],
        maximum: sorted[sorted.len() - 1],
    })
}

fn signed_distribution(values: &[i64]) -> Result<SignedDistribution, Box<dyn Error>> {
    if values.is_empty() {
        return Ok(SignedDistribution {
            count: 0,
            minimum: 0,
            median: 0,
            nearest_rank_p95: 0,
            maximum: 0,
        });
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    Ok(SignedDistribution {
        count: u64::try_from(sorted.len())?,
        minimum: sorted[0],
        median: sorted[sorted.len() / 2],
        nearest_rank_p95: sorted[nearest_rank_index(sorted.len(), 95)?],
        maximum: sorted[sorted.len() - 1],
    })
}

fn nearest_rank_index(length: usize, percentile: usize) -> Result<usize, Box<dyn Error>> {
    if length == 0 || !(1..=100).contains(&percentile) {
        return Err("nearest-rank input is outside its domain".into());
    }
    let rank = length
        .checked_mul(percentile)
        .and_then(|value| value.checked_add(99))
        .ok_or("nearest-rank overflow")?
        / 100;
    Ok(rank.saturating_sub(1).min(length - 1))
}

fn summarize_object(
    records: &[NormalizedWaveformRecord],
    object_content_sha256: String,
) -> Result<ObjectInputSummary, Box<dyn Error>> {
    let first = records
        .first()
        .ok_or("archive object contained no admitted records")?;
    let mut starts = Vec::with_capacity(records.len());
    let mut ends = Vec::with_capacity(records.len());
    let mut durations = Vec::with_capacity(records.len());
    for record in records {
        let admitted = record.admitted_miniseed();
        let start = admitted.start_time_utc();
        let end = admitted.expected_next_sample_time_utc();
        let duration = end
            .unix_nanos()
            .checked_sub(start.unix_nanos())
            .ok_or("archive record end preceded its start")?;
        starts.push(start);
        ends.push(end);
        durations.push(u64::try_from(duration)?);
    }
    starts.sort_unstable();
    ends.sort_unstable();
    Ok(ObjectInputSummary {
        canonical_source: first
            .admitted_miniseed()
            .source()
            .source()
            .canonical()
            .to_owned(),
        object_content_sha256,
        admitted_records: u64::try_from(records.len())?,
        earliest_record_start_utc: starts[0],
        earliest_complete_record_availability_utc: ends[0],
        latest_complete_record_availability_utc: ends[ends.len() - 1],
        record_duration_nanos: unsigned_distribution(&durations)?,
    })
}

fn deterministic_hash<T: Serialize>(value: &T) -> Result<String, Box<dyn Error>> {
    let bytes = serde_json::to_vec(value)?;
    let mut hasher = Sha256::new();
    hasher.update(b"eew-gate-a-coverage-stage-1-deterministic-summary-v2\0");
    hasher.update(bytes);
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn emit_result(json: &[u8]) -> Result<(), Box<dyn Error>> {
    let configured_path = std::env::var_os("EEW_GATE_A_RESULT_PATH")
        .map(PathBuf::from)
        .ok_or("EEW_GATE_A_RESULT_PATH is required for a private Stage-1 result")?;
    write_result_to_path(&configured_path, json)
}

fn write_result_to_path(configured_path: &Path, json: &[u8]) -> Result<(), Box<dyn Error>> {
    if !configured_path.is_absolute() {
        return Err("EEW_GATE_A_RESULT_PATH must be an absolute path".into());
    }
    let parent = configured_path
        .parent()
        .ok_or("EEW_GATE_A_RESULT_PATH has no parent directory")?;
    let file_name = configured_path
        .file_name()
        .ok_or("EEW_GATE_A_RESULT_PATH has no file name")?;
    let canonical_parent = parent.canonicalize()?;
    refuse_git_worktree(&canonical_parent)?;
    let target = canonical_parent.join(file_name);
    if target.exists() {
        return Err("refusing to overwrite an existing private result".into());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&canonical_parent)?;
    temporary.as_file_mut().write_all(json)?;
    temporary.as_file_mut().flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist_noclobber(&target)?;
    Ok(())
}

fn refuse_git_worktree(parent: &Path) -> Result<(), Box<dyn Error>> {
    if find_repository_root(parent).is_some() {
        return Err("refusing to write a private result beneath a Git worktree".into());
    }
    Ok(())
}

fn parse_arguments() -> Result<(PathBuf, Vec<StationInput>), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let root = arguments.next().ok_or_else(usage)?;
    let remaining = arguments.collect::<Vec<_>>();
    if remaining.len() < 5 || remaining.len() % 5 != 0 {
        return Err(usage().into());
    }
    let station_inputs = remaining
        .chunks_exact(5)
        .map(|fields| -> Result<StationInput, Box<dyn Error>> {
            let phase_nanos = fields[1]
                .parse()
                .map_err(|_| "station phase must be an integer nanosecond offset")?;
            validate_declared_phase(phase_nanos)?;
            Ok(StationInput {
                stationxml_object: fields[0].clone(),
                phase_nanos,
                vertical_object: fields[2].clone(),
                north_horizontal_object: fields[3].clone(),
                east_horizontal_object: fields[4].clone(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((PathBuf::from(root), station_inputs))
}

fn usage() -> String {
    concat!(
        "usage: gate_a_coverage <corpus-root> ",
        "<stationxml-object> <phase-nanos> <vertical-object> <north-horizontal-object> ",
        "<east-horizontal-object> [<stationxml-object> <phase-nanos> <vertical-object> ",
        "<north-horizontal-object> <east-horizontal-object> ...]"
    )
    .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: i64 = 1_000_000_000;

    #[test]
    fn frozen_guard_rounds_five_percent_up_then_adds_sixty_seconds() -> Result<(), Box<dyn Error>> {
        assert_eq!(frozen_edge_guard_nanos(0, 100 * SECOND)?, 65 * SECOND);
        assert_eq!(frozen_edge_guard_nanos(0, 101 * SECOND)?, 66 * SECOND);
        Ok(())
    }

    #[test]
    fn grid_intersection_is_half_open_and_exact() -> Result<(), Box<dyn Error>> {
        assert_eq!(
            count_grid_samples_in_interval(0, 50, 20_000_000, 100_000_000, 900_000_000)?,
            40
        );
        assert_eq!(
            count_grid_samples_in_interval(0, 50, 20_000_000, 100_000_001, 900_000_000)?,
            39
        );
        Ok(())
    }

    #[test]
    fn candidate_floor_uses_only_eligible_valid_interior_samples() -> Result<(), Box<dyn Error>> {
        let frame = |index: i64, eligibility| FrameMetric {
            window_index: index,
            window_start_nanos: index * SECOND,
            window_end_nanos: (index + 1) * SECOND,
            eligibility,
            first_observed: index == 0,
            reset: false,
            sequence_continuous: index != 0,
            timing_quantum_nanos: 1_000,
            input_sample_period_nanos: 10_000_000,
            output_start_nanos: Some(index * SECOND),
            output_sample_count: 50,
            valid_from_output_sample_index: Some(0),
            valid_sample_count: 50,
            output_sample_period_nanos: Some(20_000_000),
        };
        let mut frames = (0..200)
            .map(|index| frame(index, ComponentEligibility::Eligible))
            .collect::<Vec<_>>();
        frames[100].eligibility = ComponentEligibility::Degraded;
        let summary = summarize_candidate_samples(&frames)?;
        // A 200 s segment has a 70 s guard at both ends. Sixty one-second
        // windows remain, but the degraded middle window contributes none.
        assert_eq!(summary.valid_sample_upper_bound, 199 * 50);
        assert_eq!(summary.remaining_candidate_valid_samples, 59 * 50);
        assert_eq!(
            summary.edge_excluded_samples,
            summary.valid_sample_upper_bound - summary.remaining_candidate_valid_samples
        );
        Ok(())
    }

    fn precision_segment_frame(index: i64, phase: i64) -> FrameMetric {
        FrameMetric {
            window_index: index,
            window_start_nanos: index * SECOND + phase,
            window_end_nanos: (index + 1) * SECOND + phase,
            eligibility: ComponentEligibility::Eligible,
            first_observed: index == 0,
            reset: false,
            sequence_continuous: index != 0,
            timing_quantum_nanos: 1_000,
            input_sample_period_nanos: 10_000_000,
            output_start_nanos: Some(index * SECOND + phase),
            output_sample_count: 50,
            valid_from_output_sample_index: Some(0),
            valid_sample_count: 50,
            output_sample_period_nanos: Some(20_000_000),
        }
    }

    #[test]
    fn precision_continuity_keeps_admitted_jitter_without_changing_guards_or_eligibility()
    -> Result<(), Box<dyn Error>> {
        let mut frames = (0..201)
            .map(|index| precision_segment_frame(index, 8_394_000 + (index % 2) * 2_000))
            .collect::<Vec<_>>();
        let legacy = summarize_candidate_samples(&frames)?;
        assert_eq!(legacy.comparison_segments, 201);
        assert_eq!(legacy.remaining_candidate_valid_samples, 0);
        let profile = CandidateSegmentProfile::AdmittedPrecisionContinuityV2;
        let admitted = summarize_candidate_samples_with_profile(&frames, profile)?;
        assert_eq!(admitted.comparison_segments, 1);
        assert_eq!(admitted.valid_sample_upper_bound, 201 * 50);
        // The same exact reported segment duration and frozen rounding give
        // 71 seconds at each end. Each original window still has its own phase.
        assert_eq!(admitted.remaining_candidate_valid_samples, 59 * 50);
        assert_eq!(admitted.edge_excluded_samples, 142 * 50);
        assert_eq!(frames[1].window_start_nanos, SECOND + 8_396_000);
        frames[100].eligibility = ComponentEligibility::Degraded;
        assert_eq!(
            summarize_candidate_samples_with_profile(&frames, profile)?
                .remaining_candidate_valid_samples,
            58 * 50
        );
        frames[100].eligibility = ComponentEligibility::Eligible;
        frames[100].valid_from_output_sample_index = Some(25);
        frames[100].valid_sample_count = 25;
        assert_eq!(
            summarize_candidate_samples_with_profile(&frames, profile)?
                .remaining_candidate_valid_samples,
            59 * 50 - 25
        );
        Ok(())
    }

    #[test]
    fn precision_continuity_never_bridges_missing_evidence_resets_or_ambiguous_time() {
        let previous = precision_segment_frame(0, 8_394_000);
        let current = precision_segment_frame(1, 8_396_000);
        let profile = CandidateSegmentProfile::AdmittedPrecisionContinuityV2;
        assert!(frames_share_candidate_segment(&previous, &current, profile));
        for fault in 0..10 {
            let mut invalid = current.clone();
            match fault {
                0 => invalid.reset = true,
                1 => invalid.sequence_continuous = false,
                2 => invalid.first_observed = true,
                3 => invalid.window_index += 1,
                4 => invalid.input_sample_period_nanos *= 2,
                5 => invalid.output_sample_period_nanos = Some(10_000_000),
                6 => invalid.timing_quantum_nanos = 0,
                7 => invalid.timing_quantum_nanos = u64::MAX,
                8 => {
                    invalid.window_start_nanos += 2;
                    invalid.window_end_nanos += 2;
                }
                _ => invalid.window_end_nanos += 1,
            }
            assert!(
                !frames_share_candidate_segment(&previous, &invalid, profile),
                "fault {fault}"
            );
        }
        let mut coarse_previous = previous.clone();
        let mut coarse_current = current;
        coarse_previous.timing_quantum_nanos = 3_000_000;
        coarse_current.timing_quantum_nanos = 3_000_000;
        coarse_current.window_start_nanos = previous.window_end_nanos + 5_000_000;
        coarse_current.window_end_nanos = coarse_current.window_start_nanos + SECOND;
        assert!(!frames_share_candidate_segment(
            &coarse_previous,
            &coarse_current,
            profile
        ));
    }

    #[test]
    fn exact_geometry_rejects_a_vertical_declared_as_horizontal() {
        assert!(validate_role_geometry(ComponentRole::Vertical, 0.0, -90.0).is_ok());
        assert!(validate_role_geometry(ComponentRole::NorthHorizontal, 0.0, -90.0).is_err());
    }

    #[test]
    fn north_and_east_are_explicit_not_suffix_inferred() {
        let stream = |fdsn: &str, role, azimuth_degrees| StreamRegistrationSummary {
            fdsn: fdsn.to_owned(),
            group: "CI.TEST..HH".to_owned(),
            role,
            metadata_snapshot_sha256: "0".repeat(64),
            metadata_epoch_sha256: "1".repeat(64),
            response_sha256: Some("2".repeat(64)),
            physical_unit: Some(PhysicalUnit::MetresPerSecond),
            sample_rate_hz: 100,
            observed_phase_nanos: 0,
            phase_nanos: 0,
            timing_basis: TimingPrecisionBasis::MiniSeed2Blockette1001,
            timing_quantum_nanos: 1_000,
            azimuth_degrees,
            dip_degrees: 0.0,
        };
        let correct = vec![
            stream("CI.TEST..HHN", ComponentRole::NorthHorizontal, 0.0),
            stream("CI.TEST..HHE", ComponentRole::EastHorizontal, 90.0),
        ];
        assert!(validate_horizontal_assignment(&correct).is_ok());
        let swapped = vec![
            stream("CI.TEST..HHN", ComponentRole::EastHorizontal, 0.0),
            stream("CI.TEST..HHE", ComponentRole::NorthHorizontal, 90.0),
        ];
        assert!(validate_horizontal_assignment(&swapped).is_err());
    }

    #[test]
    fn nearest_rank_is_frozen() -> Result<(), Box<dyn Error>> {
        assert_eq!(
            unsigned_distribution(&[1, 2, 3, 4, 5])?,
            UnsignedDistribution {
                count: 5,
                minimum: 1,
                median: 3,
                nearest_rank_p95: 5,
                maximum: 5,
            }
        );
        Ok(())
    }

    #[test]
    fn frame_group_labels_use_the_fdsn_empty_location_convention() {
        assert_eq!(group_label("CI", "GSC", "", "HN"), "CI.GSC.--.HN");
        assert_eq!(group_label("CI", "PASC", "00", "HH"), "CI.PASC.00.HH");
    }

    #[test]
    fn declared_station_phase_is_explicit_and_within_one_native_period() {
        assert!(validate_declared_phase(0).is_ok());
        assert!(validate_declared_phase(9_999_999).is_ok());
        assert!(validate_declared_phase(-1).is_err());
        assert!(validate_declared_phase(10_000_000).is_err());
    }

    #[test]
    fn receipt_paths_are_normalized_without_traversal() -> Result<(), Box<dyn Error>> {
        assert_eq!(
            normalize_relative_path("stationxml\\CI_TEST.xml")?,
            "stationxml/CI_TEST.xml"
        );
        for rejected in [
            "",
            ".",
            "../private",
            "..\\private",
            "stationxml/../private",
            "/absolute/private",
        ] {
            assert!(normalize_relative_path(rejected).is_err(), "{rejected}");
        }
        Ok(())
    }

    #[test]
    fn private_result_refuses_git_worktrees() -> Result<(), Box<dyn Error>> {
        let manifest_directory = Path::new(env!("CARGO_MANIFEST_DIR")).canonicalize()?;
        assert!(refuse_git_worktree(&manifest_directory).is_err());
        assert!(
            write_result_to_path(&manifest_directory.join("private-stage-1.json"), b"{}").is_err()
        );
        Ok(())
    }

    #[test]
    fn private_result_is_absolute_and_no_clobber() -> Result<(), Box<dyn Error>> {
        assert!(write_result_to_path(Path::new("relative.json"), b"first").is_err());

        let directory = tempfile::tempdir()?;
        assert!(find_repository_root(directory.path()).is_none());
        let target = directory.path().join("stage-1.json");
        write_result_to_path(&target, b"first")?;
        assert_eq!(fs::read(&target)?, b"first");
        assert!(write_result_to_path(&target, b"second").is_err());
        assert_eq!(fs::read(&target)?, b"first");
        Ok(())
    }
}
