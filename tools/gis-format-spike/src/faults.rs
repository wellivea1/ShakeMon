//! Deterministic fresh-process GeoPackage malformed-input/resource corpus.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use processkit::{Command, ProcessGroup, ProcessGroupOptions};
use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::geopackage_stack::{
    GeopackageArchive, OpenCancelled, OpenCheckpoint, SqlitePolicyAction, preflight_sqlite_header,
};
use crate::model::LogicalFeature;
use crate::preflight::sha256;
use crate::{EXPERIMENT_SCHEMA, MAX_ITEM_BYTES, MAX_PACKAGE_BYTES};

const REPORT_SCHEMA: &str = "eew.gis3.geopackage-fault-report/1";
const PROBE_SCHEMA: &str = "eew.gis3.geopackage-fault-probe/1";
const EVIDENCE_CLASS: &str = "registered synthetic/fault-injection and component evidence";
const MEMORY_CAP_BYTES: u64 = 256 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(2);
const SAMPLE_PERIOD: Duration = Duration::from_millis(1);
const PROBE_HOLD: Duration = Duration::from_millis(15);

/// One source package admitted by the preceding deterministic gate.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultSourceArtifact {
    /// `real` or `synthetic`.
    pub fixture: String,
    /// Frozen build output name.
    pub file: String,
    /// Exact bytes.
    pub bytes: u64,
    /// Exact SHA-256.
    pub sha256: String,
}

/// Exact containment and measurement contract used for every child.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainmentReceipt {
    /// Safe process container implementation.
    pub harness: String,
    /// Active OS containment mechanism.
    pub mechanism: String,
    /// Hard job-wide committed-memory cap.
    pub hard_commit_cap_bytes: u64,
    /// Registered peak working-set ceiling checked independently.
    pub peak_working_set_ceiling_bytes: u64,
    /// Registered wall-clock ceiling.
    pub wall_timeout_ms: u64,
    /// Resident-memory sampling period.
    pub resident_sample_period_ms: u64,
    /// Race-free Windows launch sequence supplied by the harness.
    pub launch_sequence: String,
}

/// Exact package added by the isolated fault-harness feature graph.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessDependencyReceipt {
    /// Cargo package name.
    pub name: String,
    /// Exact locked version.
    pub version: String,
    /// Cargo-declared SPDX expression.
    pub license_expression: String,
    /// Scope in this experiment.
    pub role: String,
}

/// Typed outcome written by a child rather than inferred from process status.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", deny_unknown_fields)]
pub enum ProbeOutcome {
    /// Candidate rejected malformed input.
    Rejected {
        /// Bounded stage that returned the rejection.
        stage: String,
    },
    /// Valid control was fully decoded.
    Accepted {
        /// Decoded features.
        features: u64,
        /// Decoded coordinate tuples.
        points: u64,
        /// Stable logical fingerprint.
        logical_sha256: String,
    },
    /// A prohibited SQLite action was refused or neutralized.
    PolicyBlocked {
        /// Frozen action identity.
        action: String,
        /// Stable observation identity.
        observation: String,
    },
    /// A prohibited SQLite action unexpectedly became effective.
    PolicyAllowed {
        /// Frozen action identity.
        action: String,
        /// Stable observation identity.
        observation: String,
    },
    /// Candidate open stopped at the requested cancellation checkpoint.
    Cancelled {
        /// Frozen checkpoint identity.
        checkpoint: String,
    },
    /// A path containing a parent/root/prefix component was rejected.
    PathRejected,
    /// An already-open archive retained the exact original logical snapshot.
    StableSnapshot {
        /// Original and post-replacement logical fingerprint.
        logical_sha256: String,
    },
    /// An already-open archive observed a different logical snapshot.
    ChangedSnapshot {
        /// Original fingerprint.
        before_sha256: String,
        /// Post-replacement fingerprint.
        after_sha256: String,
    },
    /// Harness coordination failed before a candidate verdict existed.
    CoordinationFailed {
        /// Stable failure identity.
        reason: String,
    },
}

/// Exact result emitted by one hidden child probe.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeReceipt {
    /// Evidence schema.
    pub schema_version: String,
    /// Requested action.
    pub action: String,
    /// Typed observed outcome.
    pub outcome: ProbeOutcome,
}

/// Machine receipt for one mutation and one fresh subprocess.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultCaseReceipt {
    /// Stable case ID.
    pub id: String,
    /// Registered fault family.
    pub family: String,
    /// Frozen requirement identities exercised by this case.
    pub registered_requirements: Vec<String>,
    /// Source fixture.
    pub fixture: String,
    /// Mutation/action description.
    pub mutation: String,
    /// Exact mutated artifact bytes.
    pub artifact_bytes: u64,
    /// Exact mutated artifact SHA-256.
    pub artifact_sha256: String,
    /// Whether two independently generated artifacts were byte-identical.
    pub independently_deterministic: bool,
    /// Whether this is a registered dangerous allocation-count case.
    pub dangerous_allocation_case: bool,
    /// Expected typed outcome class.
    pub expected_outcome: String,
    /// Child's typed outcome, when it wrote a complete receipt.
    pub observed_outcome: Option<ProbeOutcome>,
    /// OS exit code, absent on a timeout/signal.
    pub exit_code: Option<i32>,
    /// Whether the process harness killed the child at the deadline.
    pub timed_out: bool,
    /// Wall time including the deliberate sampling holds.
    pub elapsed_microseconds: u64,
    /// Peak resident working set sampled from the child process.
    pub peak_working_set_bytes: Option<u64>,
    /// Peak committed bytes charged to the one-child Job Object.
    pub peak_committed_bytes: Option<u64>,
    /// Number of resident-memory samples.
    pub resource_samples: usize,
    /// Whether replacement was actually performed for the replacement case.
    pub replacement_performed: Option<bool>,
    /// Whether no SQLite sidecar or unexpected file appeared.
    pub no_unexpected_writes: bool,
    /// Exact unexpected relative file names, if any.
    pub unexpected_writes: Vec<String>,
    /// Final engineering verdict.
    pub verdict: String,
}

/// Coverage disposition for one frozen registration requirement.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultCoverageReceipt {
    /// Stable requirement identity.
    pub requirement: String,
    /// `pass`, `not_applicable`, or `insufficient_evidence`.
    pub verdict: String,
    /// Dynamic case IDs or exact source-inspection rationale.
    pub evidence: Vec<String>,
}

/// Full GeoPackage fault/resource evidence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeopackageFaultReport {
    /// Evidence schema.
    pub schema_version: String,
    /// Frozen experiment schema.
    pub experiment_schema: String,
    /// Evidence class.
    pub evidence_class: String,
    /// Exact candidate stack.
    pub candidate: Vec<String>,
    /// Source packages.
    pub source_artifacts: Vec<FaultSourceArtifact>,
    /// Exact subprocess containment contract.
    pub containment: ContainmentReceipt,
    /// Exact resolved package delta introduced only by `fault-harness`.
    pub harness_dependency_delta: Vec<HarnessDependencyReceipt>,
    /// SHA-256 over the ordered IDs/actions/mutated artifact hashes.
    pub corpus_sha256: String,
    /// Whether every mutation independently rebuilt byte-identically.
    pub corpus_independently_deterministic: bool,
    /// Complete dynamic cases.
    pub cases: Vec<FaultCaseReceipt>,
    /// Frozen-requirement coverage.
    pub coverage: Vec<FaultCoverageReceipt>,
    /// Passed dynamic cases.
    pub passed_cases: usize,
    /// Failed dynamic cases.
    pub failed_cases: usize,
    /// Honest gate verdict.
    pub gate_verdict: String,
    /// Explicit claim boundary.
    pub claim_limit: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FixtureKind {
    Real,
    Synthetic,
}

impl FixtureKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Real => "real",
            Self::Synthetic => "synthetic",
        }
    }

    const fn file(self) -> &'static str {
        match self {
            Self::Real => "real-context.gpkg",
            Self::Synthetic => "synthetic-context.gpkg",
        }
    }
}

#[derive(Clone, Debug)]
enum Mutation {
    Copy,
    Raw(Vec<u8>),
    TruncatePrefix(usize),
    TruncateSuffix(usize),
    Append(Vec<u8>),
    Flip { offset: usize, mask: u8 },
    Patch { offset: usize, bytes: Vec<u8> },
    OversizedFile,
    Sql(&'static str),
    Geometry(Vec<u8>),
}

#[derive(Clone, Debug)]
enum ProbeAction {
    OpenDecode,
    Policy(SqlitePolicyAction),
    Cancel(OpenCheckpoint),
    PathTraversal,
    Replacement,
}

impl ProbeAction {
    fn argument(&self) -> String {
        match self {
            Self::OpenDecode => "open_decode".to_owned(),
            Self::Policy(action) => format!("policy:{}", action.as_str()),
            Self::Cancel(_) => "cancel".to_owned(),
            Self::PathTraversal => "path_traversal".to_owned(),
            Self::Replacement => "replacement".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ExpectedOutcome {
    Rejected,
    Accepted,
    PolicyBlocked,
    Cancelled,
    PathRejected,
    StableOrRejected,
}

impl ExpectedOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Rejected => "rejected",
            Self::Accepted => "accepted",
            Self::PolicyBlocked => "policy_blocked",
            Self::Cancelled => "cancelled",
            Self::PathRejected => "path_rejected",
            Self::StableOrRejected => "stable_snapshot_or_typed_rejection",
        }
    }

    fn matches(self, outcome: &ProbeOutcome) -> bool {
        match self {
            Self::Rejected => matches!(outcome, ProbeOutcome::Rejected { .. }),
            Self::Accepted => matches!(outcome, ProbeOutcome::Accepted { .. }),
            Self::PolicyBlocked => matches!(outcome, ProbeOutcome::PolicyBlocked { .. }),
            Self::Cancelled => matches!(outcome, ProbeOutcome::Cancelled { .. }),
            Self::PathRejected => matches!(outcome, ProbeOutcome::PathRejected),
            Self::StableOrRejected => matches!(
                outcome,
                ProbeOutcome::StableSnapshot { .. } | ProbeOutcome::Rejected { .. }
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Setup {
    None,
    ExclusiveLock,
    Replacement,
}

#[derive(Clone, Debug)]
struct FaultSpec {
    id: String,
    family: &'static str,
    fixture: FixtureKind,
    mutation: Mutation,
    description: &'static str,
    action: ProbeAction,
    expected: ExpectedOutcome,
    dangerous: bool,
    setup: Setup,
    coverage: Vec<&'static str>,
}

type GeometryCase = (
    &'static str,
    &'static str,
    Vec<u8>,
    bool,
    &'static [&'static str],
);

#[derive(Debug)]
struct GeneratedCase {
    spec: FaultSpec,
    directory: PathBuf,
    input: PathBuf,
    receipt: PathBuf,
    artifact_bytes: u64,
    artifact_sha256: String,
    deterministic: bool,
}

/// Generates and executes the complete registered GeoPackage fault corpus.
pub fn run(input: &Path, work: &Path, output: &Path) -> anyhow::Result<()> {
    if work.exists() {
        anyhow::bail!("fault work directory already exists: {}", work.display())
    }
    if output.exists() {
        anyhow::bail!("fault report already exists: {}", output.display())
    }
    let output_parent = output
        .parent()
        .ok_or_else(|| anyhow::anyhow!("fault report path has no parent"))?;
    fs::create_dir_all(output_parent)?;
    fs::create_dir(work)?;

    let sources = validate_sources(input)?;
    let specs = fault_specs();
    let mut generated = Vec::with_capacity(specs.len());
    for (index, spec) in specs.into_iter().enumerate() {
        generated.push(generate_case(input, work, index, spec)?);
    }

    let corpus_sha256 = corpus_hash(&generated)?;
    let deterministic = generated.iter().all(|case| case.deterministic);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (cases, mechanism) = runtime.block_on(execute_cases(generated))?;
    let coverage = coverage_receipts(&cases);
    let passed_cases = cases.iter().filter(|case| case.verdict == "pass").count();
    let failed_cases = cases.len().saturating_sub(passed_cases);
    let gate_verdict = if failed_cases == 0 && deterministic {
        "pass — every registered dynamic GeoPackage malformed-input/resource case rejected or retained the allowed stable snapshot within the hard cap and wall/working-set ceilings; integration-only scene/cache invariants remain outside this standalone gate"
    } else {
        "fail — at least one registered dynamic GeoPackage malformed-input/resource case or deterministic-corpus invariant failed"
    };
    let report = GeopackageFaultReport {
        schema_version: REPORT_SCHEMA.to_owned(),
        experiment_schema: EXPERIMENT_SCHEMA.to_owned(),
        evidence_class: EVIDENCE_CLASS.to_owned(),
        candidate: vec![
            "geopackage=0.9.1; default-features=false; bundled,geo-types".to_owned(),
            "rusqlite=0.40.2; default-features=false; bundled,functions,limits".to_owned(),
            "libsqlite3-sys=0.38.2; bundled SQLite=3.53.2".to_owned(),
        ],
        source_artifacts: sources,
        containment: ContainmentReceipt {
            harness: "processkit 3.3.4; default-features=false; limits".to_owned(),
            mechanism,
            hard_commit_cap_bytes: MEMORY_CAP_BYTES,
            peak_working_set_ceiling_bytes: MEMORY_CAP_BYTES,
            wall_timeout_ms: u64::try_from(TIMEOUT.as_millis())?,
            resident_sample_period_ms: u64::try_from(SAMPLE_PERIOD.as_millis())?,
            launch_sequence: "Windows CREATE_SUSPENDED -> create/configure Job Object -> AssignProcessToJobObject -> resume primary thread".to_owned(),
        },
        harness_dependency_delta: harness_dependency_delta(),
        corpus_sha256,
        corpus_independently_deterministic: deterministic,
        cases,
        coverage,
        passed_cases,
        failed_cases,
        gate_verdict: gate_verdict.to_owned(),
        claim_limit: "Registered fault-injection/component evidence on one local Windows host only. It is not independent review, a security qualification, a detailed-context need/adoption decision, a cartographic result, or scientific/operational evidence. Cancellation/cache/scientific-scene invariants that require application integration remain pending.".to_owned(),
    };
    write_new(output, &serde_json::to_vec_pretty(&report)?)?;
    if failed_cases != 0 || !deterministic {
        anyhow::bail!(
            "GeoPackage fault/resource gate failed; inspect {}",
            output.display()
        )
    }
    Ok(())
}

/// Runs one hidden child probe and writes exactly one typed receipt.
#[allow(clippy::too_many_arguments)]
pub fn run_probe(
    input: &Path,
    receipt: &Path,
    action: &str,
    cancel_at: Option<&str>,
    ready: Option<&Path>,
    continue_file: Option<&Path>,
    root: Option<&Path>,
    member: Option<&Path>,
) -> anyhow::Result<()> {
    std::thread::sleep(PROBE_HOLD);
    let outcome = match action {
        "open_decode" => probe_open_decode(input),
        "cancel" => {
            let checkpoint = OpenCheckpoint::parse(
                cancel_at.ok_or_else(|| anyhow::anyhow!("cancel probe lacks checkpoint"))?,
            )?;
            match GeopackageArchive::open_cancel_at(input, checkpoint) {
                Ok(_) => ProbeOutcome::Accepted {
                    features: 0,
                    points: 0,
                    logical_sha256: "unexpected_archive_return".to_owned(),
                },
                Err(error)
                    if error
                        .downcast_ref::<OpenCancelled>()
                        .is_some_and(|cancelled| cancelled.checkpoint() == checkpoint) =>
                {
                    ProbeOutcome::Cancelled {
                        checkpoint: checkpoint.as_str().to_owned(),
                    }
                }
                Err(_) => ProbeOutcome::Rejected {
                    stage: "unexpected_pre_cancellation_failure".to_owned(),
                },
            }
        }
        "path_traversal" => {
            let root = root.ok_or_else(|| anyhow::anyhow!("path probe lacks root"))?;
            let member = member.ok_or_else(|| anyhow::anyhow!("path probe lacks member"))?;
            match safe_member_path(root, member) {
                Ok(_) => ProbeOutcome::CoordinationFailed {
                    reason: "path_traversal_was_accepted".to_owned(),
                },
                Err(_) => ProbeOutcome::PathRejected,
            }
        }
        "replacement" => probe_replacement(
            input,
            ready.ok_or_else(|| anyhow::anyhow!("replacement probe lacks ready path"))?,
            continue_file
                .ok_or_else(|| anyhow::anyhow!("replacement probe lacks continue path"))?,
        ),
        value if value.starts_with("policy:") => {
            let policy = SqlitePolicyAction::parse(&value["policy:".len()..])?;
            match GeopackageArchive::open(input) {
                Err(_) => ProbeOutcome::Rejected {
                    stage: "policy_open".to_owned(),
                },
                Ok(archive) => match archive.probe_policy(policy) {
                    Err(_) => ProbeOutcome::Rejected {
                        stage: "policy_probe".to_owned(),
                    },
                    Ok(policy_receipt) if policy_receipt.blocked => ProbeOutcome::PolicyBlocked {
                        action: policy_receipt.action.as_str().to_owned(),
                        observation: policy_receipt.observation.to_owned(),
                    },
                    Ok(policy_receipt) => ProbeOutcome::PolicyAllowed {
                        action: policy_receipt.action.as_str().to_owned(),
                        observation: policy_receipt.observation.to_owned(),
                    },
                },
            }
        }
        _ => anyhow::bail!("unknown fault probe action {action}"),
    };
    let probe = ProbeReceipt {
        schema_version: PROBE_SCHEMA.to_owned(),
        action: action.to_owned(),
        outcome,
    };
    write_new(receipt, &serde_json::to_vec_pretty(&probe)?)?;
    std::thread::sleep(PROBE_HOLD);
    Ok(())
}

fn probe_open_decode(path: &Path) -> ProbeOutcome {
    match GeopackageArchive::open(path) {
        Err(_) => ProbeOutcome::Rejected {
            stage: "open".to_owned(),
        },
        Ok(archive) => match archive.all_features() {
            Err(_) => ProbeOutcome::Rejected {
                stage: "decode".to_owned(),
            },
            Ok(features) => {
                accepted_outcome(&features).unwrap_or_else(|_| ProbeOutcome::Rejected {
                    stage: "logical_receipt".to_owned(),
                })
            }
        },
    }
}

fn probe_replacement(path: &Path, ready: &Path, continue_file: &Path) -> ProbeOutcome {
    let archive = match GeopackageArchive::open(path) {
        Ok(archive) => archive,
        Err(_) => {
            return ProbeOutcome::Rejected {
                stage: "replacement_open".to_owned(),
            };
        }
    };
    let before = match archive
        .all_features()
        .and_then(|features| logical_hash(&features))
    {
        Ok(hash) => hash,
        Err(_) => {
            return ProbeOutcome::Rejected {
                stage: "replacement_before_decode".to_owned(),
            };
        }
    };
    if write_new(ready, b"ready").is_err() {
        return ProbeOutcome::CoordinationFailed {
            reason: "ready_marker_write_failed".to_owned(),
        };
    }
    let deadline = Instant::now() + Duration::from_millis(1_000);
    while !continue_file.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    if !continue_file.exists() {
        return ProbeOutcome::CoordinationFailed {
            reason: "continue_marker_timeout".to_owned(),
        };
    }
    match archive
        .all_features()
        .and_then(|features| logical_hash(&features))
    {
        Err(_) => ProbeOutcome::Rejected {
            stage: "replacement_after_decode".to_owned(),
        },
        Ok(after) if after == before => ProbeOutcome::StableSnapshot {
            logical_sha256: before,
        },
        Ok(after) => ProbeOutcome::ChangedSnapshot {
            before_sha256: before,
            after_sha256: after,
        },
    }
}

fn accepted_outcome(features: &[LogicalFeature]) -> anyhow::Result<ProbeOutcome> {
    let points = features.iter().try_fold(0_u64, |sum, feature| {
        sum.checked_add(u64::try_from(feature.point_count())?)
            .ok_or_else(|| anyhow::anyhow!("fault probe point count overflow"))
    })?;
    Ok(ProbeOutcome::Accepted {
        features: u64::try_from(features.len())?,
        points,
        logical_sha256: logical_hash(features)?,
    })
}

fn logical_hash(features: &[LogicalFeature]) -> anyhow::Result<String> {
    let mut ordered: Vec<&LogicalFeature> = features.iter().collect();
    ordered.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(sha256(&serde_json::to_vec(&ordered)?))
}

fn safe_member_path(root: &Path, member: &Path) -> anyhow::Result<PathBuf> {
    if member.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        anyhow::bail!("package member path escapes its admitted root")
    }
    let admitted_root = fs::canonicalize(root)?;
    let candidate = fs::canonicalize(root.join(member))?;
    if !candidate.starts_with(&admitted_root) {
        anyhow::bail!("package member resolves outside its admitted root")
    }
    Ok(candidate)
}

fn validate_sources(input: &Path) -> anyhow::Result<Vec<FaultSourceArtifact>> {
    let inventory: crate::report::PackageInventory =
        serde_json::from_slice(&fs::read(input.join("package-inventory.json"))?)?;
    let mut sources = Vec::new();
    for fixture in [FixtureKind::Real, FixtureKind::Synthetic] {
        let path = input.join(fixture.file());
        let bytes = fs::read(&path)?;
        preflight_sqlite_header(&bytes)?;
        let hash = sha256(&bytes);
        let admitted = inventory
            .artifacts
            .iter()
            .find(|artifact| artifact.file == fixture.file())
            .ok_or_else(|| anyhow::anyhow!("package inventory lacks {}", fixture.file()))?;
        if admitted.bytes != u64::try_from(bytes.len())? || admitted.sha256 != hash {
            anyhow::bail!(
                "{} differs from the committed package inventory",
                fixture.file()
            )
        }
        sources.push(FaultSourceArtifact {
            fixture: fixture.as_str().to_owned(),
            file: fixture.file().to_owned(),
            bytes: u64::try_from(bytes.len())?,
            sha256: hash,
        });
    }
    Ok(sources)
}

fn generate_case(
    input: &Path,
    work: &Path,
    index: usize,
    spec: FaultSpec,
) -> anyhow::Result<GeneratedCase> {
    let directory = work.join(format!("{:03}-{}", index + 1, spec.id));
    fs::create_dir(&directory)?;
    let candidate = directory.join("candidate.gpkg");
    let source = input.join(spec.fixture.file());
    apply_mutation(&source, &candidate, &spec.mutation)?;

    let repeated = tempfile::tempdir()?;
    let repeated_path = repeated.path().join("candidate.gpkg");
    apply_mutation(&source, &repeated_path, &spec.mutation)?;
    let first_bytes = fs::read(&candidate)?;
    let repeated_bytes = fs::read(&repeated_path)?;
    let deterministic = first_bytes == repeated_bytes;
    if directory_has_sqlite_sidecar(&directory)? || directory_has_sqlite_sidecar(repeated.path())? {
        anyhow::bail!("fault mutation {} left a SQLite sidecar", spec.id)
    }
    if spec.setup == Setup::Replacement {
        write_new(&directory.join("replacement.gpkg"), b"not a GeoPackage")?;
    }
    Ok(GeneratedCase {
        spec,
        directory: directory.clone(),
        input: candidate,
        receipt: directory.join("probe-receipt.json"),
        artifact_bytes: u64::try_from(first_bytes.len())?,
        artifact_sha256: sha256(&first_bytes),
        deterministic,
    })
}

fn apply_mutation(source: &Path, output: &Path, mutation: &Mutation) -> anyhow::Result<()> {
    let source_bytes = fs::read(source)?;
    match mutation {
        Mutation::Copy => write_new(output, &source_bytes)?,
        Mutation::Raw(bytes) => write_new(output, bytes)?,
        Mutation::TruncatePrefix(length) => {
            let bytes = source_bytes
                .get(..(*length).min(source_bytes.len()))
                .ok_or_else(|| anyhow::anyhow!("prefix mutation range failed"))?;
            write_new(output, bytes)?;
        }
        Mutation::TruncateSuffix(length) => {
            let retained = source_bytes.len().saturating_sub(*length);
            write_new(output, &source_bytes[..retained])?;
        }
        Mutation::Append(suffix) => {
            let mut bytes = source_bytes;
            bytes.extend_from_slice(suffix);
            write_new(output, &bytes)?;
        }
        Mutation::Flip { offset, mask } => {
            let mut bytes = source_bytes;
            let value = bytes
                .get_mut(*offset)
                .ok_or_else(|| anyhow::anyhow!("flip mutation offset is out of range"))?;
            *value ^= *mask;
            write_new(output, &bytes)?;
        }
        Mutation::Patch {
            offset,
            bytes: patch,
        } => {
            let mut bytes = source_bytes;
            let end = offset
                .checked_add(patch.len())
                .ok_or_else(|| anyhow::anyhow!("patch mutation range overflow"))?;
            let range = bytes
                .get_mut(*offset..end)
                .ok_or_else(|| anyhow::anyhow!("patch mutation range is out of bounds"))?;
            range.copy_from_slice(patch);
            write_new(output, &bytes)?;
        }
        Mutation::OversizedFile => {
            write_new(output, &source_bytes)?;
            let file = OpenOptions::new().write(true).open(output)?;
            file.set_len(u64::try_from(MAX_PACKAGE_BYTES)?.saturating_add(1))?;
            file.sync_all()?;
        }
        Mutation::Sql(sql) => {
            write_new(output, &source_bytes)?;
            let connection = Connection::open_with_flags(
                output,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
            connection.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA journal_mode = DELETE;")?;
            connection.execute_batch(sql)?;
            connection.close().map_err(|(_, error)| error)?;
        }
        Mutation::Geometry(blob) => {
            write_new(output, &source_bytes)?;
            let connection = Connection::open_with_flags(
                output,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            connection.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
            connection.execute(
                "UPDATE context SET geom = ?1 WHERE fid = (SELECT min(fid) FROM context)",
                [blob],
            )?;
            connection.close().map_err(|(_, error)| error)?;
        }
    }
    Ok(())
}

async fn execute_cases(
    generated: Vec<GeneratedCase>,
) -> anyhow::Result<(Vec<FaultCaseReceipt>, String)> {
    let executable = std::env::current_exe()?;
    let mut receipts = Vec::with_capacity(generated.len());
    let mut observed_mechanism: Option<String> = None;
    for case in generated {
        let options = ProcessGroupOptions::default()
            .max_memory(MEMORY_CAP_BYTES)
            .max_processes(1);
        let group = ProcessGroup::with_options(options)?;
        let mechanism = format!("{:?}", group.mechanism());
        if let Some(prior) = &observed_mechanism {
            if prior != &mechanism {
                anyhow::bail!("fault harness containment mechanism changed within one run")
            }
        } else {
            observed_mechanism = Some(mechanism.clone());
        }

        let mut lock = if case.spec.setup == Setup::ExclusiveLock {
            let connection = Connection::open_with_flags(
                &case.input,
                OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            connection.execute_batch("PRAGMA journal_mode = DELETE; BEGIN EXCLUSIVE")?;
            Some(connection)
        } else {
            None
        };

        let before_files = relative_files(&case.directory)?;
        let ready = case.directory.join("replacement-ready");
        let continue_file = case.directory.join("replacement-continue");
        let mut command = Command::new(&executable)
            .arg("fault-probe")
            .arg("--input")
            .arg(&case.input)
            .arg("--receipt")
            .arg(&case.receipt)
            .arg("--action")
            .arg(case.spec.action.argument())
            .timeout(TIMEOUT)
            .create_no_window();
        match &case.spec.action {
            ProbeAction::Cancel(checkpoint) => {
                command = command.arg("--cancel-at").arg(checkpoint.as_str());
            }
            ProbeAction::PathTraversal => {
                command = command
                    .arg("--root")
                    .arg(&case.directory)
                    .arg("--member")
                    .arg(Path::new("../outside.gpkg"));
            }
            ProbeAction::Replacement => {
                command = command
                    .arg("--ready")
                    .arg(&ready)
                    .arg("--continue-file")
                    .arg(&continue_file);
            }
            ProbeAction::OpenDecode | ProbeAction::Policy(_) => {}
        }
        let process = group.start(&command).await?;
        let (profile, replacement_performed) = if case.spec.setup == Setup::Replacement {
            let replacement = case.directory.join("replacement.gpkg");
            let opened_original = case.directory.join("opened-original.gpkg");
            let profile_future = process.profile(SAMPLE_PERIOD);
            let replacement_future = coordinate_replacement(
                &case.input,
                &replacement,
                &opened_original,
                &ready,
                &continue_file,
            );
            let (profile, replaced) = tokio::join!(profile_future, replacement_future);
            (profile?, Some(replaced?))
        } else {
            (process.profile(SAMPLE_PERIOD).await?, None)
        };
        let group_stats = group.stats()?;
        if let Some(connection) = lock.take() {
            connection.execute_batch("ROLLBACK")?;
            connection.close().map_err(|(_, error)| error)?;
        }

        let probe = fs::read(&case.receipt)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<ProbeReceipt>(&bytes).ok())
            .filter(|probe| probe.schema_version == PROBE_SCHEMA);
        let observed_outcome = probe.map(|probe| probe.outcome);
        let after_files = relative_files(&case.directory)?;
        let allowed = BTreeSet::from([
            PathBuf::from("probe-receipt.json"),
            PathBuf::from("replacement-ready"),
            PathBuf::from("replacement-continue"),
            PathBuf::from("opened-original.gpkg"),
        ]);
        let unexpected_writes: Vec<String> = after_files
            .difference(&before_files)
            .filter(|path| !allowed.contains(*path))
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect();
        let no_sidecars = !directory_has_sqlite_sidecar(&case.directory)?;
        let no_unexpected_writes = unexpected_writes.is_empty() && no_sidecars;
        let elapsed_microseconds = u64::try_from(profile.duration.as_micros()).unwrap_or(u64::MAX);
        let within_time = !profile.timed_out() && profile.duration <= TIMEOUT;
        let working_set_ok = profile
            .peak_memory_bytes
            .is_some_and(|bytes| bytes <= MEMORY_CAP_BYTES);
        let committed_ok = group_stats
            .peak_memory_bytes
            .is_some_and(|bytes| bytes <= MEMORY_CAP_BYTES);
        let typed_outcome_ok = observed_outcome
            .as_ref()
            .is_some_and(|outcome| case.spec.expected.matches(outcome));
        let replacement_ok = replacement_performed.is_none_or(|performed| performed);
        let passed = case.deterministic
            && profile.code() == Some(0)
            && within_time
            && profile.samples > 0
            && working_set_ok
            && committed_ok
            && typed_outcome_ok
            && replacement_ok
            && no_unexpected_writes;
        receipts.push(FaultCaseReceipt {
            id: case.spec.id,
            family: case.spec.family.to_owned(),
            registered_requirements: case
                .spec
                .coverage
                .iter()
                .map(|value| (*value).to_owned())
                .collect(),
            fixture: case.spec.fixture.as_str().to_owned(),
            mutation: case.spec.description.to_owned(),
            artifact_bytes: case.artifact_bytes,
            artifact_sha256: case.artifact_sha256,
            independently_deterministic: case.deterministic,
            dangerous_allocation_case: case.spec.dangerous,
            expected_outcome: case.spec.expected.as_str().to_owned(),
            observed_outcome,
            exit_code: profile.code(),
            timed_out: profile.timed_out(),
            elapsed_microseconds,
            peak_working_set_bytes: profile.peak_memory_bytes,
            peak_committed_bytes: group_stats.peak_memory_bytes,
            resource_samples: profile.samples,
            replacement_performed,
            no_unexpected_writes,
            unexpected_writes,
            verdict: if passed { "pass" } else { "fail" }.to_owned(),
        });
    }
    Ok((
        receipts,
        observed_mechanism.ok_or_else(|| anyhow::anyhow!("fault corpus was empty"))?,
    ))
}

async fn coordinate_replacement(
    candidate: &Path,
    replacement: &Path,
    opened_original: &Path,
    ready: &Path,
    continue_file: &Path,
) -> anyhow::Result<bool> {
    let deadline = Instant::now() + Duration::from_millis(1_000);
    while !ready.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    if !ready.exists() {
        write_new(continue_file, b"continue")?;
        return Ok(false);
    }
    let replaced = if fs::rename(candidate, opened_original).is_ok() {
        if fs::rename(replacement, candidate).is_ok() {
            true
        } else {
            let _ = fs::rename(opened_original, candidate);
            false
        }
    } else {
        fs::copy(replacement, candidate).is_ok()
    };
    write_new(continue_file, b"continue")?;
    Ok(replaced)
}

fn corpus_hash(cases: &[GeneratedCase]) -> anyhow::Result<String> {
    #[derive(Serialize)]
    struct CorpusEntry<'a> {
        id: &'a str,
        fixture: &'a str,
        action: String,
        artifact_sha256: &'a str,
    }
    let entries: Vec<_> = cases
        .iter()
        .map(|case| CorpusEntry {
            id: &case.spec.id,
            fixture: case.spec.fixture.as_str(),
            action: case.spec.action.argument(),
            artifact_sha256: &case.artifact_sha256,
        })
        .collect();
    Ok(sha256(&serde_json::to_vec(&entries)?))
}

fn coverage_receipts(cases: &[FaultCaseReceipt]) -> Vec<FaultCoverageReceipt> {
    let mut by_requirement: BTreeMap<String, Vec<&FaultCaseReceipt>> = BTreeMap::new();
    for case in cases {
        for requirement in &case.registered_requirements {
            by_requirement
                .entry(requirement.clone())
                .or_default()
                .push(case);
        }
    }
    let mut coverage: Vec<_> = by_requirement
        .into_iter()
        .map(|(requirement, matching)| FaultCoverageReceipt {
            requirement,
            verdict: if matching.iter().all(|case| case.verdict == "pass") {
                "pass"
            } else {
                "fail"
            }
            .to_owned(),
            evidence: matching.iter().map(|case| case.id.clone()).collect(),
        })
        .collect();
    let all_pass = cases.iter().all(|case| case.verdict == "pass");
    let all_no_writes = cases.iter().all(|case| case.no_unexpected_writes);
    let all_bounded = cases.iter().all(|case| {
        !case.timed_out
            && case.elapsed_microseconds <= u64::try_from(TIMEOUT.as_micros()).unwrap_or(u64::MAX)
            && case
                .peak_working_set_bytes
                .is_some_and(|bytes| bytes <= MEMORY_CAP_BYTES)
            && case
                .peak_committed_bytes
                .is_some_and(|bytes| bytes <= MEMORY_CAP_BYTES)
    });
    let dangerous: Vec<String> = cases
        .iter()
        .filter(|case| case.dangerous_allocation_case)
        .map(|case| case.id.clone())
        .collect();
    coverage.extend([
        FaultCoverageReceipt {
            requirement: "fresh_subprocess_panic_abort_hang_and_resource_bounds".to_owned(),
            verdict: if all_pass && all_bounded { "pass" } else { "fail" }.to_owned(),
            evidence: vec![format!(
                "all {} cases used distinct one-child Job Objects and typed exit/resource receipts",
                cases.len()
            )],
        },
        FaultCoverageReceipt {
            requirement: "dangerous_allocations_under_verified_hard_cap".to_owned(),
            verdict: if !dangerous.is_empty()
                && dangerous.iter().all(|id| {
                    cases
                        .iter()
                        .find(|case| &case.id == id)
                        .is_some_and(|case| case.verdict == "pass")
                }) {
                "pass"
            } else {
                "fail"
            }
            .to_owned(),
            evidence: dangerous,
        },
        FaultCoverageReceipt {
            requirement: "no_out_of_scope_writes_or_sqlite_sidecars".to_owned(),
            verdict: if all_no_writes { "pass" } else { "fail" }.to_owned(),
            evidence: vec![
                "every case snapshots its isolated directory and rejects WAL/SHM/journal or any unregistered child-created path".to_owned(),
            ],
        },
        FaultCoverageReceipt {
            requirement: "unsupported_tile_matrix".to_owned(),
            verdict: "not_applicable".to_owned(),
            evidence: vec![
                "GeoPackage candidate is the registered EPSG:4326 vector-feature/R-tree role and contains no tile matrix".to_owned(),
            ],
        },
        FaultCoverageReceipt {
            requirement: "runtime_network_and_external_object_store".to_owned(),
            verdict: "pass".to_owned(),
            evidence: vec![
                "candidate feature graph has no network backend; every child receives only one local path".to_owned(),
            ],
        },
        FaultCoverageReceipt {
            requirement: "application_cache_and_scientific_scene_unchanged".to_owned(),
            verdict: "insufficient_evidence".to_owned(),
            evidence: vec![
                "standalone format spike owns no application cache or scientific scene; application integration is prohibited until standalone gates pass".to_owned(),
            ],
        },
    ]);
    coverage.sort_by(|left, right| left.requirement.cmp(&right.requirement));
    coverage
}

fn relative_files(directory: &Path) -> anyhow::Result<BTreeSet<PathBuf>> {
    let mut files = BTreeSet::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            files.insert(PathBuf::from(entry.file_name()));
        }
    }
    Ok(files)
}

fn directory_has_sqlite_sidecar(directory: &Path) -> anyhow::Result<bool> {
    Ok(relative_files(directory)?.iter().any(|path| {
        let name = path.to_string_lossy().to_ascii_lowercase();
        name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal")
    }))
}

fn write_new(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn harness_dependency_delta() -> Vec<HarnessDependencyReceipt> {
    [
        ("async-trait", "0.1.92", "MIT OR Apache-2.0"),
        ("bytes", "1.12.1", "MIT"),
        (
            "encoding_rs",
            "0.8.35",
            "(Apache-2.0 OR MIT) AND BSD-3-Clause",
        ),
        ("futures-core", "0.3.34", "MIT OR Apache-2.0"),
        ("futures-sink", "0.3.34", "MIT OR Apache-2.0"),
        ("mio", "1.2.2", "MIT"),
        ("mutants", "0.0.4", "MIT"),
        ("pin-project-lite", "0.2.17", "Apache-2.0 OR MIT"),
        ("processkit", "3.3.4", "MIT"),
        ("signal-hook-registry", "1.4.8", "MIT OR Apache-2.0"),
        ("socket2", "0.6.5", "MIT OR Apache-2.0"),
        ("tokio", "1.53.1", "MIT"),
        ("tokio-macros", "2.7.2", "MIT"),
        ("tokio-stream", "0.1.19", "MIT"),
        ("tokio-util", "0.7.19", "MIT"),
        (
            "wasi",
            "0.11.1+wasi-snapshot-preview1",
            "Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT",
        ),
    ]
    .into_iter()
    .map(|(name, version, license_expression)| HarnessDependencyReceipt {
        name: name.to_owned(),
        version: version.to_owned(),
        license_expression: license_expression.to_owned(),
        role: "isolated fault-harness feature graph only; excluded from default candidate and production graphs".to_owned(),
    })
    .collect()
}

fn rejection_spec(
    id: &'static str,
    family: &'static str,
    fixture: FixtureKind,
    mutation: Mutation,
    description: &'static str,
    dangerous: bool,
    coverage: &[&'static str],
) -> FaultSpec {
    FaultSpec {
        id: id.to_owned(),
        family,
        fixture,
        mutation,
        description,
        action: ProbeAction::OpenDecode,
        expected: ExpectedOutcome::Rejected,
        dangerous,
        setup: Setup::None,
        coverage: coverage.to_vec(),
    }
}

fn fault_specs() -> Vec<FaultSpec> {
    let mut specs = vec![
        FaultSpec {
            id: "valid-real-control".to_owned(),
            family: "control",
            fixture: FixtureKind::Real,
            mutation: Mutation::Copy,
            description: "exact admitted real GeoPackage",
            action: ProbeAction::OpenDecode,
            expected: ExpectedOutcome::Accepted,
            dangerous: false,
            setup: Setup::None,
            coverage: vec!["valid_controls"],
        },
        FaultSpec {
            id: "valid-synthetic-control".to_owned(),
            family: "control",
            fixture: FixtureKind::Synthetic,
            mutation: Mutation::Copy,
            description: "exact registered synthetic GeoPackage",
            action: ProbeAction::OpenDecode,
            expected: ExpectedOutcome::Accepted,
            dangerous: false,
            setup: Setup::None,
            coverage: vec!["valid_controls"],
        },
        rejection_spec(
            "empty-file",
            "common_bytes",
            FixtureKind::Real,
            Mutation::Raw(Vec::new()),
            "empty package",
            false,
            &["empty_and_truncated"],
        ),
        rejection_spec(
            "prefix-truncated",
            "common_bytes",
            FixtureKind::Real,
            Mutation::TruncatePrefix(15),
            "15-byte prefix only",
            false,
            &["empty_and_truncated"],
        ),
        rejection_spec(
            "suffix-truncated",
            "common_bytes",
            FixtureKind::Real,
            Mutation::TruncateSuffix(4096),
            "last SQLite page removed without header rewrite",
            false,
            &["empty_and_truncated", "page_extent_and_counts"],
        ),
        rejection_spec(
            "appended-byte",
            "common_bytes",
            FixtureKind::Real,
            Mutation::Append(vec![0xa5]),
            "one unaccounted trailing byte",
            false,
            &["appended_and_extent_mismatch", "page_extent_and_counts"],
        ),
        rejection_spec(
            "wrong-sqlite-magic",
            "sqlite_header",
            FixtureKind::Real,
            Mutation::Patch {
                offset: 0,
                bytes: b"NotSQLiteFormat!".to_vec(),
            },
            "wrong 16-byte SQLite magic",
            false,
            &["wrong_magic_and_version"],
        ),
        rejection_spec(
            "wrong-file-format-version",
            "sqlite_header",
            FixtureKind::Real,
            Mutation::Patch {
                offset: 18,
                bytes: vec![2, 2],
            },
            "unsupported SQLite read/write file-format versions",
            false,
            &["wrong_magic_and_version"],
        ),
        rejection_spec(
            "invalid-page-size",
            "sqlite_header",
            FixtureKind::Real,
            Mutation::Patch {
                offset: 16,
                bytes: vec![0, 3],
            },
            "non-power-of-two SQLite page size",
            false,
            &["page_extent_and_counts"],
        ),
        rejection_spec(
            "page-count-zero",
            "sqlite_header",
            FixtureKind::Real,
            Mutation::Patch {
                offset: 28,
                bytes: vec![0, 0, 0, 0],
            },
            "declared page count zero with non-empty file",
            false,
            &["page_extent_and_counts"],
        ),
        rejection_spec(
            "page-count-overflow",
            "sqlite_header",
            FixtureKind::Real,
            Mutation::Patch {
                offset: 28,
                bytes: vec![0xff, 0xff, 0xff, 0xff],
            },
            "declared page extent far beyond EOF",
            false,
            &["page_extent_and_counts"],
        ),
        rejection_spec(
            "wrong-text-encoding",
            "sqlite_header",
            FixtureKind::Real,
            Mutation::Patch {
                offset: 56,
                bytes: vec![0, 0, 0, 2],
            },
            "UTF-16 encoding instead of frozen UTF-8 profile",
            false,
            &["sqlite_identity_profile"],
        ),
        rejection_spec(
            "wrong-user-version",
            "sqlite_header",
            FixtureKind::Real,
            Mutation::Patch {
                offset: 60,
                bytes: vec![0, 0, 0, 0],
            },
            "wrong GeoPackage user_version",
            false,
            &["sqlite_identity_profile"],
        ),
        rejection_spec(
            "wrong-application-id",
            "sqlite_header",
            FixtureKind::Real,
            Mutation::Patch {
                offset: 68,
                bytes: vec![0, 0, 0, 0],
            },
            "wrong GeoPackage application_id",
            false,
            &["sqlite_identity_profile"],
        ),
        rejection_spec(
            "freelist-header-anomaly",
            "sqlite_integrity",
            FixtureKind::Real,
            Mutation::Patch {
                offset: 32,
                bytes: vec![0, 0, 0, 1, 0, 0, 0, 1],
            },
            "freelist trunk/count contradict the valid database",
            false,
            &["freelist_and_integrity"],
        ),
        rejection_spec(
            "corrupt-schema-page",
            "sqlite_integrity",
            FixtureKind::Real,
            Mutation::Flip {
                offset: 100,
                mask: 0xff,
            },
            "bit-flipped root schema B-tree page type",
            false,
            &["bit_flip_and_corrupt_pages", "freelist_and_integrity"],
        ),
        rejection_spec(
            "corrupt-second-page",
            "sqlite_integrity",
            FixtureKind::Real,
            Mutation::Flip {
                offset: 4096,
                mask: 0xff,
            },
            "bit-flipped second SQLite page header",
            false,
            &["bit_flip_and_corrupt_pages", "freelist_and_integrity"],
        ),
        rejection_spec(
            "oversized-package",
            "resource_limit",
            FixtureKind::Real,
            Mutation::OversizedFile,
            "package extended to 64 MiB plus one byte",
            false,
            &["package_and_blob_resource_limits"],
        ),
        rejection_spec(
            "missing-required-catalog",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql("DROP TABLE gpkg_extensions;"),
            "required gpkg_extensions table removed",
            false,
            &["catalogue_schema_and_extensions"],
        ),
        rejection_spec(
            "malformed-catalog-schema",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql("ALTER TABLE gpkg_contents RENAME TO malformed_contents;"),
            "required gpkg_contents table renamed",
            false,
            &["catalogue_schema_and_extensions"],
        ),
        rejection_spec(
            "unknown-content-row",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql(
                "CREATE TABLE unknown_content(id INTEGER PRIMARY KEY);\
                 INSERT INTO gpkg_contents(table_name,data_type,identifier,description,last_change,srs_id) \
                 VALUES('unknown_content','features','unknown','fault','2026-08-24T00:00:00.000Z',4326);",
            ),
            "unknown content table and catalogue row added",
            false,
            &["catalogue_schema_and_extensions"],
        ),
        rejection_spec(
            "unknown-extension-row",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql(
                "INSERT INTO gpkg_extensions(table_name,column_name,extension_name,definition,scope) \
                 VALUES('context','geom','evil_extension','https://invalid.example/evil','read-write');",
            ),
            "unregistered extension row added",
            false,
            &["catalogue_schema_and_extensions"],
        ),
        rejection_spec(
            "wrong-rtree-extension",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql(
                "UPDATE gpkg_extensions SET extension_name='evil', definition='https://invalid.example/evil', scope='read-write';",
            ),
            "registered R-tree extension identity changed",
            false,
            &["catalogue_schema_and_extensions"],
        ),
        rejection_spec(
            "catalog-table-mismatch",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql("UPDATE gpkg_contents SET table_name='missing_context';"),
            "catalogue points at a missing feature table",
            false,
            &["catalogue_schema_and_extensions", "identifier_injection"],
        ),
        rejection_spec(
            "invalid-srs",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql("UPDATE gpkg_contents SET srs_id=3857;"),
            "content catalogue declares unsupported SRS",
            false,
            &["unsupported_crs"],
        ),
        rejection_spec(
            "missing-geometry-column",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql("UPDATE gpkg_geometry_columns SET column_name='missing_geom';"),
            "geometry catalogue names a missing column",
            false,
            &["catalogue_schema_and_extensions"],
        ),
        rejection_spec(
            "foreign-key-orphan",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql("DELETE FROM gpkg_spatial_ref_sys WHERE srs_id=4326;"),
            "required referenced SRS row removed with mutation-time foreign keys off",
            false,
            &["foreign_key_check", "unsupported_crs"],
        ),
        rejection_spec(
            "stale-rtree-row",
            "rtree",
            FixtureKind::Real,
            Mutation::Sql(
                "DELETE FROM rtree_context_geom WHERE id=(SELECT min(id) FROM rtree_context_geom);",
            ),
            "one required R-tree row removed",
            false,
            &["rtree_consistency"],
        ),
        rejection_spec(
            "inconsistent-rtree-bounds",
            "rtree",
            FixtureKind::Real,
            Mutation::Sql(
                "UPDATE rtree_context_geom SET minx=minx+1, maxx=maxx+1 \
                 WHERE id=(SELECT min(id) FROM rtree_context_geom);",
            ),
            "one R-tree envelope shifted away from its geometry",
            false,
            &["rtree_consistency", "extent_mismatch"],
        ),
        rejection_spec(
            "duplicate-logical-identity",
            "properties",
            FixtureKind::Real,
            Mutation::Sql(
                "UPDATE context SET feature_id=(SELECT feature_id FROM context ORDER BY fid LIMIT 1) \
                 WHERE fid=(SELECT fid FROM context ORDER BY fid LIMIT 1 OFFSET 1);",
            ),
            "second feature duplicates the first logical ID",
            false,
            &["duplicate_identity_and_properties"],
        ),
        rejection_spec(
            "invalid-utf8-property",
            "properties",
            FixtureKind::Real,
            Mutation::Sql(
                "UPDATE context SET attributes_json=x'FF' WHERE fid=(SELECT min(fid) FROM context);",
            ),
            "property text stored as an invalid UTF-8 BLOB",
            false,
            &["invalid_utf8_and_properties"],
        ),
        rejection_spec(
            "malformed-json-property",
            "properties",
            FixtureKind::Real,
            Mutation::Sql(
                "UPDATE context SET attributes_json='{' WHERE fid=(SELECT min(fid) FROM context);",
            ),
            "property text is valid UTF-8 but invalid JSON",
            false,
            &["invalid_utf8_and_properties"],
        ),
        rejection_spec(
            "invalid-zoom-storage-type",
            "properties",
            FixtureKind::Synthetic,
            Mutation::Sql(
                "UPDATE context SET zoom_level='six' WHERE fid=(SELECT min(fid) FROM context);",
            ),
            "zoom column uses an unexpected storage class",
            false,
            &["duplicate_identity_and_properties"],
        ),
        rejection_spec(
            "display-class-out-of-range",
            "properties",
            FixtureKind::Real,
            Mutation::Sql(
                "UPDATE context SET display_class=999 WHERE fid=(SELECT min(fid) FROM context);",
            ),
            "display class cannot convert to the bounded logical type",
            false,
            &["duplicate_identity_and_properties"],
        ),
        rejection_spec(
            "malicious-view",
            "schema_expression",
            FixtureKind::Real,
            Mutation::Sql("CREATE VIEW malicious_view AS SELECT random() AS value;"),
            "unregistered view with executable expression",
            false,
            &["malicious_schema_expressions"],
        ),
        rejection_spec(
            "malicious-trigger",
            "schema_expression",
            FixtureKind::Real,
            Mutation::Sql(
                "CREATE TRIGGER malicious_trigger AFTER UPDATE ON context BEGIN SELECT random(); END;",
            ),
            "unregistered trigger with executable expression",
            false,
            &["malicious_schema_expressions"],
        ),
        rejection_spec(
            "malicious-check-expression",
            "schema_expression",
            FixtureKind::Real,
            Mutation::Sql(
                "ALTER TABLE context ADD COLUMN check_probe INTEGER CHECK(random() <> 0);",
            ),
            "context DDL gains an unregistered CHECK expression",
            false,
            &["malicious_schema_expressions"],
        ),
        rejection_spec(
            "malicious-default-expression",
            "schema_expression",
            FixtureKind::Real,
            Mutation::Sql(
                "ALTER TABLE context ADD COLUMN default_probe TEXT NOT NULL DEFAULT 'probe';",
            ),
            "context DDL gains an unregistered DEFAULT expression",
            false,
            &["malicious_schema_expressions"],
        ),
        rejection_spec(
            "malicious-generated-expression",
            "schema_expression",
            FixtureKind::Real,
            Mutation::Sql(
                "ALTER TABLE context ADD COLUMN generated_probe INTEGER GENERATED ALWAYS AS (length(feature_id)) VIRTUAL;",
            ),
            "context DDL gains an unregistered generated expression",
            false,
            &["malicious_schema_expressions"],
        ),
        rejection_spec(
            "writable-schema-payload",
            "schema_expression",
            FixtureKind::Real,
            Mutation::Sql(
                "PRAGMA writable_schema=ON; \
                 UPDATE sqlite_schema SET sql='CREATE TABLE context(evil)' WHERE type='table' AND name='context';",
            ),
            "sqlite_schema contains a writable-schema payload",
            false,
            &["malicious_schema_expressions", "writable_schema"],
        ),
        rejection_spec(
            "unexpected-virtual-table",
            "schema_expression",
            FixtureKind::Real,
            Mutation::Sql(
                "CREATE VIRTUAL TABLE unexpected_rtree USING rtree(id,minx,maxx,miny,maxy);",
            ),
            "unregistered virtual table added",
            false,
            &["unexpected_virtual_tables"],
        ),
        rejection_spec(
            "identifier-injection",
            "catalogue",
            FixtureKind::Real,
            Mutation::Sql(
                "UPDATE gpkg_contents SET table_name='context\"; DROP TABLE context; --';",
            ),
            "catalogue identifier contains SQL injection syntax",
            false,
            &["identifier_injection"],
        ),
    ];

    let geometry_cases: [GeometryCase; 26] = [
        (
            "gpb-wrong-magic",
            "wrong GeoPackageBinary magic",
            mutate_geometry(0, b"XP"),
            false,
            &["gpb_header_flags_srs_envelope"],
        ),
        (
            "gpb-wrong-version",
            "unsupported GeoPackageBinary version",
            mutate_geometry(2, &[1]),
            false,
            &["gpb_header_flags_srs_envelope"],
        ),
        (
            "gpb-reserved-flags",
            "reserved GeoPackageBinary flag set",
            mutate_geometry(3, &[0x81]),
            false,
            &["gpb_header_flags_srs_envelope"],
        ),
        (
            "gpb-extended-flag",
            "extended GeoPackageBinary flag set",
            mutate_geometry(3, &[0x21]),
            false,
            &["gpb_header_flags_srs_envelope"],
        ),
        (
            "gpb-empty-flag",
            "unsupported empty-geometry flag set",
            mutate_geometry(3, &[0x11]),
            false,
            &["gpb_header_flags_srs_envelope"],
        ),
        (
            "gpb-wrong-srs",
            "GeoPackageBinary declares EPSG:3857",
            gpb_with_srs(3857, wkb_point(0.0, 0.0)),
            false,
            &["gpb_header_flags_srs_envelope", "unsupported_crs"],
        ),
        (
            "gpb-invalid-envelope-indicator",
            "invalid GeoPackageBinary envelope indicator",
            gpb_with_flags(1 | (5 << 1), wkb_point(0.0, 0.0)),
            false,
            &["gpb_header_flags_srs_envelope"],
        ),
        (
            "gpb-truncated-envelope",
            "declared XY envelope is truncated",
            gpb_with_flags(3, Vec::new()),
            false,
            &["gpb_header_flags_srs_envelope"],
        ),
        (
            "gpb-nan-envelope",
            "XY envelope contains NaN",
            gpb_xy_envelope([f64::NAN, 0.0, 0.0, 0.0], wkb_point(0.0, 0.0)),
            false,
            &["gpb_header_flags_srs_envelope", "nonfinite_coordinates"],
        ),
        (
            "gpb-unordered-envelope",
            "XY envelope min/max are reversed",
            gpb_xy_envelope([1.0, 0.0, 0.0, 1.0], wkb_point(0.0, 0.0)),
            false,
            &["gpb_header_flags_srs_envelope"],
        ),
        (
            "gpb-envelope-mismatch",
            "XY envelope differs from exact WKB bounds",
            gpb_xy_envelope([-1.0, 1.0, -1.0, 1.0], wkb_point(0.0, 0.0)),
            false,
            &["gpb_header_flags_srs_envelope", "extent_mismatch"],
        ),
        (
            "wkb-invalid-byte-order",
            "invalid WKB byte-order marker",
            gpb(vec![2, 1, 0, 0, 0]),
            false,
            &["wkb_structure_and_types"],
        ),
        (
            "wkb-unsupported-type",
            "unsupported WKB geometry type",
            gpb(wkb_header(99)),
            false,
            &["wkb_structure_and_types"],
        ),
        (
            "wkb-element-count-bomb",
            "LineString declares u32::MAX coordinate count",
            gpb(wkb_count_geometry(2, u32::MAX)),
            true,
            &[
                "wkb_counts_and_allocation",
                "package_and_blob_resource_limits",
            ],
        ),
        (
            "wkb-count-to-blob-mismatch",
            "LineString declares two missing coordinates",
            gpb(wkb_count_geometry(2, 2)),
            false,
            &["wkb_counts_and_allocation"],
        ),
        (
            "wkb-nan-coordinate",
            "point X coordinate is NaN",
            gpb(wkb_point(f64::NAN, 0.0)),
            false,
            &["nonfinite_coordinates"],
        ),
        (
            "wkb-infinite-coordinate",
            "point Y coordinate is infinite",
            gpb(wkb_point(0.0, f64::INFINITY)),
            false,
            &["nonfinite_coordinates"],
        ),
        (
            "wkb-out-of-range-coordinate",
            "point longitude is outside EPSG:4326",
            gpb(wkb_point(181.0, 0.0)),
            false,
            &["nonfinite_coordinates", "unsupported_crs"],
        ),
        (
            "wkb-polygon-zero-rings",
            "polygon declares zero rings",
            gpb(wkb_count_geometry(3, 0)),
            false,
            &["wkb_ring_topology"],
        ),
        (
            "wkb-ring-count-bomb",
            "polygon declares u32::MAX rings",
            gpb(wkb_count_geometry(3, u32::MAX)),
            true,
            &[
                "wkb_counts_and_allocation",
                "wkb_ring_topology",
                "package_and_blob_resource_limits",
            ],
        ),
        (
            "wkb-ring-too-short",
            "polygon ring declares fewer than four points",
            gpb(wkb_polygon(&[(0.0, 0.0), (1.0, 0.0), (0.0, 0.0)])),
            false,
            &["wkb_ring_topology"],
        ),
        (
            "wkb-unclosed-ring",
            "polygon ring is not exactly closed",
            gpb(wkb_polygon(&[
                (0.0, 0.0),
                (1.0, 0.0),
                (1.0, 1.0),
                (0.0, 1.0),
            ])),
            false,
            &["wkb_ring_topology"],
        ),
        (
            "wkb-empty-collection",
            "geometry collection declares zero members",
            gpb(wkb_count_geometry(7, 0)),
            false,
            &["wkb_counts_and_allocation"],
        ),
        (
            "wkb-collection-count-bomb",
            "geometry collection declares u32::MAX members",
            gpb(wkb_count_geometry(7, u32::MAX)),
            true,
            &[
                "wkb_counts_and_allocation",
                "package_and_blob_resource_limits",
            ],
        ),
        (
            "wkb-member-type-mismatch",
            "MultiPoint contains a LineString member",
            gpb(wkb_multipoint_with_line()),
            false,
            &["wkb_structure_and_types"],
        ),
        (
            "wkb-nesting-depth",
            "nested geometry collections exceed depth 16",
            gpb(wkb_nested_collections(18)),
            false,
            &["wkb_counts_and_allocation"],
        ),
    ];
    for (id, description, blob, dangerous, coverage) in geometry_cases {
        specs.push(rejection_spec(
            id,
            "geometry",
            FixtureKind::Real,
            Mutation::Geometry(blob),
            description,
            dangerous,
            coverage,
        ));
    }
    specs.extend([
        rejection_spec(
            "wkb-trailing-bytes",
            "geometry",
            FixtureKind::Real,
            Mutation::Geometry({
                let mut blob = gpb(wkb_point(0.0, 0.0));
                blob.push(0);
                blob
            }),
            "valid WKB point followed by trailing bytes",
            false,
            &["wkb_structure_and_types"],
        ),
        rejection_spec(
            "oversized-geometry-blob",
            "resource_limit",
            FixtureKind::Real,
            Mutation::Geometry(vec![0; MAX_ITEM_BYTES + 1]),
            "geometry BLOB exceeds 4 MiB by one byte",
            false,
            &["package_and_blob_resource_limits"],
        ),
    ]);

    for action in SqlitePolicyAction::ALL {
        specs.push(FaultSpec {
            id: format!("policy-{}", action.as_str().replace('_', "-")),
            family: "sqlite_policy",
            fixture: FixtureKind::Real,
            mutation: Mutation::Copy,
            description: "dynamic prohibited SQLite operation on an admitted archive",
            action: ProbeAction::Policy(action),
            expected: ExpectedOutcome::PolicyBlocked,
            dangerous: false,
            setup: Setup::None,
            coverage: vec![match action {
                SqlitePolicyAction::QueryOnlyWrite => "query_only_writes",
                SqlitePolicyAction::Attach => "attach_limit",
                SqlitePolicyAction::WritableSchema => "writable_schema",
                SqlitePolicyAction::JournalWal => "journal_wal_sidecars",
                SqlitePolicyAction::LoadExtension => "dynamic_extension_loading",
            }],
        });
    }
    specs.push(FaultSpec {
        id: "locked-busy-database".to_owned(),
        family: "sqlite_policy",
        fixture: FixtureKind::Real,
        mutation: Mutation::Copy,
        description: "another connection holds an exclusive rollback-journal lock",
        action: ProbeAction::OpenDecode,
        expected: ExpectedOutcome::Rejected,
        dangerous: false,
        setup: Setup::ExclusiveLock,
        coverage: vec!["locked_and_busy"],
    });
    for checkpoint in OpenCheckpoint::ALL {
        specs.push(FaultSpec {
            id: format!("cancel-{}", checkpoint.as_str().replace('_', "-")),
            family: "cancellation",
            fixture: FixtureKind::Real,
            mutation: Mutation::Copy,
            description: "injected cancellation at one bounded archive-open checkpoint",
            action: ProbeAction::Cancel(checkpoint),
            expected: ExpectedOutcome::Cancelled,
            dangerous: false,
            setup: Setup::None,
            coverage: vec!["cancellation_checkpoints"],
        });
    }
    specs.extend([
        FaultSpec {
            id: "path-traversal-member".to_owned(),
            family: "path",
            fixture: FixtureKind::Real,
            mutation: Mutation::Copy,
            description: "parent-directory component in a package member path",
            action: ProbeAction::PathTraversal,
            expected: ExpectedOutcome::PathRejected,
            dangerous: false,
            setup: Setup::None,
            coverage: vec!["path_traversal"],
        },
        FaultSpec {
            id: "replacement-while-open".to_owned(),
            family: "replacement",
            fixture: FixtureKind::Real,
            mutation: Mutation::Copy,
            description: "path atomically replaced with invalid bytes after archive admission",
            action: ProbeAction::Replacement,
            expected: ExpectedOutcome::StableOrRejected,
            dangerous: false,
            setup: Setup::Replacement,
            coverage: vec!["replacement_while_open"],
        },
    ]);
    specs
}

fn gpb(body: Vec<u8>) -> Vec<u8> {
    gpb_with_srs(4326, body)
}

fn gpb_with_srs(srs: i32, body: Vec<u8>) -> Vec<u8> {
    let mut bytes = vec![b'G', b'P', 0, 1];
    bytes.extend_from_slice(&srs.to_le_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

fn gpb_with_flags(flags: u8, body: Vec<u8>) -> Vec<u8> {
    let mut bytes = vec![b'G', b'P', 0, flags];
    bytes.extend_from_slice(&4326_i32.to_le_bytes());
    bytes.extend_from_slice(&body);
    bytes
}

fn gpb_xy_envelope(envelope: [f64; 4], body: Vec<u8>) -> Vec<u8> {
    let mut bytes = vec![b'G', b'P', 0, 3];
    bytes.extend_from_slice(&4326_i32.to_le_bytes());
    for value in envelope {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&body);
    bytes
}

fn mutate_geometry(offset: usize, patch: &[u8]) -> Vec<u8> {
    let mut blob = gpb(wkb_point(0.0, 0.0));
    let end = offset.saturating_add(patch.len());
    if let Some(range) = blob.get_mut(offset..end) {
        range.copy_from_slice(patch);
    }
    blob
}

fn wkb_header(kind: u32) -> Vec<u8> {
    let mut bytes = vec![1];
    bytes.extend_from_slice(&kind.to_le_bytes());
    bytes
}

fn wkb_point(x: f64, y: f64) -> Vec<u8> {
    let mut bytes = wkb_header(1);
    bytes.extend_from_slice(&x.to_le_bytes());
    bytes.extend_from_slice(&y.to_le_bytes());
    bytes
}

fn wkb_count_geometry(kind: u32, count: u32) -> Vec<u8> {
    let mut bytes = wkb_header(kind);
    bytes.extend_from_slice(&count.to_le_bytes());
    bytes
}

fn wkb_polygon(points: &[(f64, f64)]) -> Vec<u8> {
    let mut bytes = wkb_header(3);
    bytes.extend_from_slice(&1_u32.to_le_bytes());
    bytes.extend_from_slice(
        &u32::try_from(points.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    for (x, y) in points {
        bytes.extend_from_slice(&x.to_le_bytes());
        bytes.extend_from_slice(&y.to_le_bytes());
    }
    bytes
}

fn wkb_multipoint_with_line() -> Vec<u8> {
    let mut bytes = wkb_header(4);
    bytes.extend_from_slice(&1_u32.to_le_bytes());
    bytes.extend_from_slice(&wkb_count_geometry(2, 2));
    bytes
}

fn wkb_nested_collections(depth: usize) -> Vec<u8> {
    let mut body = wkb_point(0.0, 0.0);
    for _ in 0..depth {
        let mut parent = wkb_header(7);
        parent.extend_from_slice(&1_u32.to_le_bytes());
        parent.extend_from_slice(&body);
        body = parent;
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_ids_are_unique_and_cover_dangerous_counts() {
        let specs = fault_specs();
        let mut ids = BTreeSet::new();
        assert!(specs.iter().all(|spec| ids.insert(spec.id.clone())));
        assert!(specs.iter().filter(|spec| spec.dangerous).count() >= 2);
        assert!(specs.len() >= 70);
    }

    #[test]
    fn path_join_rejects_parent_root_and_prefix_components() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        write_new(&directory.path().join("context.gpkg"), b"fixture")?;
        assert!(safe_member_path(directory.path(), Path::new("context.gpkg")).is_ok());
        assert!(safe_member_path(directory.path(), Path::new("../outside.gpkg")).is_err());
        assert!(safe_member_path(directory.path(), Path::new("/outside.gpkg")).is_err());
        Ok(())
    }

    #[test]
    fn allocation_bombs_are_rejected_by_bounded_geometry_preflight() {
        for blob in [
            gpb(wkb_count_geometry(2, u32::MAX)),
            gpb(wkb_count_geometry(7, u32::MAX)),
        ] {
            assert!(crate::geopackage_stack::preflight_gpkg_geometry(&blob).is_err());
        }
    }

    #[test]
    fn cancellation_names_round_trip() -> anyhow::Result<()> {
        for checkpoint in OpenCheckpoint::ALL {
            assert_eq!(OpenCheckpoint::parse(checkpoint.as_str())?, checkpoint);
        }
        Ok(())
    }
}
