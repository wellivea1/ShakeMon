//! Orchestration and evidence schemas.

use std::collections::BTreeMap;
#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
use std::collections::BTreeSet;
#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
use std::io::Write;
use std::path::Path;
#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::fixture::FixtureReceipt;
#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
use crate::model::{LogicalFeature, QueryReceipt};
#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
use crate::preflight::sha256;
#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
use crate::{EXPERIMENT_SCHEMA, MAX_PACKAGE_BYTES};

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
const INVENTORY_SCHEMA: &str = "eew.gis3.package-inventory/1";

/// One exact package artifact built before timing begins.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactInventory {
    /// Stable output filename.
    pub file: String,
    /// `real` or `synthetic`.
    pub fixture: String,
    /// Frozen representation identity.
    pub format: String,
    /// Exact bytes.
    pub bytes: u64,
    /// Exact SHA-256.
    pub sha256: String,
    /// Input baseline package hash.
    pub input_package_sha256: String,
    /// Admitted source identity.
    pub source_id: String,
    /// Exact admitted source inventory hash.
    pub source_inventory_sha256: String,
    /// Exact admitted style identity.
    pub style_id: String,
    /// Exact admitted style-definition hash.
    pub style_definition_sha256: String,
    /// License expression retained from the admitted source manifest.
    pub license_expression: String,
    /// Persistent attribution retained from the admitted source manifest.
    pub attribution: String,
    /// Decoded features.
    pub features: u64,
    /// Decoded coordinate tuples.
    pub points: u64,
    /// Stable identity/property/query-independent hash.
    pub logical_sha256: String,
}

/// Semantic comparison against the admitted logical fixture.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SemanticComparison {
    /// Candidate artifact.
    pub file: String,
    /// Exact feature identity/layer/zoom/class/property equality.
    pub identity_and_properties_exact: bool,
    /// Whether every feature has the exact coordinate-tuple count.
    pub coordinate_counts_exact: bool,
    /// Number of missing candidate identities.
    pub missing_features: u64,
    /// Number of unexpected candidate identities.
    pub unexpected_features: u64,
    /// Largest coordinate error expressed in the feature's source tile units.
    pub max_tile_unit_error: f64,
    /// Frozen MVT half-tile-unit criterion; exact GeoPackage uses the same stricter check.
    pub within_half_tile_unit: bool,
    /// Stable hash over all 256 registered query receipts, when applicable.
    pub registered_query_sha256: Option<String>,
    /// Whether all registered query receipts equal the baseline.
    pub registered_queries_exact: Option<bool>,
}

/// Machine-readable package-build evidence committed before timings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageInventory {
    /// Evidence schema.
    pub schema_version: String,
    /// Frozen experiment schema.
    pub experiment_schema: String,
    /// Evidence class.
    pub evidence_class: String,
    /// Registered fixture receipt.
    pub synthetic_fixture: FixtureReceipt,
    /// Every builder ran twice with byte-identical output.
    pub independent_builds_byte_identical: bool,
    /// Honest pre-timing deterministic gate verdicts.
    pub deterministic_gate_verdicts: BTreeMap<String, String>,
    /// Frozen runtime profiles.
    pub candidate_profiles: BTreeMap<String, Vec<String>>,
    /// Exact package artifacts.
    pub artifacts: Vec<ArtifactInventory>,
    /// Semantic comparisons.
    pub semantic_comparisons: Vec<SemanticComparison>,
    /// Explicit claim boundary.
    pub claim_limit: String,
}

/// Builds all registered representations.
pub fn build_all(
    output: &Path,
    real_package: &Path,
    real_manifest: &Path,
    real_style: &Path,
) -> anyhow::Result<()> {
    build_all_candidates(output, real_package, real_manifest, real_style)
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn build_all_candidates(
    output: &Path,
    real_package: &Path,
    real_manifest: &Path,
    real_style: &Path,
) -> anyhow::Result<()> {
    if output.exists() {
        anyhow::bail!("output directory already exists: {}", output.display())
    }
    std::fs::create_dir(output)?;

    let real = crate::baseline::load_files(real_package, real_manifest, real_style)?;
    let synthetic = crate::baseline::synthetic_bundle()?;
    let synthetic_second = crate::baseline::synthetic_bundle()?;
    require_equal_bytes(
        "synthetic baseline package",
        &synthetic.package_bytes,
        &synthetic_second.package_bytes,
    )?;
    require_equal_bytes(
        "synthetic baseline manifest",
        &synthetic.manifest_bytes,
        &synthetic_second.manifest_bytes,
    )?;

    let names = OutputNames::new(output);
    write_new(&names.real_baseline, &real.package_bytes)?;
    write_new(&names.real_manifest, &real.manifest_bytes)?;
    write_new(&names.real_style, &real.style_bytes)?;
    write_new(&names.synthetic_baseline, &synthetic.package_bytes)?;
    write_new(&names.synthetic_manifest, &synthetic.manifest_bytes)?;
    write_new(&names.synthetic_style, &synthetic.style_bytes)?;
    crate::pmtiles_stack::build_real(&names.real_pmtiles, &real.features)?;
    crate::pmtiles_stack::build_synthetic(&names.synthetic_pmtiles, &synthetic.features)?;
    crate::geopackage_stack::build(&names.real_geopackage, &real.features)?;
    crate::geopackage_stack::build(&names.synthetic_geopackage, &synthetic.features)?;

    let second = tempfile::tempdir()?;
    let second_names = OutputNames::new(second.path());
    crate::pmtiles_stack::build_real(&second_names.real_pmtiles, &real.features)?;
    crate::pmtiles_stack::build_synthetic(&second_names.synthetic_pmtiles, &synthetic.features)?;
    crate::geopackage_stack::build(&second_names.real_geopackage, &real.features)?;
    crate::geopackage_stack::build(&second_names.synthetic_geopackage, &synthetic.features)?;
    for (label, first, repeated) in [
        (
            "real PMTiles",
            &names.real_pmtiles,
            &second_names.real_pmtiles,
        ),
        (
            "synthetic PMTiles",
            &names.synthetic_pmtiles,
            &second_names.synthetic_pmtiles,
        ),
        (
            "real GeoPackage",
            &names.real_geopackage,
            &second_names.real_geopackage,
        ),
        (
            "synthetic GeoPackage",
            &names.synthetic_geopackage,
            &second_names.synthetic_geopackage,
        ),
    ] {
        require_equal_bytes(label, &std::fs::read(first)?, &std::fs::read(repeated)?)?;
    }

    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let (real_pmtiles, synthetic_pmtiles) = runtime.block_on(async {
        let real_archive = crate::pmtiles_stack::PmtilesArchive::open(&names.real_pmtiles).await?;
        let synthetic_archive =
            crate::pmtiles_stack::PmtilesArchive::open(&names.synthetic_pmtiles).await?;
        Ok::<_, anyhow::Error>((
            real_archive.real_features().await?,
            synthetic_archive.synthetic_features().await?,
        ))
    })?;
    let real_geopackage =
        crate::geopackage_stack::GeopackageArchive::open(&names.real_geopackage)?.all_features()?;
    let synthetic_geopackage =
        crate::geopackage_stack::GeopackageArchive::open(&names.synthetic_geopackage)?
            .all_features()?;

    let queries = crate::fixture::registered_queries()?;
    let baseline_queries = query_receipts(&synthetic.features, &queries)?;
    let baseline_query_hash = receipt_hash(&baseline_queries)?;
    let pmtiles_queries = query_receipts(&synthetic_pmtiles, &queries)?;
    let geopackage_queries = query_receipts(&synthetic_geopackage, &queries)?;

    let real_input_hash = sha256(&real.package_bytes);
    let synthetic_input_hash = sha256(&synthetic.package_bytes);
    let real_provenance: eew_map_context::ContextManifestV1 =
        serde_json::from_slice(&real.manifest_bytes)?;
    let synthetic_provenance: eew_map_context::ContextManifestV1 =
        serde_json::from_slice(&synthetic.manifest_bytes)?;
    let artifacts = vec![
        artifact(
            &names.real_baseline,
            "real",
            "eew.context.quantized-json/1",
            &real_input_hash,
            &real_provenance,
            &real.features,
        )?,
        artifact(
            &names.synthetic_baseline,
            "synthetic",
            "eew.context.quantized-json/1",
            &synthetic_input_hash,
            &synthetic_provenance,
            &synthetic.features,
        )?,
        artifact(
            &names.real_pmtiles,
            "real",
            "PMTiles/3 + MVT/2.1",
            &real_input_hash,
            &real_provenance,
            &real_pmtiles,
        )?,
        artifact(
            &names.synthetic_pmtiles,
            "synthetic",
            "PMTiles/3 + MVT/2.1",
            &synthetic_input_hash,
            &synthetic_provenance,
            &synthetic_pmtiles,
        )?,
        artifact(
            &names.real_geopackage,
            "real",
            "OGC GeoPackage/1.4 vector features + R-tree",
            &real_input_hash,
            &real_provenance,
            &real_geopackage,
        )?,
        artifact(
            &names.synthetic_geopackage,
            "synthetic",
            "OGC GeoPackage/1.4 vector features + R-tree",
            &synthetic_input_hash,
            &synthetic_provenance,
            &synthetic_geopackage,
        )?,
    ];
    if artifacts
        .iter()
        .any(|artifact| artifact.bytes > u64::try_from(MAX_PACKAGE_BYTES).unwrap_or(u64::MAX))
    {
        anyhow::bail!("one package exceeds the registered 64 MiB ceiling")
    }
    let comparisons = vec![
        compare(
            &file_name(&names.real_pmtiles)?,
            &real.features,
            &real_pmtiles,
            None,
        )?,
        compare(
            &file_name(&names.synthetic_pmtiles)?,
            &synthetic.features,
            &synthetic_pmtiles,
            Some((&baseline_queries, &pmtiles_queries)),
        )?,
        compare(
            &file_name(&names.real_geopackage)?,
            &real.features,
            &real_geopackage,
            None,
        )?,
        compare(
            &file_name(&names.synthetic_geopackage)?,
            &synthetic.features,
            &synthetic_geopackage,
            Some((&baseline_queries, &geopackage_queries)),
        )?,
    ];
    let mut candidate_profiles = BTreeMap::new();
    candidate_profiles.insert(
        "pmtiles-runtime".to_owned(),
        vec![
            "pmtiles=0.24.0; default-features=false; iter-async".to_owned(),
            "mvt-reader=2.4.0; default-features=false".to_owned(),
            "owned bounded backend; mmap/http/object-store excluded".to_owned(),
            "exact header/range/count/gzip/protobuf preflight; no leaves in narrow profile"
                .to_owned(),
        ],
    );
    candidate_profiles.insert(
        "geopackage-runtime".to_owned(),
        vec![
            "geopackage=0.9.1; default-features=false; bundled,geo-types".to_owned(),
            "rusqlite=0.40.2; default-features=false; bundled,functions,limits".to_owned(),
            "read-only; defensive; trusted_schema=off; query_only; mmap=0".to_owned(),
            "exact DDL/catalogue, every geometry BLOB, and complete R-tree audited before use"
                .to_owned(),
        ],
    );
    let deterministic_gate_verdicts = BTreeMap::from([
        (
            "pmtiles-0.24.0+mvt-reader-2.4.0".to_owned(),
            "fail — the exact real fixture decoded with 13,920 rather than 14,087 coordinate tuples; preregistration stops timing for this stack".to_owned(),
        ),
        (
            "geopackage-0.9.1+rusqlite-0.40.2".to_owned(),
            "pass — package determinism and exact real/synthetic semantic gates only; fault, resource, and timing gates remain pending".to_owned(),
        ),
    ]);
    let inventory = PackageInventory {
        schema_version: INVENTORY_SCHEMA.to_owned(),
        experiment_schema: EXPERIMENT_SCHEMA.to_owned(),
        evidence_class: "registered synthetic/component evidence".to_owned(),
        synthetic_fixture: crate::fixture::synthetic_receipt()?,
        independent_builds_byte_identical: true,
        deterministic_gate_verdicts,
        candidate_profiles,
        artifacts,
        semantic_comparisons: comparisons,
        claim_limit: format!(
            "Package and parser evidence only. It proves no scientific accuracy, warning-time, cartographic-need, or production qualification. Baseline registered-query hash: {baseline_query_hash}."
        ),
    };
    let bytes = serde_json::to_vec_pretty(&inventory)?;
    write_new(&output.join("package-inventory.json"), &bytes)?;
    Ok(())
}

#[cfg(not(all(feature = "geopackage-candidate", feature = "pmtiles-builder")))]
fn build_all_candidates(
    _output: &Path,
    _real_package: &Path,
    _real_manifest: &Path,
    _real_style: &Path,
) -> anyhow::Result<()> {
    anyhow::bail!("build requires the frozen GeoPackage and PMTiles candidate features")
}

/// Evaluates all exact registered representations.
pub fn evaluate_all(input: &Path, work: &Path, output: &Path) -> anyhow::Result<()> {
    crate::timing::run_evaluation(input, work, output)
}

/// Executes the registered malformed-input corpus.
pub fn run_faults(input: &Path, work: &Path, output: &Path) -> anyhow::Result<()> {
    run_geopackage_faults(input, work, output)
}

#[cfg(feature = "fault-harness")]
fn run_geopackage_faults(input: &Path, work: &Path, output: &Path) -> anyhow::Result<()> {
    crate::faults::run(input, work, output)
}

#[cfg(not(feature = "fault-harness"))]
fn run_geopackage_faults(_input: &Path, _work: &Path, _output: &Path) -> anyhow::Result<()> {
    anyhow::bail!("fault runner requires the explicit fault-harness feature")
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
#[derive(Clone, Debug)]
struct OutputNames {
    real_baseline: PathBuf,
    real_manifest: PathBuf,
    real_style: PathBuf,
    synthetic_baseline: PathBuf,
    synthetic_manifest: PathBuf,
    synthetic_style: PathBuf,
    real_pmtiles: PathBuf,
    synthetic_pmtiles: PathBuf,
    real_geopackage: PathBuf,
    synthetic_geopackage: PathBuf,
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
impl OutputNames {
    fn new(directory: &Path) -> Self {
        Self {
            real_baseline: directory.join("real-baseline.json"),
            real_manifest: directory.join("real-baseline-manifest.json"),
            real_style: directory.join("real-baseline-style.json"),
            synthetic_baseline: directory.join("synthetic-baseline.json"),
            synthetic_manifest: directory.join("synthetic-baseline-manifest.json"),
            synthetic_style: directory.join("synthetic-baseline-style.json"),
            real_pmtiles: directory.join("real-context.pmtiles"),
            synthetic_pmtiles: directory.join("synthetic-context.pmtiles"),
            real_geopackage: directory.join("real-context.gpkg"),
            synthetic_geopackage: directory.join("synthetic-context.gpkg"),
        }
    }
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn write_new(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn require_equal_bytes(label: &str, first: &[u8], second: &[u8]) -> anyhow::Result<()> {
    if first != second {
        anyhow::bail!("{label} was not byte-identical across independent builds")
    }
    Ok(())
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn artifact(
    path: &Path,
    fixture: &str,
    format: &str,
    input_package_sha256: &str,
    provenance: &eew_map_context::ContextManifestV1,
    features: &[LogicalFeature],
) -> anyhow::Result<ArtifactInventory> {
    let bytes = std::fs::read(path)?;
    let receipt = logical_receipt(features)?;
    Ok(ArtifactInventory {
        file: file_name(path)?,
        fixture: fixture.to_owned(),
        format: format.to_owned(),
        bytes: u64::try_from(bytes.len())?,
        sha256: sha256(&bytes),
        input_package_sha256: input_package_sha256.to_owned(),
        source_id: provenance.source.id.clone(),
        source_inventory_sha256: provenance.source.snapshot_sha256.clone(),
        style_id: format!("{}@{}", provenance.style.id, provenance.style.version),
        style_definition_sha256: provenance.style.definition_sha256.clone(),
        license_expression: provenance.source.rights.license_expression.clone(),
        attribution: provenance.source.rights.attribution.clone(),
        features: u64::try_from(receipt.feature_ids.len())?,
        points: receipt.points,
        logical_sha256: receipt.semantic_sha256,
    })
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn logical_receipt(features: &[LogicalFeature]) -> anyhow::Result<QueryReceipt> {
    QueryReceipt::from_features(
        crate::model::Query {
            index: 0,
            zoom: 0,
            west: -180.0,
            south: -90.0,
            east: 180.0,
            north: 90.0,
            clamped: false,
        },
        features,
    )
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn query_receipts(
    features: &[LogicalFeature],
    queries: &[crate::model::Query],
) -> anyhow::Result<Vec<QueryReceipt>> {
    queries
        .iter()
        .copied()
        .map(|query| crate::baseline::query(features, query))
        .collect()
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn receipt_hash(receipts: &[QueryReceipt]) -> anyhow::Result<String> {
    Ok(sha256(&serde_json::to_vec(receipts)?))
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn compare(
    file: &str,
    expected: &[LogicalFeature],
    actual: &[LogicalFeature],
    queries: Option<(&[QueryReceipt], &[QueryReceipt])>,
) -> anyhow::Result<SemanticComparison> {
    let expected_by_id = by_id(expected)?;
    let actual_by_id = by_id(actual)?;
    let expected_ids: BTreeSet<&str> = expected_by_id.keys().copied().collect();
    let actual_ids: BTreeSet<&str> = actual_by_id.keys().copied().collect();
    let missing_features = u64::try_from(expected_ids.difference(&actual_ids).count())?;
    let unexpected_features = u64::try_from(actual_ids.difference(&expected_ids).count())?;
    let mut identity_and_properties_exact = missing_features == 0 && unexpected_features == 0;
    let mut coordinate_counts_exact = identity_and_properties_exact;
    let mut max_tile_unit_error = 0.0_f64;
    for id in expected_ids.intersection(&actual_ids) {
        let expected_feature = expected_by_id
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("expected identity disappeared"))?;
        let actual_feature = actual_by_id
            .get(id)
            .ok_or_else(|| anyhow::anyhow!("actual identity disappeared"))?;
        identity_and_properties_exact &= expected_feature.id == actual_feature.id
            && expected_feature.layer == actual_feature.layer
            && expected_feature.zoom == actual_feature.zoom
            && expected_feature.display_class == actual_feature.display_class
            && expected_feature.attributes == actual_feature.attributes;
        let expected_coordinates = expected_feature.coordinates();
        let actual_coordinates = actual_feature.coordinates();
        if expected_coordinates.len() != actual_coordinates.len() {
            coordinate_counts_exact = false;
            continue;
        }
        let (zoom, x, y) = feature_tile(expected_feature)?;
        for (left, right) in expected_coordinates.iter().zip(&actual_coordinates) {
            let left = crate::fixture::to_tile_local(zoom, x, y, *left);
            let right = crate::fixture::to_tile_local(zoom, x, y, *right);
            max_tile_unit_error = max_tile_unit_error
                .max((left.x - right.x).abs())
                .max((left.y - right.y).abs());
        }
    }
    let (registered_query_sha256, registered_queries_exact) =
        if let Some((baseline, candidate)) = queries {
            (Some(receipt_hash(candidate)?), Some(baseline == candidate))
        } else {
            (None, None)
        };
    Ok(SemanticComparison {
        file: file.to_owned(),
        identity_and_properties_exact,
        coordinate_counts_exact,
        missing_features,
        unexpected_features,
        max_tile_unit_error,
        within_half_tile_unit: coordinate_counts_exact && max_tile_unit_error <= 0.500_001,
        registered_query_sha256,
        registered_queries_exact,
    })
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn by_id(features: &[LogicalFeature]) -> anyhow::Result<BTreeMap<&str, &LogicalFeature>> {
    let mut result = BTreeMap::new();
    for feature in features {
        if result.insert(feature.id.as_str(), feature).is_some() {
            anyhow::bail!("duplicate logical feature identity {}", feature.id)
        }
    }
    Ok(result)
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn feature_tile(feature: &LogicalFeature) -> anyhow::Result<(u8, u32, u32)> {
    let Some(zoom) = feature.zoom else {
        return Ok((0, 0, 0));
    };
    let mut parts = feature.id.split('/');
    let id_zoom = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("synthetic ID has no zoom"))?
        .parse::<u8>()?;
    let x = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("synthetic ID has no x"))?
        .parse::<u32>()?;
    let y = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("synthetic ID has no y"))?
        .parse::<u32>()?;
    if zoom != id_zoom {
        anyhow::bail!("synthetic feature zoom differs from its identity")
    }
    Ok((zoom, x, y))
}

#[cfg(all(feature = "geopackage-candidate", feature = "pmtiles-builder"))]
fn file_name(path: &Path) -> anyhow::Result<String> {
    Ok(path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("artifact path has no file name"))?
        .to_string_lossy()
        .into_owned())
}
