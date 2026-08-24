//! Frozen GeoPackage packaging and timing evaluator for EXP-0006.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::model::{LogicalFeature, Query, QueryReceipt, intersects};
use crate::preflight::sha256;

const PROBE_SCHEMA: &str = "eew.gis3.timing-probe/1";
#[cfg(feature = "timing-harness")]
const REPORT_SCHEMA: &str = "eew.gis3.geopackage-packaging-timing-report/1";
const CLOCK_SOURCE: &str = "std::time::Instant (QueryPerformanceCounter on Windows)";
const READY_TIMEOUT: Duration = Duration::from_secs(5);

/// Representation executed by a fresh child.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Representation {
    /// Existing admitted quantized-JSON package.
    Baseline,
    /// Registered GeoPackage candidate.
    Geopackage,
}

impl Representation {
    /// Stable CLI/report identity.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Geopackage => "geopackage",
        }
    }
}

impl FromStr for Representation {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "baseline" => Ok(Self::Baseline),
            "geopackage" => Ok(Self::Geopackage),
            _ => anyhow::bail!("unknown timing representation {value}"),
        }
    }
}

/// Registered fixture identity.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FixtureKind {
    /// Exact Natural Earth-derived current package.
    Real,
    /// Registered project-authored 340-tile stress fixture.
    Synthetic,
}

impl FixtureKind {
    /// Stable CLI/report identity.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Real => "real",
            Self::Synthetic => "synthetic",
        }
    }
}

impl FromStr for FixtureKind {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "real" => Ok(Self::Real),
            "synthetic" => Ok(Self::Synthetic),
            _ => anyhow::bail!("unknown timing fixture {value}"),
        }
    }
}

/// Work performed by one fresh child.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeMode {
    /// Start the exact candidate executable without opening any package.
    NoPackage,
    /// Open and admit the package only.
    OpenOnly,
    /// Open, then make the first registered viewport ready.
    FirstViewport,
    /// Execute one complete 256-query sequence.
    Sequence,
}

impl ProbeMode {
    /// Stable CLI/report identity.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoPackage => "no_package",
            Self::OpenOnly => "open_only",
            Self::FirstViewport => "first_viewport",
            Self::Sequence => "sequence",
        }
    }
}

impl FromStr for ProbeMode {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "no_package" => Ok(Self::NoPackage),
            "open_only" => Ok(Self::OpenOnly),
            "first_viewport" => Ok(Self::FirstViewport),
            "sequence" => Ok(Self::Sequence),
            _ => anyhow::bail!("unknown timing probe mode {value}"),
        }
    }
}

/// Frozen order for a complete registered query sequence.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryOrder {
    /// Query indices 0 through 255.
    Forward,
    /// Query indices 255 through 0.
    Reverse,
    /// Forward order rotated left by 97 positions.
    RotateLeft97,
}

impl QueryOrder {
    /// Frozen outer order.
    pub const ALL: [Self; 3] = [Self::Forward, Self::Reverse, Self::RotateLeft97];

    /// Stable CLI/report identity.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Forward => "forward",
            Self::Reverse => "reverse",
            Self::RotateLeft97 => "rotate_left_97",
        }
    }
}

impl FromStr for QueryOrder {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "forward" => Ok(Self::Forward),
            "reverse" => Ok(Self::Reverse),
            "rotate_left_97" => Ok(Self::RotateLeft97),
            _ => anyhow::bail!("unknown timing query order {value}"),
        }
    }
}

/// Exact request passed by the hidden probe binary.
#[derive(Clone, Debug)]
pub struct ProbeRequest {
    /// Baseline or GeoPackage.
    pub representation: Representation,
    /// Real or synthetic fixture.
    pub fixture: FixtureKind,
    /// Bounded work mode.
    pub mode: ProbeMode,
    /// Package path, absent only for `no_package`.
    pub package: Option<PathBuf>,
    /// Baseline manifest path.
    pub manifest: Option<PathBuf>,
    /// Baseline style path.
    pub style: Option<PathBuf>,
    /// Sequence order.
    pub order: Option<QueryOrder>,
    /// Sequence repetition, zero through 19.
    pub repetition: Option<u8>,
    /// New typed-receipt path.
    pub receipt: PathBuf,
    /// Optional ready marker written after the receipt is durable.
    pub ready: Option<PathBuf>,
    /// Optional parent acknowledgement used to hold the process for sampling.
    pub continue_file: Option<PathBuf>,
}

/// One exact query timing and semantic/count receipt.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryObservation {
    /// Position in this execution order.
    pub execution_position: u16,
    /// Frozen canonical query index.
    pub query_index: u16,
    /// Web Mercator zoom.
    pub zoom: u8,
    /// Width/height in thousandths of one tile.
    pub viewport_millitiles: u16,
    /// Whether the registered constructor clamped the viewport.
    pub clamped: bool,
    /// `within_tile` for 0.75/1.0 widths, otherwise `cross_tile`.
    pub extent_slice: String,
    /// Raw/repeated lookup-only duration where available.
    pub lookup_only_microseconds: Option<u64>,
    /// Candidate's fused lookup/upstream geometry-decode duration.
    pub upstream_lookup_and_geometry_decode_microseconds: u64,
    /// Upstream-to-logical conversion duration.
    pub logical_decode_microseconds: u64,
    /// Limit, identity, ordering, and receipt duration.
    pub canonicalization_microseconds: u64,
    /// Complete bounded viewport duration used by the performance gate.
    pub total_viewport_microseconds: u64,
    /// No GeoPackage compression is present in this registered role.
    pub decompression_microseconds: u64,
    /// R-tree or baseline-scan candidates.
    pub lookup_candidates: Option<u64>,
    /// Rows returned by the upstream path before logical filtering.
    pub upstream_features: u64,
    /// Canonical returned feature count.
    pub returned_features: u64,
    /// Canonical returned coordinate tuples.
    pub returned_points: u64,
    /// Conservative lookup candidates rejected by exact geometry tests.
    pub cull_rejected_features: Option<u64>,
    /// Geometry BLOB bytes declared for raw lookup candidates.
    pub candidate_geometry_blob_bytes: Option<u64>,
    /// Returned logical feature counts by layer.
    pub layer_counts: BTreeMap<String, u64>,
    /// Canonical value-free semantic hash.
    pub semantic_sha256: String,
}

/// Actual one-entry cache behavior for a complete sequence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheReceipt {
    /// Exact capacity.
    pub capacity: u8,
    /// Exact-key hits.
    pub hits: u64,
    /// Misses.
    pub misses: u64,
    /// Prior-entry replacements.
    pub replacements: u64,
}

/// Typed child result consumed only after a clean process exit.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimingProbeReceipt {
    /// Evidence schema.
    pub schema_version: String,
    /// Executed representation.
    pub representation: Representation,
    /// Executed fixture.
    pub fixture: FixtureKind,
    /// Executed work mode.
    pub mode: ProbeMode,
    /// Query order for a sequence.
    pub order: Option<QueryOrder>,
    /// Repetition for a sequence.
    pub repetition: Option<u8>,
    /// Monotonic clock identity.
    pub clock_source: String,
    /// Exact opened package hash, absent for `no_package`.
    pub package_sha256: Option<String>,
    /// Child-local open duration.
    pub open_microseconds: Option<u64>,
    /// Child-local open plus first viewport duration.
    pub first_viewport_ready_microseconds: Option<u64>,
    /// Child-local complete sequence duration.
    pub sequence_microseconds: Option<u64>,
    /// Complete per-query observations.
    pub queries: Vec<QueryObservation>,
    /// Hash of receipts sorted back into canonical query-index order.
    pub canonical_query_receipts_sha256: Option<String>,
    /// One-entry cache behavior.
    pub cache: Option<CacheReceipt>,
    /// Stage-boundary limitation disclosed rather than inferred.
    pub stage_boundary: String,
}

enum OpenedRepresentation {
    Baseline(Vec<LogicalFeature>),
    #[cfg(feature = "geopackage-candidate")]
    Geopackage(Box<crate::geopackage_stack::GeopackageArchive>),
}

/// Executes one fresh child and writes its receipt before the ready marker.
pub fn run_probe(request: ProbeRequest) -> anyhow::Result<()> {
    validate_probe_request(&request)?;
    let operation_start = Instant::now();
    let mut package_sha256 = None;
    let mut open_microseconds = None;
    let mut first_viewport_ready_microseconds = None;
    let mut sequence_microseconds = None;
    let mut observations = Vec::new();
    let mut canonical_query_receipts_sha256 = None;
    let mut cache = None;

    if request.mode != ProbeMode::NoPackage {
        let open_start = Instant::now();
        let opened = open_representation(&request)?;
        open_microseconds = Some(micros(open_start.elapsed()));
        package_sha256 = Some(opened.package_sha256(&request)?);
        match request.mode {
            ProbeMode::NoPackage => {
                anyhow::bail!("no-package probe entered the package-open branch")
            }
            ProbeMode::OpenOnly => {}
            ProbeMode::FirstViewport => {
                let query = crate::fixture::registered_queries()?
                    .first()
                    .copied()
                    .ok_or_else(|| anyhow::anyhow!("registered query sequence is empty"))?;
                let (_, observation) = opened.query(query, 0, false)?;
                observations.push(observation);
                first_viewport_ready_microseconds = Some(micros(operation_start.elapsed()));
            }
            ProbeMode::Sequence => {
                let order = request
                    .order
                    .ok_or_else(|| anyhow::anyhow!("sequence probe has no order"))?;
                let sequence_start = Instant::now();
                let ordered = ordered_queries(order)?;
                let mut canonical: Vec<Option<QueryReceipt>> = vec![None; ordered.len()];
                let mut last_query: Option<Query> = None;
                let mut last_receipt: Option<QueryReceipt> = None;
                let mut hits = 0_u64;
                let mut misses = 0_u64;
                let mut replacements = 0_u64;
                for (position, query) in ordered.into_iter().enumerate() {
                    let (receipt, observation) = if last_query == Some(query) {
                        hits = hits.saturating_add(1);
                        let receipt = last_receipt
                            .clone()
                            .ok_or_else(|| anyhow::anyhow!("one-entry cache lost its receipt"))?;
                        let observation = cache_hit_observation(query, position, &receipt)?;
                        (receipt, observation)
                    } else {
                        misses = misses.saturating_add(1);
                        if last_query.is_some() {
                            replacements = replacements.saturating_add(1);
                        }
                        opened.query(query, position, true)?
                    };
                    let slot = canonical.get_mut(usize::from(query.index)).ok_or_else(|| {
                        anyhow::anyhow!("query index exceeds canonical receipt set")
                    })?;
                    if slot.replace(receipt.clone()).is_some() {
                        anyhow::bail!("sequence repeated canonical query index {}", query.index)
                    }
                    last_query = Some(query);
                    last_receipt = Some(receipt);
                    observations.push(observation);
                }
                let canonical: Vec<QueryReceipt> = canonical
                    .into_iter()
                    .enumerate()
                    .map(|(index, value)| {
                        value.ok_or_else(|| anyhow::anyhow!("sequence omitted query index {index}"))
                    })
                    .collect::<Result<_, _>>()?;
                canonical_query_receipts_sha256 = Some(sha256(&serde_json::to_vec(&canonical)?));
                sequence_microseconds = Some(micros(sequence_start.elapsed()));
                cache = Some(CacheReceipt {
                    capacity: 1,
                    hits,
                    misses,
                    replacements,
                });
            }
        }
    }

    let receipt = TimingProbeReceipt {
        schema_version: PROBE_SCHEMA.to_owned(),
        representation: request.representation,
        fixture: request.fixture,
        mode: request.mode,
        order: request.order,
        repetition: request.repetition,
        clock_source: CLOCK_SOURCE.to_owned(),
        package_sha256,
        open_microseconds,
        first_viewport_ready_microseconds,
        sequence_microseconds,
        queries: observations,
        canonical_query_receipts_sha256,
        cache,
        stage_boundary: match request.representation {
            Representation::Baseline => {
                "baseline scan-selection is lookup-only; package geometry is decoded during open"
                    .to_owned()
            }
            Representation::Geopackage => {
                "geopackage Layer::features_in eagerly fuses R-tree lookup and GPB/WKB decode; lookup_only is a repeated SQL probe after the bounded total stopped"
                    .to_owned()
            }
        },
    };
    write_new(&request.receipt, &serde_json::to_vec(&receipt)?)?;
    if let Some(ready) = &request.ready {
        write_new(ready, b"ready")?;
    }
    if let Some(continue_file) = &request.continue_file {
        let deadline = Instant::now() + READY_TIMEOUT;
        while !continue_file.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if !continue_file.exists() {
            anyhow::bail!("timing parent did not acknowledge the ready receipt")
        }
    }
    Ok(())
}

fn validate_probe_request(request: &ProbeRequest) -> anyhow::Result<()> {
    if request.receipt.exists() {
        anyhow::bail!(
            "probe receipt already exists: {}",
            request.receipt.display()
        )
    }
    if request.ready.as_ref().is_some_and(|path| path.exists())
        || request
            .continue_file
            .as_ref()
            .is_some_and(|path| path.exists())
    {
        anyhow::bail!("probe coordination path already exists")
    }
    match request.mode {
        ProbeMode::NoPackage => {
            if request.package.is_some()
                || request.manifest.is_some()
                || request.style.is_some()
                || request.order.is_some()
                || request.repetition.is_some()
            {
                anyhow::bail!("no-package probe received package or sequence arguments")
            }
        }
        ProbeMode::OpenOnly | ProbeMode::FirstViewport => {
            if request.package.is_none() || request.order.is_some() || request.repetition.is_some()
            {
                anyhow::bail!("cold probe has incomplete or unexpected arguments")
            }
        }
        ProbeMode::Sequence => {
            if request.package.is_none()
                || request.order.is_none()
                || request.repetition.is_none_or(|value| value >= 20)
            {
                anyhow::bail!("sequence probe has incomplete or out-of-range arguments")
            }
        }
    }
    if request.representation == Representation::Baseline
        && request.mode != ProbeMode::NoPackage
        && (request.manifest.is_none() || request.style.is_none())
    {
        anyhow::bail!("baseline probe requires package, manifest, and style")
    }
    if request.representation == Representation::Geopackage
        && (request.manifest.is_some() || request.style.is_some())
    {
        anyhow::bail!("GeoPackage probe received baseline sidecars")
    }
    Ok(())
}

fn open_representation(request: &ProbeRequest) -> anyhow::Result<OpenedRepresentation> {
    let package = request
        .package
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("probe has no package path"))?;
    match request.representation {
        Representation::Baseline => {
            let bundle = crate::baseline::load_files(
                package,
                request
                    .manifest
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("baseline has no manifest"))?,
                request
                    .style
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("baseline has no style"))?,
            )?;
            Ok(OpenedRepresentation::Baseline(bundle.features))
        }
        Representation::Geopackage => open_geopackage(package),
    }
}

#[cfg(feature = "geopackage-candidate")]
fn open_geopackage(path: &Path) -> anyhow::Result<OpenedRepresentation> {
    Ok(OpenedRepresentation::Geopackage(Box::new(
        crate::geopackage_stack::GeopackageArchive::open(path)?,
    )))
}

#[cfg(not(feature = "geopackage-candidate"))]
fn open_geopackage(_path: &Path) -> anyhow::Result<OpenedRepresentation> {
    anyhow::bail!("GeoPackage probe requires the geopackage-candidate feature")
}

impl OpenedRepresentation {
    fn package_sha256(&self, request: &ProbeRequest) -> anyhow::Result<String> {
        match self {
            Self::Baseline(_) => {
                Ok(sha256(&fs::read(request.package.as_deref().ok_or_else(
                    || anyhow::anyhow!("baseline package path disappeared"),
                )?)?))
            }
            #[cfg(feature = "geopackage-candidate")]
            Self::Geopackage(archive) => Ok(archive.receipt().package_sha256.clone()),
        }
    }

    fn query(
        &self,
        query: Query,
        execution_position: usize,
        include_lookup_only: bool,
    ) -> anyhow::Result<(QueryReceipt, QueryObservation)> {
        #[cfg(not(feature = "geopackage-candidate"))]
        let _ = include_lookup_only;
        match self {
            Self::Baseline(features) => baseline_query(features, query, execution_position),
            #[cfg(feature = "geopackage-candidate")]
            Self::Geopackage(archive) => {
                let profile = archive.query_profiled(query, include_lookup_only)?;
                let observation = QueryObservation {
                    execution_position: u16::try_from(execution_position)?,
                    query_index: query.index,
                    zoom: query.zoom,
                    viewport_millitiles: viewport_millitiles(query.index)?,
                    clamped: query.clamped,
                    extent_slice: extent_slice(query.index)?.to_owned(),
                    lookup_only_microseconds: profile.lookup_only_microseconds,
                    upstream_lookup_and_geometry_decode_microseconds: profile
                        .upstream_lookup_and_geometry_decode_microseconds,
                    logical_decode_microseconds: profile.logical_decode_microseconds,
                    canonicalization_microseconds: profile.canonicalization_microseconds,
                    total_viewport_microseconds: profile.total_viewport_microseconds,
                    decompression_microseconds: 0,
                    lookup_candidates: profile.lookup_candidates,
                    upstream_features: profile.upstream_features,
                    returned_features: u64::try_from(profile.receipt.feature_ids.len())?,
                    returned_points: profile.receipt.points,
                    cull_rejected_features: profile.cull_rejected_features,
                    candidate_geometry_blob_bytes: profile.candidate_geometry_blob_bytes,
                    layer_counts: profile.layer_counts,
                    semantic_sha256: profile.receipt.semantic_sha256.clone(),
                };
                Ok((profile.receipt, observation))
            }
        }
    }
}

fn baseline_query(
    features: &[LogicalFeature],
    query: Query,
    execution_position: usize,
) -> anyhow::Result<(QueryReceipt, QueryObservation)> {
    let total_start = Instant::now();
    let lookup_start = Instant::now();
    let selected: Vec<LogicalFeature> = features
        .iter()
        .filter(|feature| feature.zoom.is_none_or(|zoom| zoom == query.zoom))
        .filter(|feature| {
            feature
                .envelope()
                .is_some_and(|bounds| intersects(bounds, query.rect()))
        })
        .cloned()
        .collect();
    let lookup_microseconds = micros(lookup_start.elapsed());
    let canonical_start = Instant::now();
    let receipt = QueryReceipt::from_features(query, &selected)?;
    let canonicalization_microseconds = micros(canonical_start.elapsed());
    let total_viewport_microseconds = micros(total_start.elapsed());
    let mut layer_counts = BTreeMap::new();
    for feature in &selected {
        let count = layer_counts.entry(feature.layer.clone()).or_insert(0_u64);
        *count = count
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("baseline layer count overflow"))?;
    }
    let observation = QueryObservation {
        execution_position: u16::try_from(execution_position)?,
        query_index: query.index,
        zoom: query.zoom,
        viewport_millitiles: viewport_millitiles(query.index)?,
        clamped: query.clamped,
        extent_slice: extent_slice(query.index)?.to_owned(),
        lookup_only_microseconds: Some(lookup_microseconds),
        upstream_lookup_and_geometry_decode_microseconds: lookup_microseconds,
        logical_decode_microseconds: 0,
        canonicalization_microseconds,
        total_viewport_microseconds,
        decompression_microseconds: 0,
        lookup_candidates: Some(u64::try_from(selected.len())?),
        upstream_features: u64::try_from(selected.len())?,
        returned_features: u64::try_from(selected.len())?,
        returned_points: receipt.points,
        cull_rejected_features: Some(0),
        candidate_geometry_blob_bytes: None,
        layer_counts,
        semantic_sha256: receipt.semantic_sha256.clone(),
    };
    Ok((receipt, observation))
}

fn cache_hit_observation(
    query: Query,
    execution_position: usize,
    receipt: &QueryReceipt,
) -> anyhow::Result<QueryObservation> {
    Ok(QueryObservation {
        execution_position: u16::try_from(execution_position)?,
        query_index: query.index,
        zoom: query.zoom,
        viewport_millitiles: viewport_millitiles(query.index)?,
        clamped: query.clamped,
        extent_slice: extent_slice(query.index)?.to_owned(),
        lookup_only_microseconds: Some(0),
        upstream_lookup_and_geometry_decode_microseconds: 0,
        logical_decode_microseconds: 0,
        canonicalization_microseconds: 0,
        total_viewport_microseconds: 0,
        decompression_microseconds: 0,
        lookup_candidates: None,
        upstream_features: 0,
        returned_features: u64::try_from(receipt.feature_ids.len())?,
        returned_points: receipt.points,
        cull_rejected_features: None,
        candidate_geometry_blob_bytes: None,
        layer_counts: BTreeMap::new(),
        semantic_sha256: receipt.semantic_sha256.clone(),
    })
}

fn ordered_queries(order: QueryOrder) -> anyhow::Result<Vec<Query>> {
    let mut queries = crate::fixture::registered_queries()?;
    match order {
        QueryOrder::Forward => {}
        QueryOrder::Reverse => queries.reverse(),
        QueryOrder::RotateLeft97 => queries.rotate_left(97),
    }
    Ok(queries)
}

fn viewport_millitiles(query_index: u16) -> anyhow::Result<u16> {
    let within_zoom = usize::from(query_index) % 64;
    [750_u16, 1_000, 1_500, 2_000]
        .get(within_zoom / 16)
        .copied()
        .ok_or_else(|| anyhow::anyhow!("query index has no registered viewport width"))
}

fn extent_slice(query_index: u16) -> anyhow::Result<&'static str> {
    Ok(if viewport_millitiles(query_index)? <= 1_000 {
        "within_tile"
    } else {
        "cross_tile"
    })
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

fn write_new(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

/// Runs the parent packaging/timing evaluator when its explicit feature is enabled.
pub fn run_evaluation(input: &Path, work: &Path, output: &Path) -> anyhow::Result<()> {
    run_parent(input, work, output)
}

#[cfg(feature = "timing-harness")]
fn run_parent(input: &Path, work: &Path, output: &Path) -> anyhow::Result<()> {
    parent::run(input, work, output)
}

#[cfg(not(feature = "timing-harness"))]
fn run_parent(_input: &Path, _work: &Path, _output: &Path) -> anyhow::Result<()> {
    anyhow::bail!("timing evaluator requires the explicit timing-harness feature")
}

#[cfg(feature = "timing-harness")]
mod parent {
    use super::*;
    use std::collections::{BTreeSet, VecDeque};
    use std::process::Command as StdCommand;

    use processkit::{Command, ProcessGroup, ProcessGroupOptions};

    const TARGET: &str = "x86_64-pc-windows-msvc";
    const COLD_RUNS: u8 = 31;
    const SEQUENCE_REPETITIONS: u8 = 20;
    const MEMORY_CAP_BYTES: u64 = 256 * 1024 * 1024;
    const WORKING_SET_INCREASE_LIMIT_BYTES: u64 = 128 * 1024 * 1024;
    const COLD_FIRST_LIMIT_US: u64 = 250_000;
    const STEADY_P95_LIMIT_US: u64 = 4_000;
    const STEADY_MAX_LIMIT_US: u64 = 8_000;
    const SAMPLE_PERIOD: Duration = Duration::from_millis(1);
    const COLD_TIMEOUT: Duration = Duration::from_secs(2);
    const SEQUENCE_TIMEOUT: Duration = Duration::from_secs(20);
    const BUILD_TIMEOUT: Duration = Duration::from_secs(600);

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct InputArtifactReceipt {
        representation: Representation,
        fixture: FixtureKind,
        file: String,
        bytes: u64,
        sha256: String,
        source_id: String,
        source_inventory_sha256: String,
        style_id: String,
        style_definition_sha256: String,
        license_expression: String,
        attribution: String,
    }

    #[derive(Clone, Debug)]
    struct InputPaths {
        baseline_real: PathBuf,
        baseline_real_manifest: PathBuf,
        baseline_real_style: PathBuf,
        baseline_synthetic: PathBuf,
        baseline_synthetic_manifest: PathBuf,
        baseline_synthetic_style: PathBuf,
        geopackage_real: PathBuf,
        geopackage_synthetic: PathBuf,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct BuildRunReceipt {
        elapsed_microseconds: u64,
        peak_primary_working_set_bytes: Option<u64>,
        peak_job_committed_bytes: Option<u64>,
        io_read_bytes: Option<u64>,
        io_write_bytes: Option<u64>,
        samples: usize,
        stdout_bytes: u64,
        stdout_sha256: String,
        stderr_bytes: u64,
        stderr_sha256: String,
        exit_code: Option<i32>,
        timed_out: bool,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ProbeBuildReceipt {
        features: Vec<String>,
        target: String,
        release_profile: bool,
        locked: bool,
        offline: bool,
        clean_build: BuildRunReceipt,
        incremental_build: Option<BuildRunReceipt>,
        executable_bytes: u64,
        executable_sha256: String,
    }

    #[derive(Clone, Debug)]
    struct BuiltProbe {
        executable: PathBuf,
        receipt: ProbeBuildReceipt,
        stdout_log: PathBuf,
        stderr_log: PathBuf,
    }

    #[derive(Clone, Debug, Deserialize)]
    struct CargoMetadata {
        packages: Vec<MetadataPackage>,
        resolve: MetadataResolve,
    }

    #[derive(Clone, Debug, Deserialize)]
    struct MetadataPackage {
        id: String,
        name: String,
        version: String,
        license: Option<String>,
        license_file: Option<String>,
        checksum: Option<String>,
        source: Option<String>,
        manifest_path: String,
    }

    #[derive(Clone, Debug, Deserialize)]
    struct MetadataResolve {
        root: Option<String>,
        nodes: Vec<MetadataNode>,
    }

    #[derive(Clone, Debug, Deserialize)]
    struct MetadataNode {
        id: String,
        deps: Vec<MetadataDependency>,
    }

    #[derive(Clone, Debug, Deserialize)]
    struct MetadataDependency {
        pkg: String,
        dep_kinds: Vec<MetadataDependencyKind>,
    }

    #[derive(Clone, Debug, Deserialize)]
    struct MetadataDependencyKind {
        kind: Option<String>,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LicensePackageReceipt {
        name: String,
        version: String,
        source: String,
        relationship: String,
        dependency_kinds: Vec<String>,
        license_expression: Option<String>,
        license_file: Option<String>,
        license_file_sha256: Option<String>,
        cargo_checksum: Option<String>,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct CargoGraphReceipt {
        features: Vec<String>,
        metadata_sha256: String,
        release_package_count: u64,
        direct_package_count: u64,
        transitive_package_count: u64,
        packages: Vec<LicensePackageReceipt>,
        all_packages_have_declared_license_or_file: bool,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct CargoDenyReceipt {
        command: String,
        version: String,
        excluded_inactive_optional_roots: Vec<String>,
        stdout_sha256: String,
        stderr_sha256: String,
        exit_code: Option<i32>,
        verdict: String,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct NativeCompilerReceipt {
        amalgamation_required: bool,
        source_file: String,
        source_bytes: u64,
        source_sha256: String,
        compiler_observed_in_clean_build: bool,
        compiler_path_identity: Option<String>,
        compiler_executable_sha256: Option<String>,
        compiler_probe_exit_code: Option<i32>,
        compiler_probe_identity_lines: Vec<String>,
        compiler_identity_lines: Vec<String>,
        clean_build_log_sha256: String,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DllResolutionReceipt {
        dll: String,
        resolution: String,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PePackagingReceipt {
        file: String,
        bytes: u64,
        sha256: String,
        format: String,
        machine: u16,
        imported_dlls: Vec<String>,
        delay_imported_dlls: Vec<String>,
        resolutions: Vec<DllResolutionReceipt>,
        dynamically_imports_sqlite: bool,
        all_imports_resolve_to_windows: bool,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PackagingReceipt {
        baseline_build: ProbeBuildReceipt,
        candidate_build: ProbeBuildReceipt,
        release_binary_delta_bytes: i64,
        baseline_graph: CargoGraphReceipt,
        candidate_graph: CargoGraphReceipt,
        candidate_delta_packages: Vec<String>,
        cargo_deny: CargoDenyReceipt,
        baseline_pe: PePackagingReceipt,
        candidate_pe: PePackagingReceipt,
        native_compiler: NativeCompilerReceipt,
        standalone_lock_sha256: String,
        candidate_installed_bytes_including_two_packages: u64,
        gate_verdict: String,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct HostReceipt {
        windows: serde_json::Value,
        active_power_scheme: String,
        rustc_verbose: String,
        cargo_version: String,
        background_load_control: String,
        clock_source: String,
        os_page_cache_flushed: bool,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ProcessReceipt {
        case_id: String,
        run_index: Option<u8>,
        launch_to_ready_microseconds: u64,
        process_elapsed_microseconds: u64,
        exit_code: Option<i32>,
        timed_out: bool,
        peak_working_set_bytes: Option<u64>,
        peak_committed_bytes: Option<u64>,
        io_read_bytes: Option<u64>,
        io_write_bytes: Option<u64>,
        resource_samples: usize,
        no_unexpected_writes: bool,
        probe: TimingProbeReceipt,
        verdict: String,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Distribution {
        observations: u64,
        p50_nearest_rank_microseconds: u64,
        p95_nearest_rank_microseconds: u64,
        maximum_microseconds: u64,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EvaluationSummaries {
        launch_to_ready: BTreeMap<String, Distribution>,
        query_total: BTreeMap<String, Distribution>,
        query_stages: BTreeMap<String, Distribution>,
        candidate_protected_slices: BTreeMap<String, Distribution>,
        maximum_candidate_working_set_increase_bytes: u64,
        maximum_candidate_peak_working_set_bytes: u64,
        maximum_candidate_peak_committed_bytes: u64,
        candidate_process_io_read_bytes: u64,
        candidate_process_io_write_bytes: u64,
        query_observations: u64,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct GateReceipt {
        packaging_license: String,
        package_bytes: String,
        process_cold_first_viewport: String,
        steady_viewport: String,
        working_set_increase: String,
        process_containment: String,
        query_semantics: String,
        pmtiles_timing: String,
        application_240_frame: String,
        detailed_corpus_need: String,
        adoption: String,
    }

    #[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EvaluationReport {
        schema_version: String,
        experiment_schema: String,
        evidence_class: String,
        host: HostReceipt,
        input_inventory_sha256: String,
        input_artifacts: Vec<InputArtifactReceipt>,
        packaging: PackagingReceipt,
        execution_contract: BTreeMap<String, String>,
        cold_processes: Vec<ProcessReceipt>,
        sequence_processes: Vec<ProcessReceipt>,
        summaries: EvaluationSummaries,
        sentinel_metrics: BTreeMap<String, String>,
        gates: GateReceipt,
        gate_verdict: String,
        claim_limit: String,
    }

    #[derive(Clone, Debug)]
    struct ProbeSpec {
        case_id: String,
        run_index: Option<u8>,
        representation: Representation,
        fixture: FixtureKind,
        mode: ProbeMode,
        order: Option<QueryOrder>,
        repetition: Option<u8>,
        executable: PathBuf,
        package: Option<PathBuf>,
        manifest: Option<PathBuf>,
        style: Option<PathBuf>,
    }

    pub(super) fn run(input: &Path, work: &Path, output: &Path) -> anyhow::Result<()> {
        if !cfg!(target_os = "windows") || std::env::consts::ARCH != "x86_64" {
            anyhow::bail!("EXP-0006 timing is registered only for local x86_64 Windows")
        }
        if work.exists() {
            anyhow::bail!("timing work directory already exists: {}", work.display())
        }
        if output.exists() {
            anyhow::bail!("timing report already exists: {}", output.display())
        }
        let input = input.canonicalize()?;
        fs::create_dir(work)?;
        let work = work.canonicalize()?;
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| anyhow::anyhow!("standalone manifest has no repository root"))?
            .to_path_buf();
        let (paths, artifacts, input_inventory_sha256) = admit_inputs(&input)?;
        let runtime = timing_runtime()?;
        let (baseline_build, candidate_build) = runtime.block_on(async {
            let baseline = build_probe(&manifest, &work, "baseline", &[], false).await?;
            let candidate = build_probe(
                &manifest,
                &work,
                "geopackage",
                &["geopackage-candidate"],
                true,
            )
            .await?;
            Ok::<_, anyhow::Error>((baseline, candidate))
        })?;

        let baseline_graph = cargo_graph(&manifest, &[])?;
        let candidate_graph = cargo_graph(&manifest, &["geopackage-candidate"])?;
        let baseline_ids: BTreeSet<String> = baseline_graph
            .packages
            .iter()
            .map(|package| format!("{}@{}", package.name, package.version))
            .collect();
        let candidate_delta_packages: Vec<String> = candidate_graph
            .packages
            .iter()
            .map(|package| format!("{}@{}", package.name, package.version))
            .filter(|package| !baseline_ids.contains(package))
            .collect();
        let cargo_deny = run_cargo_deny(&repo, &manifest)?;
        let baseline_pe = pe_receipt(&baseline_build.executable)?;
        let candidate_pe = pe_receipt(&candidate_build.executable)?;
        let native_compiler = native_compiler_receipt(&candidate_graph, &candidate_build)?;
        let candidate_package_bytes: u64 = artifacts
            .iter()
            .filter(|artifact| artifact.representation == Representation::Geopackage)
            .map(|artifact| artifact.bytes)
            .sum();
        let packaging_pass = candidate_graph.all_packages_have_declared_license_or_file
            && cargo_deny.exit_code == Some(0)
            && !candidate_pe.dynamically_imports_sqlite
            && candidate_pe.all_imports_resolve_to_windows
            && candidate_pe.format == "PE32+"
            && candidate_pe.machine == 0x8664
            && native_compiler.compiler_observed_in_clean_build;
        let packaging = PackagingReceipt {
            release_binary_delta_bytes: i64::try_from(candidate_build.receipt.executable_bytes)?
                .saturating_sub(i64::try_from(baseline_build.receipt.executable_bytes)?),
            baseline_graph,
            candidate_graph,
            candidate_delta_packages,
            cargo_deny,
            baseline_pe,
            candidate_pe,
            native_compiler,
            standalone_lock_sha256: sha256(&fs::read(
                manifest
                    .parent()
                    .ok_or_else(|| anyhow::anyhow!("standalone manifest has no parent"))?
                    .join("Cargo.lock"),
            )?),
            candidate_installed_bytes_including_two_packages: candidate_build
                .receipt
                .executable_bytes
                .checked_add(candidate_package_bytes)
                .ok_or_else(|| anyhow::anyhow!("candidate installed-byte total overflow"))?,
            baseline_build: baseline_build.receipt.clone(),
            candidate_build: candidate_build.receipt.clone(),
            gate_verdict: if packaging_pass { "pass" } else { "fail" }.to_owned(),
        };

        if !packaging_pass {
            let report = partial_report(
                input_inventory_sha256,
                artifacts,
                packaging,
                "fail — packaging/license gate stopped timing",
            )?;
            write_new(output, &serde_json::to_vec(&report)?)?;
            anyhow::bail!("packaging/license gate failed; timing was not executed")
        }

        let expected_hashes = expected_query_hashes(&paths)?;
        let cold_specs = cold_specs(
            &paths,
            &baseline_build.executable,
            &candidate_build.executable,
        );
        let sequence_specs = sequence_specs(
            &paths,
            &baseline_build.executable,
            &candidate_build.executable,
        );
        let (cold_processes, sequence_processes) = runtime.block_on(async {
            let cold = execute_specs(&work, cold_specs, &expected_hashes).await?;
            let sequences = execute_specs(&work, sequence_specs, &expected_hashes).await?;
            Ok::<_, anyhow::Error>((cold, sequences))
        })?;
        let summaries = summarize(&cold_processes, &sequence_processes)?;
        let gates = gate_receipt(&artifacts, &cold_processes, &sequence_processes, &summaries)?;
        let standalone_pass = [
            gates.packaging_license.as_str(),
            gates.package_bytes.as_str(),
            gates.process_cold_first_viewport.as_str(),
            gates.steady_viewport.as_str(),
            gates.working_set_increase.as_str(),
            gates.process_containment.as_str(),
            gates.query_semantics.as_str(),
        ]
        .into_iter()
        .all(|verdict| verdict.starts_with("pass"));
        let gate_verdict = if standalone_pass {
            "pass — GeoPackage standalone packaging/license/resource/performance gates pass; application integration and detailed-corpus need remain absent"
        } else {
            "fail — one or more required standalone GeoPackage gates failed; retain the exact observations and apply the registered stop/continue rules"
        };
        let report = EvaluationReport {
            schema_version: REPORT_SCHEMA.to_owned(),
            experiment_schema: crate::EXPERIMENT_SCHEMA.to_owned(),
            evidence_class: "registered component/performance evidence on one maintainer Windows host"
                .to_owned(),
            host: host_receipt()?,
            input_inventory_sha256,
            input_artifacts: artifacts,
            packaging,
            execution_contract: execution_contract(),
            cold_processes,
            sequence_processes,
            summaries,
            sentinel_metrics: sentinel_metrics(),
            gates,
            gate_verdict: gate_verdict.to_owned(),
            claim_limit: "One-machine process-cold-with-warm-OS-page-cache and steady-query engineering evidence only; no physical disk-cold, cartographic-need, application-frame, scientific, warning-time, operational, supported-platform, independent-review, or adoption claim."
                .to_owned(),
        };
        write_new(output, &serde_json::to_vec(&report)?)?;
        if standalone_pass {
            Ok(())
        } else {
            anyhow::bail!("one or more standalone GeoPackage gates failed; report retained")
        }
    }

    fn partial_report(
        input_inventory_sha256: String,
        artifacts: Vec<InputArtifactReceipt>,
        packaging: PackagingReceipt,
        verdict: &str,
    ) -> anyhow::Result<EvaluationReport> {
        Ok(EvaluationReport {
            schema_version: REPORT_SCHEMA.to_owned(),
            experiment_schema: crate::EXPERIMENT_SCHEMA.to_owned(),
            evidence_class: "registered component/packaging evidence on one maintainer Windows host"
                .to_owned(),
            host: host_receipt()?,
            input_inventory_sha256,
            input_artifacts: artifacts,
            packaging,
            execution_contract: execution_contract(),
            cold_processes: Vec::new(),
            sequence_processes: Vec::new(),
            summaries: EvaluationSummaries {
                launch_to_ready: BTreeMap::new(),
                query_total: BTreeMap::new(),
                query_stages: BTreeMap::new(),
                candidate_protected_slices: BTreeMap::new(),
                maximum_candidate_working_set_increase_bytes: 0,
                maximum_candidate_peak_working_set_bytes: 0,
                maximum_candidate_peak_committed_bytes: 0,
                candidate_process_io_read_bytes: 0,
                candidate_process_io_write_bytes: 0,
                query_observations: 0,
            },
            sentinel_metrics: sentinel_metrics(),
            gates: GateReceipt {
                packaging_license: "fail".to_owned(),
                package_bytes: "not_executed_by_packaging_stop".to_owned(),
                process_cold_first_viewport: "not_executed_by_packaging_stop".to_owned(),
                steady_viewport: "not_executed_by_packaging_stop".to_owned(),
                working_set_increase: "not_executed_by_packaging_stop".to_owned(),
                process_containment: "not_executed_by_packaging_stop".to_owned(),
                query_semantics: "not_executed_by_packaging_stop".to_owned(),
                pmtiles_timing: "not_executed_by_registered_semantic_stop".to_owned(),
                application_240_frame: "not_executed_standalone_gate_did_not_pass".to_owned(),
                detailed_corpus_need: "insufficient_evidence".to_owned(),
                adoption: "prohibited".to_owned(),
            },
            gate_verdict: verdict.to_owned(),
            claim_limit: "Packaging evidence only; timing stopped and no adoption or scientific claim exists."
                .to_owned(),
        })
    }

    fn timing_runtime() -> anyhow::Result<tokio::runtime::Runtime> {
        Ok(tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?)
    }

    fn admit_inputs(
        input: &Path,
    ) -> anyhow::Result<(InputPaths, Vec<InputArtifactReceipt>, String)> {
        let inventory_path = input.join("package-inventory.json");
        let inventory_bytes = fs::read(&inventory_path)?;
        let inventory: crate::report::PackageInventory = serde_json::from_slice(&inventory_bytes)?;
        if inventory.schema_version != "eew.gis3.package-inventory/1"
            || !inventory.independent_builds_byte_identical
        {
            anyhow::bail!("input package inventory is not the frozen deterministic gate")
        }
        let paths = InputPaths {
            baseline_real: input.join("real-baseline.json"),
            baseline_real_manifest: input.join("real-baseline-manifest.json"),
            baseline_real_style: input.join("real-baseline-style.json"),
            baseline_synthetic: input.join("synthetic-baseline.json"),
            baseline_synthetic_manifest: input.join("synthetic-baseline-manifest.json"),
            baseline_synthetic_style: input.join("synthetic-baseline-style.json"),
            geopackage_real: input.join("real-context.gpkg"),
            geopackage_synthetic: input.join("synthetic-context.gpkg"),
        };
        for path in [
            &paths.baseline_real,
            &paths.baseline_real_manifest,
            &paths.baseline_real_style,
            &paths.baseline_synthetic,
            &paths.baseline_synthetic_manifest,
            &paths.baseline_synthetic_style,
            &paths.geopackage_real,
            &paths.geopackage_synthetic,
        ] {
            if !path.is_file() {
                anyhow::bail!("registered timing input is missing: {}", path.display())
            }
        }
        let mut artifacts = Vec::new();
        for (representation, fixture, expected_file, path) in [
            (
                Representation::Baseline,
                FixtureKind::Real,
                "real-baseline.json",
                &paths.baseline_real,
            ),
            (
                Representation::Baseline,
                FixtureKind::Synthetic,
                "synthetic-baseline.json",
                &paths.baseline_synthetic,
            ),
            (
                Representation::Geopackage,
                FixtureKind::Real,
                "real-context.gpkg",
                &paths.geopackage_real,
            ),
            (
                Representation::Geopackage,
                FixtureKind::Synthetic,
                "synthetic-context.gpkg",
                &paths.geopackage_synthetic,
            ),
        ] {
            let artifact = inventory
                .artifacts
                .iter()
                .find(|artifact| artifact.file == expected_file)
                .ok_or_else(|| anyhow::anyhow!("inventory omits {expected_file}"))?;
            let bytes = fs::read(path)?;
            if artifact.bytes != u64::try_from(bytes.len())? || artifact.sha256 != sha256(&bytes) {
                anyhow::bail!("timing input {expected_file} differs from committed inventory")
            }
            artifacts.push(InputArtifactReceipt {
                representation,
                fixture,
                file: artifact.file.clone(),
                bytes: artifact.bytes,
                sha256: artifact.sha256.clone(),
                source_id: artifact.source_id.clone(),
                source_inventory_sha256: artifact.source_inventory_sha256.clone(),
                style_id: artifact.style_id.clone(),
                style_definition_sha256: artifact.style_definition_sha256.clone(),
                license_expression: artifact.license_expression.clone(),
                attribution: artifact.attribution.clone(),
            });
        }
        Ok((paths, artifacts, sha256(&inventory_bytes)))
    }

    async fn build_probe(
        manifest: &Path,
        work: &Path,
        label: &str,
        features: &[&str],
        incremental: bool,
    ) -> anyhow::Result<BuiltProbe> {
        let target_dir = work.join(format!("{label}-target"));
        let stdout_log = work.join(format!("{label}-build.stdout"));
        let stderr_log = work.join(format!("{label}-build.stderr"));
        let clean_build =
            run_build(manifest, &target_dir, features, &stdout_log, &stderr_log).await?;
        let executable = target_dir
            .join(TARGET)
            .join("release")
            .join("eew-gis-timing-probe.exe");
        if !executable.is_file() {
            anyhow::bail!("candidate build did not produce {}", executable.display())
        }
        let executable_bytes = fs::read(&executable)?;
        let incremental_build = if incremental {
            Some(
                run_build(
                    manifest,
                    &target_dir,
                    features,
                    &work.join(format!("{label}-incremental.stdout")),
                    &work.join(format!("{label}-incremental.stderr")),
                )
                .await?,
            )
        } else {
            None
        };
        Ok(BuiltProbe {
            executable,
            receipt: ProbeBuildReceipt {
                features: features
                    .iter()
                    .map(|feature| (*feature).to_owned())
                    .collect(),
                target: TARGET.to_owned(),
                release_profile: true,
                locked: true,
                offline: true,
                clean_build,
                incremental_build,
                executable_bytes: u64::try_from(executable_bytes.len())?,
                executable_sha256: sha256(&executable_bytes),
            },
            stdout_log,
            stderr_log,
        })
    }

    async fn run_build(
        manifest: &Path,
        target_dir: &Path,
        features: &[&str],
        stdout: &Path,
        stderr: &Path,
    ) -> anyhow::Result<BuildRunReceipt> {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let mut command = Command::new(cargo)
            .arg("build")
            .arg("--release")
            .arg("-vv")
            .arg("--locked")
            .arg("--offline")
            .arg("--no-default-features")
            .arg("--bin")
            .arg("eew-gis-timing-probe")
            .arg("--target")
            .arg(TARGET)
            .arg("--manifest-path")
            .arg(manifest)
            .env("CARGO_TARGET_DIR", target_dir)
            .env("CC_ENABLE_DEBUG_OUTPUT", "1")
            .stdout_file_truncate(stdout)
            .stderr_file_truncate(stderr)
            .timeout(BUILD_TIMEOUT)
            .create_no_window();
        if !features.is_empty() {
            command = command.arg("--features").arg(features.join(","));
        }
        let group = ProcessGroup::with_options(ProcessGroupOptions::default())?;
        let process = group.start(&command).await?;
        let profile = process.profile(Duration::from_millis(10)).await?;
        let stats = group.stats()?;
        let stdout_bytes = fs::read(stdout)?;
        let stderr_bytes = fs::read(stderr)?;
        let receipt = BuildRunReceipt {
            elapsed_microseconds: micros(profile.duration),
            peak_primary_working_set_bytes: profile.peak_memory_bytes,
            peak_job_committed_bytes: stats.peak_memory_bytes,
            io_read_bytes: stats.io_read_bytes,
            io_write_bytes: stats.io_write_bytes,
            samples: profile.samples,
            stdout_bytes: u64::try_from(stdout_bytes.len())?,
            stdout_sha256: sha256(&stdout_bytes),
            stderr_bytes: u64::try_from(stderr_bytes.len())?,
            stderr_sha256: sha256(&stderr_bytes),
            exit_code: profile.code(),
            timed_out: profile.timed_out(),
        };
        if receipt.exit_code != Some(0) || receipt.timed_out {
            anyhow::bail!(
                "isolated release probe build failed; see {}",
                stderr.display()
            )
        }
        Ok(receipt)
    }

    fn cargo_graph(manifest: &Path, features: &[&str]) -> anyhow::Result<CargoGraphReceipt> {
        let mut command =
            StdCommand::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        command
            .arg("metadata")
            .arg("--locked")
            .arg("--offline")
            .arg("--no-default-features")
            .arg("--filter-platform")
            .arg(TARGET)
            .arg("--format-version")
            .arg("1")
            .arg("--manifest-path")
            .arg(manifest);
        if !features.is_empty() {
            command.arg("--features").arg(features.join(","));
        }
        let output = command.output()?;
        if !output.status.success() {
            anyhow::bail!(
                "cargo metadata failed: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        }
        let metadata: CargoMetadata = serde_json::from_slice(&output.stdout)?;
        graph_receipt(metadata, features, sha256(&output.stdout))
    }

    fn graph_receipt(
        metadata: CargoMetadata,
        features: &[&str],
        metadata_sha256: String,
    ) -> anyhow::Result<CargoGraphReceipt> {
        let root = metadata
            .resolve
            .root
            .clone()
            .ok_or_else(|| anyhow::anyhow!("cargo metadata resolve has no root"))?;
        let packages: BTreeMap<String, MetadataPackage> = metadata
            .packages
            .into_iter()
            .map(|package| (package.id.clone(), package))
            .collect();
        let nodes: BTreeMap<String, MetadataNode> = metadata
            .resolve
            .nodes
            .into_iter()
            .map(|node| (node.id.clone(), node))
            .collect();
        let mut queue = VecDeque::from([root.clone()]);
        let mut seen = BTreeSet::new();
        let mut relationships: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut kinds: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        relationships
            .entry(root.clone())
            .or_default()
            .insert("root".to_owned());
        while let Some(id) = queue.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let node = nodes
                .get(&id)
                .ok_or_else(|| anyhow::anyhow!("resolve node {id} has no metadata node"))?;
            for dependency in &node.deps {
                let active_kinds: BTreeSet<String> = dependency
                    .dep_kinds
                    .iter()
                    .filter_map(|kind| match kind.kind.as_deref() {
                        Some("dev") => None,
                        Some(value) => Some(value.to_owned()),
                        None => Some("normal".to_owned()),
                    })
                    .collect();
                if active_kinds.is_empty() {
                    continue;
                }
                kinds
                    .entry(dependency.pkg.clone())
                    .or_default()
                    .extend(active_kinds);
                relationships
                    .entry(dependency.pkg.clone())
                    .or_default()
                    .insert(if id == root { "direct" } else { "transitive" }.to_owned());
                queue.push_back(dependency.pkg.clone());
            }
        }
        let mut receipts = Vec::with_capacity(seen.len());
        for id in seen {
            let package = packages
                .get(&id)
                .ok_or_else(|| anyhow::anyhow!("resolved package {id} has no metadata"))?;
            let (license_file, license_file_sha256) = if let Some(value) = &package.license_file {
                let declared = PathBuf::from(value);
                let path = if declared.is_absolute() {
                    declared
                } else {
                    PathBuf::from(&package.manifest_path)
                        .parent()
                        .ok_or_else(|| anyhow::anyhow!("package manifest has no parent"))?
                        .join(declared)
                };
                let bytes = fs::read(&path)?;
                (
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned()),
                    Some(sha256(&bytes)),
                )
            } else {
                (None, None)
            };
            let relationship = relationships
                .get(&id)
                .map(|values| values.iter().cloned().collect::<Vec<_>>().join("+"))
                .unwrap_or_else(|| "root".to_owned());
            receipts.push(LicensePackageReceipt {
                name: package.name.clone(),
                version: package.version.clone(),
                source: package.source.clone().unwrap_or_else(|| "path".to_owned()),
                relationship,
                dependency_kinds: kinds
                    .get(&id)
                    .map(|values| values.iter().cloned().collect())
                    .unwrap_or_default(),
                license_expression: package.license.clone(),
                license_file,
                license_file_sha256,
                cargo_checksum: package.checksum.clone(),
            });
        }
        receipts.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.version.cmp(&right.version))
        });
        let direct_package_count = u64::try_from(
            receipts
                .iter()
                .filter(|package| package.relationship.contains("direct"))
                .count(),
        )?;
        let all_packages_have_declared_license_or_file = receipts
            .iter()
            .all(|package| package.license_expression.is_some() || package.license_file.is_some());
        let release_package_count = u64::try_from(receipts.len())?;
        Ok(CargoGraphReceipt {
            features: features
                .iter()
                .map(|feature| (*feature).to_owned())
                .collect(),
            metadata_sha256,
            release_package_count,
            direct_package_count,
            transitive_package_count: release_package_count
                .saturating_sub(direct_package_count)
                .saturating_sub(1),
            packages: receipts,
            all_packages_have_declared_license_or_file,
        })
    }

    fn run_cargo_deny(repo: &Path, manifest: &Path) -> anyhow::Result<CargoDenyReceipt> {
        let excluded = [
            "bytes",
            "mvt",
            "mvt-reader",
            "pmtiles",
            "processkit",
            "tokio",
        ];
        let mut command = StdCommand::new("cargo");
        command
            .arg("deny")
            .arg("--manifest-path")
            .arg(manifest)
            .arg("--config")
            .arg(repo.join("deny.toml"))
            .arg("--frozen")
            .arg("--no-default-features")
            .arg("--features")
            .arg("geopackage-candidate")
            .arg("--target")
            .arg(TARGET)
            .arg("--exclude-dev");
        for package in excluded {
            command.arg("--exclude").arg(package);
        }
        let output = command
            .arg("check")
            .arg("advisories")
            .arg("bans")
            .arg("licenses")
            .arg("sources")
            .current_dir(repo)
            .output()?;
        let version = command_text("cargo", &["deny", "--version"])?;
        Ok(CargoDenyReceipt {
            command: "cargo deny --frozen --no-default-features --features geopackage-candidate --target x86_64-pc-windows-msvc --exclude-dev --exclude bytes --exclude mvt --exclude mvt-reader --exclude pmtiles --exclude processkit --exclude tokio check advisories bans licenses sources"
                .to_owned(),
            version,
            excluded_inactive_optional_roots: excluded
                .into_iter()
                .map(str::to_owned)
                .collect(),
            stdout_sha256: sha256(&output.stdout),
            stderr_sha256: sha256(&output.stderr),
            exit_code: output.status.code(),
            verdict: if output.status.success() { "pass" } else { "fail" }.to_owned(),
        })
    }

    fn pe_receipt(path: &Path) -> anyhow::Result<PePackagingReceipt> {
        let bytes = fs::read(path)?;
        let parsed = crate::pe::parse(&bytes)?;
        let mut resolutions = Vec::new();
        let mut all_imports_resolve_to_windows = true;
        for dll in parsed
            .imported_dlls
            .iter()
            .chain(&parsed.delay_imported_dlls)
        {
            let resolution = resolve_windows_dll(dll);
            all_imports_resolve_to_windows &= resolution != "unresolved";
            resolutions.push(DllResolutionReceipt {
                dll: dll.clone(),
                resolution: resolution.to_owned(),
            });
        }
        let dynamically_imports_sqlite = parsed
            .imported_dlls
            .iter()
            .chain(&parsed.delay_imported_dlls)
            .any(|dll| dll.contains("sqlite"));
        Ok(PePackagingReceipt {
            file: path
                .file_name()
                .ok_or_else(|| anyhow::anyhow!("PE path has no filename"))?
                .to_string_lossy()
                .into_owned(),
            bytes: u64::try_from(bytes.len())?,
            sha256: sha256(&bytes),
            format: parsed.format.to_owned(),
            machine: parsed.machine,
            imported_dlls: parsed.imported_dlls,
            delay_imported_dlls: parsed.delay_imported_dlls,
            resolutions,
            dynamically_imports_sqlite,
            all_imports_resolve_to_windows,
        })
    }

    fn resolve_windows_dll(dll: &str) -> &'static str {
        if dll.starts_with("api-ms-win-") || dll.starts_with("ext-ms-win-") {
            return "windows_api_set";
        }
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        if PathBuf::from(root).join("System32").join(dll).is_file() {
            "windows_system32"
        } else {
            "unresolved"
        }
    }

    fn native_compiler_receipt(
        graph: &CargoGraphReceipt,
        build: &BuiltProbe,
    ) -> anyhow::Result<NativeCompilerReceipt> {
        let package = graph
            .packages
            .iter()
            .find(|package| package.name == "libsqlite3-sys" && package.version == "0.38.2")
            .ok_or_else(|| anyhow::anyhow!("candidate graph omits libsqlite3-sys 0.38.2"))?;
        let metadata = cargo_metadata_package("libsqlite3-sys", "0.38.2")?;
        let source = PathBuf::from(metadata.manifest_path)
            .parent()
            .ok_or_else(|| anyhow::anyhow!("libsqlite3-sys manifest has no parent"))?
            .join("sqlite3")
            .join("sqlite3.c");
        let source_bytes = fs::read(&source)?;
        let mut log = fs::read(&build.stdout_log)?;
        log.extend(fs::read(&build.stderr_log)?);
        let text = String::from_utf8_lossy(&log);
        let compiler_identity_lines: Vec<String> = text
            .lines()
            .filter(|line| {
                line.contains("C/C++ Optimizing Compiler Version")
                    || line.contains("cl.exe") && line.contains("running:")
            })
            .map(normalize_compiler_line)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let compiler_path = extract_compiler_path(&text);
        let (
            compiler_path_identity,
            compiler_executable_sha256,
            compiler_probe_exit_code,
            compiler_probe_identity_lines,
        ) = if let Some(path) = &compiler_path {
            let executable = fs::read(path)?;
            let output = StdCommand::new(path).output()?;
            let mut probe_text = String::from_utf8_lossy(&output.stdout).into_owned();
            probe_text.push_str(&String::from_utf8_lossy(&output.stderr));
            (
                Some(sanitized_compiler_path(path)),
                Some(sha256(&executable)),
                output.status.code(),
                probe_text
                    .lines()
                    .filter(|line| line.contains("Compiler Version"))
                    .map(|line| line.trim().to_owned())
                    .collect(),
            )
        } else {
            (None, None, None, Vec::new())
        };
        let compiler_observed_in_clean_build = text.contains("sqlite3.c")
            && compiler_path.is_some()
            && compiler_executable_sha256.is_some();
        let _ = package;
        Ok(NativeCompilerReceipt {
            amalgamation_required: true,
            source_file: "libsqlite3-sys-0.38.2/sqlite3/sqlite3.c".to_owned(),
            source_bytes: u64::try_from(source_bytes.len())?,
            source_sha256: sha256(&source_bytes),
            compiler_observed_in_clean_build,
            compiler_path_identity,
            compiler_executable_sha256,
            compiler_probe_exit_code,
            compiler_probe_identity_lines,
            compiler_identity_lines,
            clean_build_log_sha256: sha256(&log),
        })
    }

    fn cargo_metadata_package(name: &str, version: &str) -> anyhow::Result<MetadataPackage> {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let output = StdCommand::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .arg("metadata")
            .arg("--locked")
            .arg("--offline")
            .arg("--no-default-features")
            .arg("--features")
            .arg("geopackage-candidate")
            .arg("--filter-platform")
            .arg(TARGET)
            .arg("--format-version")
            .arg("1")
            .arg("--manifest-path")
            .arg(manifest)
            .output()?;
        if !output.status.success() {
            anyhow::bail!("cargo metadata failed while locating native source")
        }
        let metadata: CargoMetadata = serde_json::from_slice(&output.stdout)?;
        metadata
            .packages
            .into_iter()
            .find(|package| package.name == name && package.version == version)
            .ok_or_else(|| anyhow::anyhow!("metadata omits {name} {version}"))
    }

    fn normalize_compiler_line(line: &str) -> String {
        if line.contains("C/C++ Optimizing Compiler Version") {
            return line.trim().to_owned();
        }
        extract_compiler_path(line).map_or_else(
            || "cl.exe invocation observed".to_owned(),
            |path| format!("{} invocation observed", sanitized_compiler_path(&path)),
        )
    }

    fn extract_compiler_path(text: &str) -> Option<PathBuf> {
        text.lines().find_map(|line| {
            let lower = line.to_ascii_lowercase();
            let cl_end = lower.find("cl.exe").map(|index| index + 6)?;
            let before = &line[..cl_end];
            let quote = before.rfind('"')?;
            let path = PathBuf::from(&line[quote + 1..cl_end]);
            path.is_file().then_some(path)
        })
    }

    fn sanitized_compiler_path(path: &Path) -> String {
        let normalized = path.to_string_lossy().replace('\\', "/");
        let lower = normalized.to_ascii_lowercase();
        if let Some(start) = lower.find("microsoft visual studio") {
            normalized[start..].to_owned()
        } else {
            path.file_name().map_or_else(
                || "cl.exe".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
        }
    }

    fn expected_query_hashes(paths: &InputPaths) -> anyhow::Result<BTreeMap<FixtureKind, String>> {
        let real = crate::baseline::load_files(
            &paths.baseline_real,
            &paths.baseline_real_manifest,
            &paths.baseline_real_style,
        )?;
        let synthetic = crate::baseline::load_files(
            &paths.baseline_synthetic,
            &paths.baseline_synthetic_manifest,
            &paths.baseline_synthetic_style,
        )?;
        let queries = crate::fixture::registered_queries()?;
        let hash = |features: &[LogicalFeature]| -> anyhow::Result<String> {
            let receipts: Vec<QueryReceipt> = queries
                .iter()
                .copied()
                .map(|query| crate::baseline::query(features, query))
                .collect::<Result<_, _>>()?;
            Ok(sha256(&serde_json::to_vec(&receipts)?))
        };
        Ok(BTreeMap::from([
            (FixtureKind::Real, hash(&real.features)?),
            (FixtureKind::Synthetic, hash(&synthetic.features)?),
        ]))
    }

    fn cold_specs(paths: &InputPaths, baseline: &Path, candidate: &Path) -> Vec<ProbeSpec> {
        let mut specs = Vec::new();
        for run in 0..COLD_RUNS {
            let mut round = vec![ProbeSpec {
                case_id: format!("cold-{run:02}-candidate-no-package"),
                run_index: Some(run),
                representation: Representation::Geopackage,
                fixture: FixtureKind::Real,
                mode: ProbeMode::NoPackage,
                order: None,
                repetition: None,
                executable: candidate.to_path_buf(),
                package: None,
                manifest: None,
                style: None,
            }];
            for (representation, executable) in [
                (Representation::Baseline, baseline),
                (Representation::Geopackage, candidate),
            ] {
                for fixture in [FixtureKind::Real, FixtureKind::Synthetic] {
                    for mode in [ProbeMode::OpenOnly, ProbeMode::FirstViewport] {
                        let (package, manifest, style) =
                            target_paths(paths, representation, fixture);
                        round.push(ProbeSpec {
                            case_id: format!(
                                "cold-{run:02}-{}-{}-{}",
                                representation.as_str(),
                                fixture.as_str(),
                                mode.as_str()
                            ),
                            run_index: Some(run),
                            representation,
                            fixture,
                            mode,
                            order: None,
                            repetition: None,
                            executable: executable.to_path_buf(),
                            package: Some(package),
                            manifest,
                            style,
                        });
                    }
                }
            }
            let length = round.len();
            round.rotate_left(usize::from(run) % length);
            specs.extend(round);
        }
        specs
    }

    fn sequence_specs(paths: &InputPaths, baseline: &Path, candidate: &Path) -> Vec<ProbeSpec> {
        let mut specs = Vec::new();
        for repetition in 0..SEQUENCE_REPETITIONS {
            let mut orders = QueryOrder::ALL.to_vec();
            let order_count = orders.len();
            orders.rotate_left(usize::from(repetition) % order_count);
            for order in orders {
                let mut targets = vec![
                    (Representation::Baseline, FixtureKind::Real, baseline),
                    (Representation::Geopackage, FixtureKind::Real, candidate),
                    (Representation::Baseline, FixtureKind::Synthetic, baseline),
                    (
                        Representation::Geopackage,
                        FixtureKind::Synthetic,
                        candidate,
                    ),
                ];
                let target_len = targets.len();
                targets.rotate_left(
                    (usize::from(repetition)
                        + QueryOrder::ALL
                            .iter()
                            .position(|v| *v == order)
                            .unwrap_or(0))
                        % target_len,
                );
                for (representation, fixture, executable) in targets {
                    let (package, manifest, style) = target_paths(paths, representation, fixture);
                    specs.push(ProbeSpec {
                        case_id: format!(
                            "sequence-{repetition:02}-{}-{}-{}",
                            order.as_str(),
                            representation.as_str(),
                            fixture.as_str()
                        ),
                        run_index: None,
                        representation,
                        fixture,
                        mode: ProbeMode::Sequence,
                        order: Some(order),
                        repetition: Some(repetition),
                        executable: executable.to_path_buf(),
                        package: Some(package),
                        manifest,
                        style,
                    });
                }
            }
        }
        specs
    }

    fn target_paths(
        paths: &InputPaths,
        representation: Representation,
        fixture: FixtureKind,
    ) -> (PathBuf, Option<PathBuf>, Option<PathBuf>) {
        match (representation, fixture) {
            (Representation::Baseline, FixtureKind::Real) => (
                paths.baseline_real.clone(),
                Some(paths.baseline_real_manifest.clone()),
                Some(paths.baseline_real_style.clone()),
            ),
            (Representation::Baseline, FixtureKind::Synthetic) => (
                paths.baseline_synthetic.clone(),
                Some(paths.baseline_synthetic_manifest.clone()),
                Some(paths.baseline_synthetic_style.clone()),
            ),
            (Representation::Geopackage, FixtureKind::Real) => {
                (paths.geopackage_real.clone(), None, None)
            }
            (Representation::Geopackage, FixtureKind::Synthetic) => {
                (paths.geopackage_synthetic.clone(), None, None)
            }
        }
    }

    async fn execute_specs(
        work: &Path,
        specs: Vec<ProbeSpec>,
        expected_hashes: &BTreeMap<FixtureKind, String>,
    ) -> anyhow::Result<Vec<ProcessReceipt>> {
        let root = work.join("processes");
        if !root.exists() {
            fs::create_dir(&root)?;
        }
        let mut receipts = Vec::with_capacity(specs.len());
        for spec in specs {
            receipts.push(execute_probe(&root, spec, expected_hashes).await?);
        }
        Ok(receipts)
    }

    async fn execute_probe(
        root: &Path,
        spec: ProbeSpec,
        expected_hashes: &BTreeMap<FixtureKind, String>,
    ) -> anyhow::Result<ProcessReceipt> {
        let directory = root.join(&spec.case_id);
        fs::create_dir(&directory)?;
        let receipt_path = directory.join("receipt.json");
        let ready = directory.join("ready");
        let continue_file = directory.join("continue");
        let timeout = if spec.mode == ProbeMode::Sequence {
            SEQUENCE_TIMEOUT
        } else {
            COLD_TIMEOUT
        };
        let group = ProcessGroup::with_options(
            ProcessGroupOptions::default()
                .max_memory(MEMORY_CAP_BYTES)
                .max_processes(1),
        )?;
        let mut command = Command::new(&spec.executable)
            .arg("--representation")
            .arg(spec.representation.as_str())
            .arg("--fixture")
            .arg(spec.fixture.as_str())
            .arg("--mode")
            .arg(spec.mode.as_str())
            .arg("--receipt")
            .arg(&receipt_path)
            .arg("--ready")
            .arg(&ready)
            .arg("--continue-file")
            .arg(&continue_file)
            .timeout(timeout)
            .create_no_window();
        if let Some(package) = &spec.package {
            command = command.arg("--package").arg(package);
        }
        if let Some(manifest) = &spec.manifest {
            command = command.arg("--manifest").arg(manifest);
        }
        if let Some(style) = &spec.style {
            command = command.arg("--style").arg(style);
        }
        if let Some(order) = spec.order {
            command = command.arg("--order").arg(order.as_str());
        }
        if let Some(repetition) = spec.repetition {
            command = command.arg("--repetition").arg(repetition.to_string());
        }
        let launch = Instant::now();
        let process = group.start(&command).await?;
        let profile_future = process.profile(SAMPLE_PERIOD);
        let ready_future = coordinate_ready(&ready, &continue_file, launch, timeout);
        let (profile, launch_to_ready) = tokio::join!(profile_future, ready_future);
        let profile = profile?;
        let launch_to_ready_microseconds = launch_to_ready?;
        let stats = group.stats()?;
        let probe: TimingProbeReceipt = serde_json::from_slice(&fs::read(&receipt_path)?)?;
        validate_probe_receipt(&spec, &probe, expected_hashes)?;
        let expected_files = BTreeSet::from([
            "continue".to_owned(),
            "ready".to_owned(),
            "receipt.json".to_owned(),
        ]);
        let actual_files: BTreeSet<String> = fs::read_dir(&directory)?
            .map(|entry| entry.map(|value| value.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()?;
        let no_unexpected_writes = actual_files == expected_files;
        let memory_ok = profile
            .peak_memory_bytes
            .is_some_and(|bytes| bytes <= MEMORY_CAP_BYTES)
            && stats
                .peak_memory_bytes
                .is_some_and(|bytes| bytes <= MEMORY_CAP_BYTES);
        let passed = profile.code() == Some(0)
            && !profile.timed_out()
            && profile.samples > 0
            && memory_ok
            && no_unexpected_writes;
        Ok(ProcessReceipt {
            case_id: spec.case_id,
            run_index: spec.run_index,
            launch_to_ready_microseconds,
            process_elapsed_microseconds: micros(profile.duration),
            exit_code: profile.code(),
            timed_out: profile.timed_out(),
            peak_working_set_bytes: profile.peak_memory_bytes,
            peak_committed_bytes: stats.peak_memory_bytes,
            io_read_bytes: stats.io_read_bytes,
            io_write_bytes: stats.io_write_bytes,
            resource_samples: profile.samples,
            no_unexpected_writes,
            probe,
            verdict: if passed { "pass" } else { "fail" }.to_owned(),
        })
    }

    async fn coordinate_ready(
        ready: &Path,
        continue_file: &Path,
        launch: Instant,
        timeout: Duration,
    ) -> anyhow::Result<u64> {
        let deadline = Instant::now() + timeout;
        while !ready.exists() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        if !ready.exists() {
            anyhow::bail!("timing child did not publish its ready receipt")
        }
        let elapsed = micros(launch.elapsed());
        tokio::time::sleep(Duration::from_millis(5)).await;
        write_new(continue_file, b"continue")?;
        Ok(elapsed)
    }

    fn validate_probe_receipt(
        spec: &ProbeSpec,
        probe: &TimingProbeReceipt,
        expected_hashes: &BTreeMap<FixtureKind, String>,
    ) -> anyhow::Result<()> {
        if probe.schema_version != PROBE_SCHEMA
            || probe.representation != spec.representation
            || probe.fixture != spec.fixture
            || probe.mode != spec.mode
            || probe.order != spec.order
            || probe.repetition != spec.repetition
        {
            anyhow::bail!(
                "timing child receipt identity mismatch for {}",
                spec.case_id
            )
        }
        match spec.mode {
            ProbeMode::NoPackage => {
                if probe.package_sha256.is_some()
                    || probe.open_microseconds.is_some()
                    || !probe.queries.is_empty()
                {
                    anyhow::bail!("no-package receipt contains package work")
                }
            }
            ProbeMode::OpenOnly => {
                if probe.open_microseconds.is_none() || !probe.queries.is_empty() {
                    anyhow::bail!("open-only receipt is incomplete")
                }
            }
            ProbeMode::FirstViewport => {
                if probe.open_microseconds.is_none()
                    || probe.first_viewport_ready_microseconds.is_none()
                    || probe.queries.len() != 1
                    || probe.queries[0].query_index != 0
                {
                    anyhow::bail!("first-viewport receipt is incomplete")
                }
            }
            ProbeMode::Sequence => {
                let expected = expected_hashes
                    .get(&spec.fixture)
                    .ok_or_else(|| anyhow::anyhow!("fixture has no expected query hash"))?;
                if probe.sequence_microseconds.is_none()
                    || probe.queries.len() != 256
                    || probe.canonical_query_receipts_sha256.as_ref() != Some(expected)
                    || probe.cache
                        != Some(CacheReceipt {
                            capacity: 1,
                            hits: 0,
                            misses: 256,
                            replacements: 255,
                        })
                {
                    anyhow::bail!("sequence receipt failed semantics/cache invariants")
                }
            }
        }
        Ok(())
    }

    fn summarize(
        cold: &[ProcessReceipt],
        sequences: &[ProcessReceipt],
    ) -> anyhow::Result<EvaluationSummaries> {
        let mut launch_values: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        for process in cold {
            let key = format!(
                "{}/{}/{}",
                process.probe.representation.as_str(),
                process.probe.fixture.as_str(),
                process.probe.mode.as_str()
            );
            launch_values
                .entry(key)
                .or_default()
                .push(process.launch_to_ready_microseconds);
        }
        let mut total_values: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        let mut stage_values: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        let mut protected: BTreeMap<String, Vec<u64>> = BTreeMap::new();
        let mut query_observations = 0_u64;
        for process in sequences {
            let representation = process.probe.representation.as_str();
            let fixture = process.probe.fixture.as_str();
            let order = process
                .probe
                .order
                .ok_or_else(|| anyhow::anyhow!("sequence summary has no order"))?
                .as_str();
            for observation in &process.probe.queries {
                query_observations = query_observations.saturating_add(1);
                total_values
                    .entry(format!("{representation}/{fixture}"))
                    .or_default()
                    .push(observation.total_viewport_microseconds);
                for (stage, value) in [
                    (
                        "upstream_lookup_and_geometry_decode",
                        observation.upstream_lookup_and_geometry_decode_microseconds,
                    ),
                    ("logical_decode", observation.logical_decode_microseconds),
                    (
                        "canonicalization",
                        observation.canonicalization_microseconds,
                    ),
                    ("total", observation.total_viewport_microseconds),
                ] {
                    stage_values
                        .entry(format!("{representation}/{fixture}/{stage}"))
                        .or_default()
                        .push(value);
                }
                if let Some(value) = observation.lookup_only_microseconds {
                    stage_values
                        .entry(format!("{representation}/{fixture}/lookup_only_repeated"))
                        .or_default()
                        .push(value);
                }
                if process.probe.representation == Representation::Geopackage {
                    for key in [
                        format!("fixture/{fixture}"),
                        format!("order/{order}"),
                        format!("zoom/{}", observation.zoom),
                        format!("clamped/{}", observation.clamped),
                        format!("extent/{}", observation.extent_slice),
                        format!(
                            "position/{}",
                            position_slice(observation.execution_position)
                        ),
                    ] {
                        protected
                            .entry(key)
                            .or_default()
                            .push(observation.total_viewport_microseconds);
                    }
                }
            }
        }
        let no_package: BTreeMap<u8, u64> = cold
            .iter()
            .filter(|process| process.probe.mode == ProbeMode::NoPackage)
            .filter_map(|process| Some((process.run_index?, process.peak_working_set_bytes?)))
            .collect();
        let maximum_candidate_working_set_increase_bytes = cold
            .iter()
            .filter(|process| {
                process.probe.representation == Representation::Geopackage
                    && process.probe.mode != ProbeMode::NoPackage
            })
            .filter_map(|process| {
                let baseline = no_package.get(&process.run_index?)?;
                Some(process.peak_working_set_bytes?.saturating_sub(*baseline))
            })
            .max()
            .unwrap_or(0);
        let candidate_processes = cold
            .iter()
            .chain(sequences)
            .filter(|process| process.probe.representation == Representation::Geopackage);
        let candidate: Vec<&ProcessReceipt> = candidate_processes.collect();
        Ok(EvaluationSummaries {
            launch_to_ready: distributions(launch_values)?,
            query_total: distributions(total_values)?,
            query_stages: distributions(stage_values)?,
            candidate_protected_slices: distributions(protected)?,
            maximum_candidate_working_set_increase_bytes,
            maximum_candidate_peak_working_set_bytes: candidate
                .iter()
                .filter_map(|process| process.peak_working_set_bytes)
                .max()
                .unwrap_or(0),
            maximum_candidate_peak_committed_bytes: candidate
                .iter()
                .filter_map(|process| process.peak_committed_bytes)
                .max()
                .unwrap_or(0),
            candidate_process_io_read_bytes: candidate
                .iter()
                .filter_map(|process| process.io_read_bytes)
                .fold(0_u64, u64::saturating_add),
            candidate_process_io_write_bytes: candidate
                .iter()
                .filter_map(|process| process.io_write_bytes)
                .fold(0_u64, u64::saturating_add),
            query_observations,
        })
    }

    fn distributions(
        values: BTreeMap<String, Vec<u64>>,
    ) -> anyhow::Result<BTreeMap<String, Distribution>> {
        values
            .into_iter()
            .map(|(key, values)| Ok((key, distribution(values)?)))
            .collect()
    }

    fn distribution(mut values: Vec<u64>) -> anyhow::Result<Distribution> {
        if values.is_empty() {
            anyhow::bail!("cannot summarize an empty timing slice")
        }
        values.sort_unstable();
        let p50 = nearest_rank(&values, 50)?;
        let p95 = nearest_rank(&values, 95)?;
        let maximum = *values
            .last()
            .ok_or_else(|| anyhow::anyhow!("sorted timing slice became empty"))?;
        Ok(Distribution {
            observations: u64::try_from(values.len())?,
            p50_nearest_rank_microseconds: p50,
            p95_nearest_rank_microseconds: p95,
            maximum_microseconds: maximum,
        })
    }

    fn nearest_rank(values: &[u64], percentile: usize) -> anyhow::Result<u64> {
        let numerator = values
            .len()
            .checked_mul(percentile)
            .and_then(|value| value.checked_add(99))
            .ok_or_else(|| anyhow::anyhow!("nearest-rank index overflow"))?;
        let rank = numerator / 100;
        values
            .get(rank.saturating_sub(1))
            .copied()
            .ok_or_else(|| anyhow::anyhow!("nearest-rank index exceeds observations"))
    }

    fn position_slice(position: u16) -> &'static str {
        match position {
            0 => "first",
            127 | 128 => "middle",
            255 => "last",
            _ => "other",
        }
    }

    fn gate_receipt(
        artifacts: &[InputArtifactReceipt],
        cold: &[ProcessReceipt],
        sequences: &[ProcessReceipt],
        summaries: &EvaluationSummaries,
    ) -> anyhow::Result<GateReceipt> {
        let package_pass = artifacts.iter().all(|artifact| {
            artifact.bytes <= u64::try_from(crate::MAX_PACKAGE_BYTES).unwrap_or(u64::MAX)
        });
        let cold_candidate: Vec<&ProcessReceipt> = cold
            .iter()
            .filter(|process| {
                process.probe.representation == Representation::Geopackage
                    && process.probe.mode == ProbeMode::FirstViewport
            })
            .collect();
        if cold_candidate.len() != usize::from(COLD_RUNS) * 2 {
            anyhow::bail!("candidate cold first-viewport denominator is incomplete")
        }
        let cold_max = cold_candidate
            .iter()
            .map(|process| process.launch_to_ready_microseconds)
            .max()
            .ok_or_else(|| anyhow::anyhow!("candidate cold set is empty"))?;
        let candidate_total: Vec<u64> = sequences
            .iter()
            .filter(|process| process.probe.representation == Representation::Geopackage)
            .flat_map(|process| {
                process
                    .probe
                    .queries
                    .iter()
                    .map(|query| query.total_viewport_microseconds)
            })
            .collect();
        let steady = distribution(candidate_total)?;
        let processes_pass = cold
            .iter()
            .chain(sequences)
            .all(|process| process.verdict == "pass");
        let semantics_pass = sequences.iter().all(|process| {
            process.probe.canonical_query_receipts_sha256.is_some()
                && process.probe.cache
                    == Some(CacheReceipt {
                        capacity: 1,
                        hits: 0,
                        misses: 256,
                        replacements: 255,
                    })
        });
        Ok(GateReceipt {
            packaging_license: "pass".to_owned(),
            package_bytes: if package_pass { "pass" } else { "fail" }.to_owned(),
            process_cold_first_viewport: performance_verdict(
                cold_max,
                COLD_FIRST_LIMIT_US,
                "full admission preflight",
            ),
            steady_viewport: if steady.p95_nearest_rank_microseconds <= STEADY_P95_LIMIT_US
                && steady.maximum_microseconds <= STEADY_MAX_LIMIT_US
            {
                "pass".to_owned()
            } else if steady.p95_nearest_rank_microseconds
                <= STEADY_P95_LIMIT_US.saturating_mul(110) / 100
                && steady.maximum_microseconds <= STEADY_MAX_LIMIT_US.saturating_mul(110) / 100
            {
                "fail_within_10_percent_continue_allowance_requires_separate_registered_optimization"
                    .to_owned()
            } else {
                "fail_beyond_continue_allowance".to_owned()
            },
            working_set_increase: if summaries.maximum_candidate_working_set_increase_bytes
                <= WORKING_SET_INCREASE_LIMIT_BYTES
            {
                "pass".to_owned()
            } else {
                "fail".to_owned()
            },
            process_containment: if processes_pass { "pass" } else { "fail" }.to_owned(),
            query_semantics: if semantics_pass { "pass" } else { "fail" }.to_owned(),
            pmtiles_timing: "not_executed_by_registered_semantic_stop".to_owned(),
            application_240_frame: if [
                package_pass,
                cold_max <= COLD_FIRST_LIMIT_US,
                steady.p95_nearest_rank_microseconds <= STEADY_P95_LIMIT_US,
                steady.maximum_microseconds <= STEADY_MAX_LIMIT_US,
                summaries.maximum_candidate_working_set_increase_bytes
                    <= WORKING_SET_INCREASE_LIMIT_BYTES,
                processes_pass,
                semantics_pass,
            ]
            .into_iter()
            .all(|value| value)
            {
                "pending_now_unblocked_by_standalone_pass".to_owned()
            } else {
                "not_executed_standalone_gate_did_not_pass".to_owned()
            },
            detailed_corpus_need: "insufficient_evidence".to_owned(),
            adoption: "prohibited".to_owned(),
        })
    }

    fn performance_verdict(observed: u64, limit: u64, bottleneck: &str) -> String {
        if observed <= limit {
            "pass".to_owned()
        } else if observed <= limit.saturating_mul(110) / 100 {
            format!(
                "fail_within_10_percent_continue_allowance_requires_separate_registered_optimization:{bottleneck}"
            )
        } else {
            "fail_beyond_continue_allowance".to_owned()
        }
    }

    fn execution_contract() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("cold_runs_per_representation_fixture_mode".to_owned(), COLD_RUNS.to_string()),
            ("query_orders".to_owned(), "forward,reverse,rotate_left_97".to_owned()),
            ("complete_sequences_per_order".to_owned(), SEQUENCE_REPETITIONS.to_string()),
            ("queries_per_sequence".to_owned(), "256".to_owned()),
            ("cold_gate_clock".to_owned(), "parent monotonic time immediately before CREATE_SUSPENDED launch through durable child receipt/ready observation; includes process creation, candidate work, receipt write, and <=1 ms poll quantization".to_owned()),
            ("query_gate_clock".to_owned(), "child std::time::Instant around the bounded viewport path; excludes lookup-only repeated instrumentation".to_owned()),
            ("os_page_cache".to_owned(), "not_flushed".to_owned()),
            ("process_memory".to_owned(), "1 ms sampled peak working set plus Windows Job Object peak committed memory".to_owned()),
            ("process_io".to_owned(), "Windows Job Object read/write transfer counters".to_owned()),
            ("hard_commit_cap_bytes".to_owned(), MEMORY_CAP_BYTES.to_string()),
            ("query_cache".to_owned(), "one exact prior entry; registered sequences contain 256 unique keys, so 0 hits/256 misses/255 replacements".to_owned()),
            ("compression".to_owned(), "GeoPackage vector features are uncompressed; decompression duration and compressed/decompressed tile bytes are zero/not_applicable".to_owned()),
            ("bytes_read_boundary".to_owned(), "exact OS read-transfer bytes are retained per fresh process/complete sequence; per-query candidate geometry BLOB bytes and index entries are retained, but the upstream eager API cannot attribute OS reads to one query".to_owned()),
            ("outer_schedule".to_owned(), "deterministic per-round rotations across representations/fixtures/modes; never data-dependent".to_owned()),
        ])
    }

    fn sentinel_metrics() -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "package_build_time_and_peak_memory".to_owned(),
                "not_remeasured; package bytes were frozen by the preceding committed inventory"
                    .to_owned(),
            ),
            (
                "page_index_amplification".to_owned(),
                "package byte sizes and per-query R-tree candidate/BLOB-byte receipts retained; SQLite page-class byte attribution not exposed by the bounded candidate API"
                    .to_owned(),
            ),
            (
                "duplicate_feature_bytes".to_owned(),
                "not directly attributable; complete feature and R-tree row invariants passed, package amplification remains observable from exact artifact bytes"
                    .to_owned(),
            ),
            (
                "compiler_and_incremental_time".to_owned(),
                "exact clean/incremental wall, memory, I/O, log, executable, and native compiler receipts retained in packaging"
                    .to_owned(),
            ),
            (
                "project_unsafe_sites".to_owned(),
                "0; the standalone crate has unsafe_code=forbid".to_owned(),
            ),
            (
                "upstream_unsafe_sites".to_owned(),
                "insufficient_evidence; no cargo-geiger capability is installed, so no lexical count is misreported as a reachable unsafe-site count"
                    .to_owned(),
            ),
            (
                "native_runtime_subsystems".to_owned(),
                "bundled SQLite 3.53.2 C amalgamation statically linked; exact PE imports and Cargo graph retained; no sqlite DLL"
                    .to_owned(),
            ),
            (
                "attribution_and_license_ui_strings".to_owned(),
                "exact source/style/license/attribution strings retained per input artifact; existing UI presentation is unchanged and not rerendered"
                    .to_owned(),
            ),
            (
                "visual_frame_digest_and_perceptual_comparison".to_owned(),
                "not_executed; application integration requires a standalone pass"
                    .to_owned(),
            ),
            (
                "resize_pan_zoom_cancel_cache".to_owned(),
                "all registered pan/zoom query orders and exact one-entry cache receipts retained; resize/application cancel remain outside standalone timing, while open cancellation passed the preceding 11-checkpoint gate"
                    .to_owned(),
            ),
        ])
    }

    fn host_receipt() -> anyhow::Result<HostReceipt> {
        let script = "$os=Get-CimInstance Win32_OperatingSystem;$cpu=Get-CimInstance Win32_Processor|Select-Object -First 1;$disk=$null;try{$disk=Get-Partition -DriveLetter C|Get-Disk}catch{};[ordered]@{os_caption=$os.Caption;os_version=$os.Version;os_build=$os.BuildNumber;cpu=$cpu.Name;logical_processors=$cpu.NumberOfLogicalProcessors;physical_ram_bytes=[uint64]$os.TotalVisibleMemorySize*1024;storage_bus=if($disk){[string]$disk.BusType}else{'unknown'};storage_model=if($disk){$disk.FriendlyName}else{'unknown'}}|ConvertTo-Json -Compress";
        let output = StdCommand::new("powershell")
            .arg("-NoProfile")
            .arg("-NonInteractive")
            .arg("-Command")
            .arg(script)
            .output()?;
        if !output.status.success() {
            anyhow::bail!("host inventory PowerShell command failed")
        }
        let windows = serde_json::from_slice(&output.stdout)?;
        let active_power_scheme = command_text("powercfg", &["/getactivescheme"])?;
        Ok(HostReceipt {
            windows,
            active_power_scheme,
            rustc_verbose: command_text("rustc", &["-Vv"] )?,
            cargo_version: command_text("cargo", &["-V"] )?,
            background_load_control: "uncontrolled interactive maintainer desktop; deterministic order rotations reduce but do not eliminate background-load bias"
                .to_owned(),
            clock_source: CLOCK_SOURCE.to_owned(),
            os_page_cache_flushed: false,
        })
    }

    fn command_text(program: &str, arguments: &[&str]) -> anyhow::Result<String> {
        let output = StdCommand::new(program).args(arguments).output()?;
        if !output.status.success() {
            anyhow::bail!("{program} command failed")
        }
        let mut text = String::from_utf8(output.stdout)?;
        if !output.stderr.is_empty() {
            text.push_str(&String::from_utf8(output.stderr)?);
        }
        Ok(text.trim().to_owned())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn nearest_rank_and_denominator_are_exact() -> anyhow::Result<()> {
            let summary = distribution((1_u64..=20).collect())?;
            assert_eq!(summary.observations, 20);
            assert_eq!(summary.p50_nearest_rank_microseconds, 10);
            assert_eq!(summary.p95_nearest_rank_microseconds, 19);
            assert_eq!(summary.maximum_microseconds, 20);
            Ok(())
        }

        #[test]
        fn frozen_schedules_have_complete_unique_denominators() {
            let paths = InputPaths {
                baseline_real: "baseline-real".into(),
                baseline_real_manifest: "baseline-real-manifest".into(),
                baseline_real_style: "baseline-real-style".into(),
                baseline_synthetic: "baseline-synthetic".into(),
                baseline_synthetic_manifest: "baseline-synthetic-manifest".into(),
                baseline_synthetic_style: "baseline-synthetic-style".into(),
                geopackage_real: "geopackage-real".into(),
                geopackage_synthetic: "geopackage-synthetic".into(),
            };
            let cold = cold_specs(
                &paths,
                Path::new("baseline.exe"),
                Path::new("candidate.exe"),
            );
            let sequences = sequence_specs(
                &paths,
                Path::new("baseline.exe"),
                Path::new("candidate.exe"),
            );
            assert_eq!(cold.len(), usize::from(COLD_RUNS) * 9);
            assert_eq!(sequences.len(), usize::from(SEQUENCE_REPETITIONS) * 3 * 4);
            assert_eq!(
                cold.iter()
                    .map(|spec| &spec.case_id)
                    .collect::<BTreeSet<_>>()
                    .len(),
                cold.len()
            );
            assert_eq!(
                sequences
                    .iter()
                    .map(|spec| &spec.case_id)
                    .collect::<BTreeSet<_>>()
                    .len(),
                sequences.len()
            );
        }

        #[test]
        fn candidate_release_graph_excludes_stopped_and_harness_stacks() -> anyhow::Result<()> {
            let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
            let baseline = cargo_graph(&manifest, &[])?;
            let candidate = cargo_graph(&manifest, &["geopackage-candidate"])?;
            let names: BTreeSet<&str> = candidate
                .packages
                .iter()
                .map(|package| package.name.as_str())
                .collect();
            assert!(names.contains("geopackage"));
            assert!(names.contains("rusqlite"));
            assert!(names.contains("libsqlite3-sys"));
            assert!(!names.contains("pmtiles"));
            assert!(!names.contains("mvt-reader"));
            assert!(!names.contains("processkit"));
            assert!(!names.contains("tokio"));
            assert!(candidate.release_package_count > baseline.release_package_count);
            assert!(candidate.all_packages_have_declared_license_or_file);
            Ok(())
        }

        #[test]
        fn parent_runtime_has_the_timer_driver_required_by_process_deadlines() -> anyhow::Result<()>
        {
            let runtime = timing_runtime()?;
            let completed = runtime.block_on(async {
                tokio::time::timeout(
                    Duration::from_millis(50),
                    tokio::time::sleep(Duration::from_millis(1)),
                )
                .await
            });
            assert!(completed.is_ok());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_orders_are_exact_permutations() -> anyhow::Result<()> {
        let forward: Vec<u16> = ordered_queries(QueryOrder::Forward)?
            .into_iter()
            .map(|query| query.index)
            .collect();
        let reverse: Vec<u16> = ordered_queries(QueryOrder::Reverse)?
            .into_iter()
            .map(|query| query.index)
            .collect();
        let rotated: Vec<u16> = ordered_queries(QueryOrder::RotateLeft97)?
            .into_iter()
            .map(|query| query.index)
            .collect();
        assert_eq!(forward, (0_u16..256).collect::<Vec<_>>());
        assert_eq!(reverse, (0_u16..256).rev().collect::<Vec<_>>());
        assert_eq!(rotated[0], 97);
        assert_eq!(rotated[158], 255);
        assert_eq!(rotated[159], 0);
        assert_eq!(rotated[255], 96);
        Ok(())
    }

    #[test]
    fn query_slices_follow_frozen_generator_order() -> anyhow::Result<()> {
        assert_eq!(viewport_millitiles(0)?, 750);
        assert_eq!(viewport_millitiles(15)?, 750);
        assert_eq!(viewport_millitiles(16)?, 1_000);
        assert_eq!(viewport_millitiles(32)?, 1_500);
        assert_eq!(viewport_millitiles(63)?, 2_000);
        assert_eq!(viewport_millitiles(64)?, 750);
        assert_eq!(extent_slice(31)?, "within_tile");
        assert_eq!(extent_slice(32)?, "cross_tile");
        Ok(())
    }

    #[test]
    fn no_package_probe_rejects_input_paths() {
        let request = ProbeRequest {
            representation: Representation::Geopackage,
            fixture: FixtureKind::Real,
            mode: ProbeMode::NoPackage,
            package: Some(PathBuf::from("unexpected")),
            manifest: None,
            style: None,
            order: None,
            repetition: None,
            receipt: PathBuf::from("unused-receipt"),
            ready: None,
            continue_file: None,
        };
        assert!(validate_probe_request(&request).is_err());
    }
}
