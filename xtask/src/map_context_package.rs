use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
};

use eew_map_context::{
    CONTEXT_MANIFEST_SCHEMA, ContextAdmissionLimits, ContextAdmissionPolicy, ContextBounds,
    ContextBuildManifest, ContextLayerManifest, ContextManifestV1, ContextPackageLocation,
    ContextPackageManifest, ContextResourceManifest, ContextRightsManifest, ContextSourceManifest,
    ContextSpatialManifest, ContextStyleManifest, QUANTIZED_CONTEXT_COORDINATE_ENCODING,
    QUANTIZED_CONTEXT_FORMAT_ID, QUANTIZED_CONTEXT_FORMAT_VERSION,
    QUANTIZED_CONTEXT_PACKAGE_SCHEMA, QUANTIZED_CONTEXT_SCALE_PER_DEGREE,
    QuantizedContextBuildIdentity, QuantizedContextCoordinateProfile, QuantizedContextCounts,
    QuantizedContextFeature, QuantizedContextGeometry, QuantizedContextLayer,
    QuantizedContextPackageV1, QuantizedContextStyleIdentity, VerifiedContextSourceSnapshot,
    admit_context_manifest, decode_quantized_context_package, verify_context_package_bytes,
    verify_context_style_bytes,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::TaskError;

pub(crate) const ASSET_DIRECTORY: &str = "assets/map-context/natural-earth-v5.1.2";
const INVENTORY_FILE: &str = "source-inventory.json";
const RECIPE_FILE: &str = "build-recipe-v1.json";
const STYLE_FILE: &str = "style-v1.json";
const MANIFEST_FILE: &str = "manifest-v1.json";
pub(crate) const PACKAGE_FILE: &str = "context-v1.json";
const RECIPE_SCHEMA: &str = "eew.context.natural-earth-build/1";
const STYLE_SCHEMA: &str = "eew.context.style/1";
const BUILD_RECEIPT_SCHEMA: &str = "eew.context.natural-earth-build-receipt/1";
const RECIPE_SHA256: &str = "82ae8a25b5dcbbbbda5bb6b73e16378fc1c81ec68e9a7bc83fcbe0931862c6c5";
const INVENTORY_SHA256: &str = "85fbf5ab8e96ddb2f49c9acce1dad8d35b7c9b1a59a52709ae22ce8042b67cf0";
const SOURCE_SNAPSHOT_SHA256: &str =
    "5df79026a0156aa7fbef76eeaa920eb9f04d509d3b2b417499e5dc6de0d4e2ee";
const STYLE_SHA256: &str = "d4abec7a09b4772b4eac7b683b19efe296415eed3e4c6c06b0230b606f28baab";
const MANIFEST_SHA256: &str = "726bbfd54c0d94b637ed8050ad4db024a9b8ac901dc5ddf679290190949d7ba2";
const MANIFEST_BYTES: u64 = 5_067;
const PACKAGE_SHA256: &str = "245164375c795425ec7e439a6377e85f44bba9a7e8deca3b7b6f422fbb2c6bc7";
const PACKAGE_BYTES: u64 = 417_285;
const EXPECTED_FEATURES: u64 = 859;
const EXPECTED_POINTS: u64 = 14_087;
const EXPECTED_LABELS: u64 = 243;
pub(crate) const MAX_BUNDLED_PACKAGE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildRecipe {
    schema_version: String,
    generator: RecipeGenerator,
    source: RecipeSource,
    style: RecipeStyle,
    output: RecipeOutput,
    coordinates: RecipeCoordinates,
    ordering: RecipeOrdering,
    serialization: RecipeSerialization,
    layers: Vec<RecipeLayer>,
    boundary_classes: Vec<String>,
    labels: RecipeLabels,
    expected_counts: QuantizedContextCounts,
    failure_policy: RecipeFailurePolicy,
    known_limitations: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeGenerator {
    id: String,
    version: u16,
    generated_at_utc: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeSource {
    inventory_relative_path: String,
    inventory_sha256: String,
    snapshot_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeStyle {
    definition_relative_path: String,
    id: String,
    version: u16,
    definition_sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeOutput {
    manifest_id: String,
    manifest_relative_path: String,
    package_relative_path: String,
    format_id: String,
    format_version: u16,
    compression: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeCoordinates {
    crs: String,
    axis_order: String,
    datum: String,
    encoding: String,
    scale_per_degree: i32,
    quantization: String,
    antimeridian: String,
    tile_matrix: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeOrdering {
    layers: String,
    features: String,
    geometry_parts: String,
    polygon_rings: String,
    attributes: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeSerialization {
    encoding: String,
    json_numbers: String,
    package_layout: String,
    package_trailing_newline: bool,
    manifest_layout: String,
    manifest_trailing_newline: bool,
    style_layout: String,
    style_trailing_newline: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeLayer {
    id: String,
    kind: String,
    source_artifact_id: String,
    geometry_types: Vec<String>,
    retained_attributes: Vec<String>,
    min_zoom: u8,
    max_zoom: u8,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeLabels {
    layer_id: String,
    candidate_rule: String,
    text_attribute: String,
    rank_attribute: String,
    minimum_zoom_attribute: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecipeFailurePolicy {
    unsupported_geometry: String,
    third_coordinate: String,
    null_geometry: String,
    missing_or_null_retained_attribute: String,
    unknown_boundary_class: String,
    nonfinite_number: String,
    output_exists: String,
    source_failure_fallback: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextStyleV1 {
    schema_version: String,
    id: String,
    version: u16,
    layer_order: Vec<String>,
    layers: Vec<StyleLayer>,
    boundary_classes: Vec<StyleBoundaryClass>,
    unknown_boundary_class_policy: String,
    labels: StyleLabels,
    known_limitations: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StyleLayer {
    id: String,
    treatment: String,
    color_role: String,
    line_pattern: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StyleBoundaryClass {
    source_value: String,
    semantic: String,
    line_pattern: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StyleLabels {
    layer_id: String,
    text_attribute: String,
    rank_attribute: String,
    minimum_zoom_attribute: String,
    order: Vec<String>,
    yield_to: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GeoJsonFeatureCollection {
    #[serde(rename = "type")]
    kind: String,
    name: String,
    crs: GeoJsonCrs,
    features: Vec<GeoJsonFeature>,
    bbox: Vec<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GeoJsonCrs {
    #[serde(rename = "type")]
    kind: String,
    properties: GeoJsonCrsProperties,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GeoJsonCrsProperties {
    name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GeoJsonFeature {
    #[serde(rename = "type")]
    kind: String,
    properties: Map<String, Value>,
    bbox: Vec<f64>,
    geometry: GeoJsonGeometry,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GeoJsonGeometry {
    #[serde(rename = "type")]
    kind: String,
    coordinates: Value,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
struct ExactBounds {
    west_longitude_microdegrees: i32,
    south_latitude_microdegrees: i32,
    east_longitude_microdegrees: i32,
    north_latitude_microdegrees: i32,
}

impl ExactBounds {
    const fn empty() -> Self {
        Self {
            west_longitude_microdegrees: i32::MAX,
            south_latitude_microdegrees: i32::MAX,
            east_longitude_microdegrees: i32::MIN,
            north_latitude_microdegrees: i32::MIN,
        }
    }

    fn observe(&mut self, [longitude, latitude]: [i32; 2]) {
        self.west_longitude_microdegrees = self.west_longitude_microdegrees.min(longitude);
        self.south_latitude_microdegrees = self.south_latitude_microdegrees.min(latitude);
        self.east_longitude_microdegrees = self.east_longitude_microdegrees.max(longitude);
        self.north_latitude_microdegrees = self.north_latitude_microdegrees.max(latitude);
    }
}

#[derive(Debug, Serialize)]
struct NaturalEarthBuildReceipt {
    schema_version: &'static str,
    source_inventory_sha256: &'static str,
    source_snapshot_sha256: &'static str,
    build_recipe_sha256: &'static str,
    style_sha256: &'static str,
    manifest_sha256: String,
    manifest_bytes: u64,
    package_sha256: String,
    package_bytes: u64,
    counts: QuantizedContextCounts,
    bounds: ExactBounds,
    deterministic_rebuilds_compared: u8,
    network_access: bool,
    renderer_included: bool,
}

struct GeneratedAssets {
    package: Vec<u8>,
    manifest: Vec<u8>,
    receipt: NaturalEarthBuildReceipt,
}

pub(crate) fn build_natural_earth(
    root: &Path,
    output_directory: &Path,
    source: &VerifiedContextSourceSnapshot<'_>,
) -> Result<(), TaskError> {
    let asset_directory = root.join(ASSET_DIRECTORY);
    let (recipe_bytes, recipe) = read_recipe(&asset_directory)?;
    let (style_bytes, style) = read_style(&asset_directory, &recipe)?;
    validate_verified_source(source, &recipe)?;

    let first = generate(source, &recipe, &style, &recipe_bytes, &style_bytes)?;
    let second = generate(source, &recipe, &style, &recipe_bytes, &style_bytes)?;
    if first.package != second.package || first.manifest != second.manifest {
        return Err(map_error(
            "deterministic rebuild produced different package or manifest bytes",
        ));
    }

    write_outputs(output_directory, &recipe, &first.package, &first.manifest)?;
    write_receipt(&first.receipt)
}

pub(crate) fn verify_bundled_natural_earth(root: &Path) -> Result<(), TaskError> {
    let asset_directory = root.join(ASSET_DIRECTORY);
    let (recipe_bytes, recipe) = read_recipe(&asset_directory)?;
    let (style_bytes, style) = read_style(&asset_directory, &recipe)?;
    validate_style(&style, &recipe)?;

    let manifest_bytes = read_bounded_file(
        &asset_directory.join(MANIFEST_FILE),
        64 * 1024,
        "bundled context manifest",
    )?;
    let package_bytes = read_bounded_file(
        &asset_directory.join(PACKAGE_FILE),
        MAX_BUNDLED_PACKAGE_BYTES,
        "bundled context package",
    )?;
    require_exact_size("bundled context manifest", &manifest_bytes, MANIFEST_BYTES)?;
    require_hash("bundled context manifest", &manifest_bytes, MANIFEST_SHA256)?;
    require_exact_size("bundled context package", &package_bytes, PACKAGE_BYTES)?;
    require_hash("bundled context package", &package_bytes, PACKAGE_SHA256)?;
    let admitted = admit_context_manifest(&manifest_bytes, &bundled_policy()?)
        .map_err(|error| map_error(format!("bundled manifest refused: {error}")))?;
    validate_bundled_manifest(admitted.manifest(), &recipe)?;
    verify_context_style_bytes(&admitted, &style_bytes)
        .map_err(|error| map_error(format!("bundled style refused: {error}")))?;
    let verified = verify_context_package_bytes(&admitted, &package_bytes)
        .map_err(|error| map_error(format!("bundled package bytes refused: {error}")))?;
    let decoded = decode_quantized_context_package(&verified)
        .map_err(|error| map_error(format!("bundled package decode refused: {error}")))?;
    if decoded.receipt().features != recipe.expected_counts.features
        || decoded.receipt().points != recipe.expected_counts.points
        || decoded.receipt().label_candidates != recipe.expected_counts.label_candidates
    {
        return Err(map_error(
            "bundled decoded counts disagree with the pinned build recipe",
        ));
    }
    if sha256(&recipe_bytes) != RECIPE_SHA256 {
        return Err(map_error(
            "build recipe changed during bundled verification",
        ));
    }
    let rendered = serde_json::to_string_pretty(decoded.receipt())
        .map_err(|error| map_error(format!("could not serialize decode receipt: {error}")))?;
    writeln!(io::stdout().lock(), "{rendered}")
        .map_err(|source| TaskError::Io("write map-context decode receipt", source))
}

fn read_recipe(asset_directory: &Path) -> Result<(Vec<u8>, BuildRecipe), TaskError> {
    let bytes = read_bounded_file(
        &asset_directory.join(RECIPE_FILE),
        64 * 1024,
        "Natural Earth build recipe",
    )?;
    require_hash("build recipe", &bytes, RECIPE_SHA256)?;
    let recipe: BuildRecipe = serde_json::from_slice(&bytes)
        .map_err(|error| map_error(format!("could not parse build recipe: {error}")))?;
    validate_recipe(&recipe)?;
    Ok((bytes, recipe))
}

fn read_style(
    asset_directory: &Path,
    recipe: &BuildRecipe,
) -> Result<(Vec<u8>, ContextStyleV1), TaskError> {
    let path = asset_directory.join(&recipe.style.definition_relative_path);
    let bytes = read_bounded_file(&path, 64 * 1024, "Natural Earth context style")?;
    require_hash("style definition", &bytes, &recipe.style.definition_sha256)?;
    let style: ContextStyleV1 = serde_json::from_slice(&bytes)
        .map_err(|error| map_error(format!("could not parse style definition: {error}")))?;
    validate_style(&style, recipe)?;
    Ok((bytes, style))
}

fn validate_recipe(recipe: &BuildRecipe) -> Result<(), TaskError> {
    require_text("recipe schema", &recipe.schema_version, RECIPE_SCHEMA)?;
    require_text(
        "recipe generator id",
        &recipe.generator.id,
        "eew.context.natural-earth-110m",
    )?;
    require_u16("recipe generator version", recipe.generator.version, 1)?;
    require_text(
        "recipe generated timestamp",
        &recipe.generator.generated_at_utc,
        "2026-08-22T22:36:23Z",
    )?;
    require_text(
        "recipe inventory path",
        &recipe.source.inventory_relative_path,
        INVENTORY_FILE,
    )?;
    require_text(
        "recipe inventory hash",
        &recipe.source.inventory_sha256,
        INVENTORY_SHA256,
    )?;
    require_text(
        "recipe source snapshot hash",
        &recipe.source.snapshot_sha256,
        SOURCE_SNAPSHOT_SHA256,
    )?;
    require_text(
        "recipe style path",
        &recipe.style.definition_relative_path,
        STYLE_FILE,
    )?;
    require_text("recipe style id", &recipe.style.id, "eew.context.muted")?;
    require_u16("recipe style version", recipe.style.version, 1)?;
    require_text(
        "recipe style hash",
        &recipe.style.definition_sha256,
        STYLE_SHA256,
    )?;
    require_text(
        "recipe manifest id",
        &recipe.output.manifest_id,
        "natural-earth-110m-v5.1.2-context-v1",
    )?;
    require_text(
        "recipe manifest path",
        &recipe.output.manifest_relative_path,
        MANIFEST_FILE,
    )?;
    require_text(
        "recipe package path",
        &recipe.output.package_relative_path,
        PACKAGE_FILE,
    )?;
    require_text(
        "recipe format id",
        &recipe.output.format_id,
        QUANTIZED_CONTEXT_FORMAT_ID,
    )?;
    require_u16(
        "recipe format version",
        recipe.output.format_version,
        QUANTIZED_CONTEXT_FORMAT_VERSION,
    )?;
    require_text("recipe compression", &recipe.output.compression, "none")?;
    require_text("recipe CRS", &recipe.coordinates.crs, "EPSG:4326")?;
    require_text(
        "recipe axis order",
        &recipe.coordinates.axis_order,
        "longitude_latitude",
    )?;
    require_text("recipe datum", &recipe.coordinates.datum, "WGS84")?;
    require_text(
        "recipe coordinate encoding",
        &recipe.coordinates.encoding,
        QUANTIZED_CONTEXT_COORDINATE_ENCODING,
    )?;
    if recipe.coordinates.scale_per_degree != QUANTIZED_CONTEXT_SCALE_PER_DEGREE {
        return Err(map_error(
            "recipe coordinate scale is not one million per degree",
        ));
    }
    require_text(
        "recipe quantization",
        &recipe.coordinates.quantization,
        "nearest_integer_halves_away_from_zero",
    )?;
    require_text(
        "recipe antimeridian",
        &recipe.coordinates.antimeridian,
        "no_wrap",
    )?;
    require_text(
        "recipe tile matrix",
        &recipe.coordinates.tile_matrix,
        "none",
    )?;
    validate_fixed_recipe_controls(recipe)?;

    if recipe.expected_counts.features != EXPECTED_FEATURES
        || recipe.expected_counts.points != EXPECTED_POINTS
        || recipe.expected_counts.label_candidates != EXPECTED_LABELS
    {
        return Err(map_error(
            "recipe expected counts disagree with compiled pins",
        ));
    }
    let expected_layers = [
        ("land", "land", &["Polygon"][..], &[][..]),
        ("lakes", "water", &["Polygon"][..], &[][..]),
        ("coastline", "coastline", &["LineString"][..], &[][..]),
        (
            "admin-boundaries",
            "administrative_boundary",
            &["LineString", "MultiLineString"][..],
            &["FEATURECLA", "MIN_ZOOM", "NE_ID"][..],
        ),
        (
            "places",
            "place",
            &["Point"][..],
            &["featurecla", "min_zoom", "name", "ne_id", "scalerank"][..],
        ),
    ];
    if recipe.layers.len() != expected_layers.len() {
        return Err(map_error("recipe must declare exactly five data layers"));
    }
    for (layer, (id, kind, geometry_types, attributes)) in recipe.layers.iter().zip(expected_layers)
    {
        if layer.id != id
            || layer.source_artifact_id != id
            || layer.kind != kind
            || layer
                .geometry_types
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                != geometry_types
            || layer
                .retained_attributes
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                != attributes
            || layer.min_zoom != 0
            || layer.max_zoom != 10
        {
            return Err(map_error(format!(
                "recipe layer `{id}` changed incompatibly"
            )));
        }
    }
    validate_recipe_boundary_classes(&recipe.boundary_classes)?;
    if recipe.known_limitations.is_empty()
        || recipe
            .known_limitations
            .iter()
            .any(|value| value.trim().is_empty())
    {
        return Err(map_error(
            "recipe limitations must be explicit and non-empty",
        ));
    }
    Ok(())
}

fn validate_fixed_recipe_controls(recipe: &BuildRecipe) -> Result<(), TaskError> {
    for (field, observed, expected) in [
        (
            "layer ordering",
            recipe.ordering.layers.as_str(),
            "recipe_order",
        ),
        (
            "feature ordering",
            recipe.ordering.features.as_str(),
            "source_feature_index_ascending",
        ),
        (
            "geometry-part ordering",
            recipe.ordering.geometry_parts.as_str(),
            "source_order",
        ),
        (
            "polygon-ring ordering",
            recipe.ordering.polygon_rings.as_str(),
            "source_order",
        ),
        (
            "attribute ordering",
            recipe.ordering.attributes.as_str(),
            "utf8_key_ascending",
        ),
        (
            "serialization encoding",
            recipe.serialization.encoding.as_str(),
            "utf-8",
        ),
        (
            "JSON number serialization",
            recipe.serialization.json_numbers.as_str(),
            "serde_json_locked_workspace_version",
        ),
        (
            "package layout",
            recipe.serialization.package_layout.as_str(),
            "compact",
        ),
        (
            "manifest layout",
            recipe.serialization.manifest_layout.as_str(),
            "pretty_two_space",
        ),
        (
            "style layout",
            recipe.serialization.style_layout.as_str(),
            "pretty_two_space",
        ),
        (
            "unsupported geometry policy",
            recipe.failure_policy.unsupported_geometry.as_str(),
            "refuse",
        ),
        (
            "third coordinate policy",
            recipe.failure_policy.third_coordinate.as_str(),
            "refuse",
        ),
        (
            "null geometry policy",
            recipe.failure_policy.null_geometry.as_str(),
            "refuse",
        ),
        (
            "missing retained attribute policy",
            recipe
                .failure_policy
                .missing_or_null_retained_attribute
                .as_str(),
            "refuse",
        ),
        (
            "unknown boundary policy",
            recipe.failure_policy.unknown_boundary_class.as_str(),
            "refuse",
        ),
        (
            "non-finite number policy",
            recipe.failure_policy.nonfinite_number.as_str(),
            "refuse",
        ),
        (
            "existing output policy",
            recipe.failure_policy.output_exists.as_str(),
            "refuse",
        ),
        (
            "source fallback policy",
            recipe.failure_policy.source_failure_fallback.as_str(),
            "none",
        ),
    ] {
        require_text(field, observed, expected)?;
    }
    if recipe.serialization.package_trailing_newline
        || !recipe.serialization.manifest_trailing_newline
        || !recipe.serialization.style_trailing_newline
    {
        return Err(map_error("recipe newline policy changed incompatibly"));
    }
    if recipe.labels.layer_id != "places"
        || recipe.labels.candidate_rule != "nonempty_name"
        || recipe.labels.text_attribute != "name"
        || recipe.labels.rank_attribute != "scalerank"
        || recipe.labels.minimum_zoom_attribute != "min_zoom"
    {
        return Err(map_error("recipe label policy changed incompatibly"));
    }
    Ok(())
}

fn validate_recipe_boundary_classes(classes: &[String]) -> Result<(), TaskError> {
    let expected = [
        "International boundary (verify)",
        "Claim boundary",
        "Disputed (please verify)",
        "Indefinite (please verify)",
        "Indeterminant frontier",
        "Line of control (please verify)",
    ];
    if classes.iter().map(String::as_str).collect::<Vec<_>>() != expected {
        return Err(map_error(
            "recipe boundary-class allowlist changed incompatibly",
        ));
    }
    Ok(())
}

fn validate_style(style: &ContextStyleV1, recipe: &BuildRecipe) -> Result<(), TaskError> {
    require_text("style schema", &style.schema_version, STYLE_SCHEMA)?;
    require_text("style id", &style.id, &recipe.style.id)?;
    require_u16("style version", style.version, recipe.style.version)?;
    let expected_order = recipe
        .layers
        .iter()
        .map(|layer| layer.id.as_str())
        .collect::<Vec<_>>();
    if style
        .layer_order
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        != expected_order
    {
        return Err(map_error("style layer order disagrees with the recipe"));
    }
    let expected_layers = [
        ("land", "fill", "context-land", "none"),
        ("lakes", "fill", "context-water", "none"),
        ("coastline", "stroke", "context-coastline", "solid"),
        (
            "admin-boundaries",
            "classed_stroke",
            "context-boundary",
            "by_boundary_class",
        ),
        ("places", "label", "context-label", "none"),
    ];
    if style.layers.len() != expected_layers.len() {
        return Err(map_error("style must define exactly five semantic layers"));
    }
    for (layer, (id, treatment, color_role, line_pattern)) in
        style.layers.iter().zip(expected_layers)
    {
        if layer.id != id
            || layer.treatment != treatment
            || layer.color_role != color_role
            || layer.line_pattern != line_pattern
        {
            return Err(map_error(format!(
                "style layer `{id}` changed incompatibly"
            )));
        }
    }
    let expected_boundaries = [
        ("International boundary (verify)", "international", "solid"),
        ("Claim boundary", "claim", "dashed"),
        ("Disputed (please verify)", "disputed", "dashed"),
        ("Indefinite (please verify)", "indefinite", "dotted"),
        ("Indeterminant frontier", "indeterminant_frontier", "dotted"),
        (
            "Line of control (please verify)",
            "line_of_control",
            "dash_dot",
        ),
    ];
    if style.boundary_classes.len() != expected_boundaries.len() {
        return Err(map_error("style boundary-class mapping is incomplete"));
    }
    for (class, (source, semantic, pattern)) in
        style.boundary_classes.iter().zip(expected_boundaries)
    {
        if class.source_value != source
            || class.semantic != semantic
            || class.line_pattern != pattern
        {
            return Err(map_error(format!(
                "style boundary-class mapping for `{source}` changed incompatibly"
            )));
        }
    }
    let style_sources = style
        .boundary_classes
        .iter()
        .map(|class| class.source_value.as_str())
        .collect::<Vec<_>>();
    let recipe_sources = recipe
        .boundary_classes
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if style_sources.iter().copied().collect::<BTreeSet<_>>() != recipe_sources
        || style.unknown_boundary_class_policy != "refuse"
    {
        return Err(map_error(
            "style boundary classes do not exactly cover the recipe allowlist",
        ));
    }
    if style.labels.layer_id != recipe.labels.layer_id
        || style.labels.text_attribute != recipe.labels.text_attribute
        || style.labels.rank_attribute != recipe.labels.rank_attribute
        || style.labels.minimum_zoom_attribute != recipe.labels.minimum_zoom_attribute
        || style.labels.order
            != [
                "scalerank_ascending",
                "min_zoom_ascending",
                "source_feature_index_ascending",
            ]
        || style.labels.yield_to != ["active_decision", "source", "monitored_site", "station"]
    {
        return Err(map_error("style label policy changed incompatibly"));
    }
    if style.known_limitations.is_empty()
        || style
            .known_limitations
            .iter()
            .any(|value| value.trim().is_empty())
    {
        return Err(map_error(
            "style limitations must be explicit and non-empty",
        ));
    }
    Ok(())
}

fn validate_verified_source(
    source: &VerifiedContextSourceSnapshot<'_>,
    recipe: &BuildRecipe,
) -> Result<(), TaskError> {
    let admitted = source.admitted_inventory();
    let inventory = admitted.inventory();
    if source.receipt().inventory_sha256 != recipe.source.inventory_sha256
        || source.receipt().source_snapshot_sha256 != recipe.source.snapshot_sha256
        || inventory.build.generator_id != recipe.generator.id
        || inventory.build.generator_version != recipe.generator.version
        || inventory.build.format_id != recipe.output.format_id
        || inventory.build.format_version != recipe.output.format_version
        || inventory.build.style_id != recipe.style.id
        || inventory.build.style_version != recipe.style.version
        || inventory.build.coordinate_encoding != recipe.coordinates.encoding
        || inventory.build.coordinate_scale_per_degree
            != u32::try_from(recipe.coordinates.scale_per_degree)
                .map_err(|_| map_error("recipe coordinate scale is negative"))?
    {
        return Err(map_error(
            "verified source/build identity disagrees with the exact build recipe",
        ));
    }
    let inventory_layers = inventory
        .build
        .layer_order
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let recipe_layers = recipe
        .layers
        .iter()
        .map(|layer| layer.id.as_str())
        .collect::<Vec<_>>();
    if inventory_layers != recipe_layers {
        return Err(map_error(
            "source inventory layer order disagrees with the recipe",
        ));
    }
    for recipe_layer in &recipe.layers {
        let artifact = source
            .artifacts()
            .iter()
            .find(|artifact| artifact.manifest().id == recipe_layer.source_artifact_id)
            .ok_or_else(|| {
                map_error(format!(
                    "verified source lacks data artifact `{}`",
                    recipe_layer.source_artifact_id
                ))
            })?;
        let manifest = artifact.manifest();
        if manifest.role != "data"
            || manifest.layer_id.as_deref() != Some(recipe_layer.id.as_str())
            || manifest.geometry_types != recipe_layer.geometry_types
            || manifest.retained_attributes != recipe_layer.retained_attributes
        {
            return Err(map_error(format!(
                "source artifact `{}` disagrees with its recipe layer",
                manifest.id
            )));
        }
    }
    Ok(())
}

fn generate(
    source: &VerifiedContextSourceSnapshot<'_>,
    recipe: &BuildRecipe,
    style: &ContextStyleV1,
    recipe_bytes: &[u8],
    style_bytes: &[u8],
) -> Result<GeneratedAssets, TaskError> {
    require_hash("build recipe", recipe_bytes, RECIPE_SHA256)?;
    require_hash("style definition", style_bytes, STYLE_SHA256)?;
    let (layers, counts, bounds) = generate_layers(source, recipe)?;
    if counts != recipe.expected_counts {
        return Err(map_error(format!(
            "generated counts disagree with recipe: expected {}/{}/{}, observed {}/{}/{}",
            recipe.expected_counts.features,
            recipe.expected_counts.points,
            recipe.expected_counts.label_candidates,
            counts.features,
            counts.points,
            counts.label_candidates
        )));
    }
    let package = QuantizedContextPackageV1 {
        schema_version: QUANTIZED_CONTEXT_PACKAGE_SCHEMA.to_owned(),
        manifest_id: recipe.output.manifest_id.clone(),
        source_inventory_sha256: recipe.source.inventory_sha256.clone(),
        style: QuantizedContextStyleIdentity {
            id: recipe.style.id.clone(),
            version: recipe.style.version,
            definition_sha256: recipe.style.definition_sha256.clone(),
        },
        build: QuantizedContextBuildIdentity {
            generator_id: recipe.generator.id.clone(),
            generator_version: recipe.generator.version.to_string(),
            parameters_sha256: RECIPE_SHA256.to_owned(),
        },
        coordinates: QuantizedContextCoordinateProfile {
            crs: recipe.coordinates.crs.clone(),
            axis_order: recipe.coordinates.axis_order.clone(),
            datum: recipe.coordinates.datum.clone(),
            encoding: recipe.coordinates.encoding.clone(),
            scale_per_degree: recipe.coordinates.scale_per_degree,
        },
        counts,
        layers,
    };
    let package_bytes = serde_json::to_vec(&package)
        .map_err(|error| map_error(format!("could not serialize context package: {error}")))?;
    if package_bytes.ends_with(b"\n") || package_bytes.contains(&b'\r') {
        return Err(map_error(
            "compact package serialization violated newline policy",
        ));
    }
    let package_sha256 = sha256(&package_bytes);
    let package_len = u64::try_from(package_bytes.len())
        .map_err(|_| map_error("package byte count does not fit u64"))?;
    let manifest_value = build_manifest(
        source,
        recipe,
        style,
        counts,
        bounds,
        package_len,
        &package_sha256,
    )?;
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest_value)
        .map_err(|error| map_error(format!("could not serialize context manifest: {error}")))?;
    manifest_bytes.push(b'\n');
    if manifest_bytes.contains(&b'\r') {
        return Err(map_error("manifest serialization must use LF line endings"));
    }
    let manifest_sha256 = sha256(&manifest_bytes);
    verify_generated_assets(
        &manifest_bytes,
        &package_bytes,
        style_bytes,
        recipe,
        counts,
        bounds,
    )?;
    Ok(GeneratedAssets {
        package: package_bytes,
        manifest: manifest_bytes,
        receipt: NaturalEarthBuildReceipt {
            schema_version: BUILD_RECEIPT_SCHEMA,
            source_inventory_sha256: INVENTORY_SHA256,
            source_snapshot_sha256: SOURCE_SNAPSHOT_SHA256,
            build_recipe_sha256: RECIPE_SHA256,
            style_sha256: STYLE_SHA256,
            manifest_sha256,
            manifest_bytes: u64::try_from(manifest_value_byte_len(&manifest_value)?)
                .map_err(|_| map_error("manifest byte count does not fit u64"))?,
            package_sha256,
            package_bytes: package_len,
            counts,
            bounds,
            deterministic_rebuilds_compared: 2,
            network_access: false,
            renderer_included: false,
        },
    })
}

fn manifest_value_byte_len(manifest: &ContextManifestV1) -> Result<usize, TaskError> {
    let mut bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|error| map_error(format!("could not reserialize context manifest: {error}")))?;
    bytes.push(b'\n');
    Ok(bytes.len())
}

fn generate_layers(
    source: &VerifiedContextSourceSnapshot<'_>,
    recipe: &BuildRecipe,
) -> Result<
    (
        Vec<QuantizedContextLayer>,
        QuantizedContextCounts,
        ExactBounds,
    ),
    TaskError,
> {
    let mut output = Vec::with_capacity(recipe.layers.len());
    let mut totals = QuantizedContextCounts::default();
    let mut bounds = ExactBounds::empty();
    for layer in &recipe.layers {
        let artifact = source
            .artifacts()
            .iter()
            .find(|artifact| artifact.manifest().id == layer.source_artifact_id)
            .ok_or_else(|| {
                map_error(format!(
                    "missing verified artifact `{}`",
                    layer.source_artifact_id
                ))
            })?;
        let collection: GeoJsonFeatureCollection = serde_json::from_slice(artifact.bytes())
            .map_err(|error| {
                map_error(format!(
                    "could not parse verified GeoJSON artifact `{}`: {error}",
                    layer.source_artifact_id
                ))
            })?;
        validate_feature_collection(&collection, layer)?;
        let mut features = Vec::with_capacity(collection.features.len());
        let mut layer_counts = QuantizedContextCounts::default();
        for (index, feature) in collection.features.iter().enumerate() {
            if feature.kind != "Feature" || feature.bbox.len() != 4 {
                return Err(map_error(format!(
                    "source feature {index} in `{}` has an unsupported envelope",
                    layer.id
                )));
            }
            validate_finite_bbox(&feature.bbox, "source feature bbox")?;
            if !layer
                .geometry_types
                .iter()
                .any(|kind| kind == &feature.geometry.kind)
            {
                return Err(map_error(format!(
                    "source feature {index} in `{}` uses refused geometry `{}`",
                    layer.id, feature.geometry.kind
                )));
            }
            let geometry = quantize_geometry(&feature.geometry)?;
            let attributes = retain_attributes(
                &feature.properties,
                &layer.retained_attributes,
                &recipe.boundary_classes,
            )?;
            let source_feature_index = u32::try_from(index).map_err(|_| {
                map_error(format!(
                    "source feature index overflows u32 in `{}`",
                    layer.id
                ))
            })?;
            let points = observe_geometry(&geometry, &mut bounds)?;
            layer_counts.features = checked_add(layer_counts.features, 1, "layer feature count")?;
            layer_counts.points = checked_add(layer_counts.points, points, "layer point count")?;
            if layer.kind == "place"
                && matches!(attributes.get("name"), Some(Value::String(name)) if !name.is_empty())
            {
                layer_counts.label_candidates = checked_add(
                    layer_counts.label_candidates,
                    1,
                    "layer label-candidate count",
                )?;
            }
            features.push(QuantizedContextFeature {
                source_feature_index,
                geometry,
                attributes,
            });
        }
        totals = add_counts(totals, layer_counts)?;
        output.push(QuantizedContextLayer {
            id: layer.id.clone(),
            kind: layer.kind.clone(),
            attributes: layer.retained_attributes.clone(),
            counts: layer_counts,
            features,
        });
    }
    Ok((output, totals, bounds))
}

fn validate_feature_collection(
    collection: &GeoJsonFeatureCollection,
    layer: &RecipeLayer,
) -> Result<(), TaskError> {
    if collection.kind != "FeatureCollection"
        || collection.name.trim().is_empty()
        || collection.crs.kind != "name"
        || collection.crs.properties.name != "urn:ogc:def:crs:OGC:1.3:CRS84"
        || collection.bbox.len() != 4
        || collection.features.is_empty()
    {
        return Err(map_error(format!(
            "verified GeoJSON artifact `{}` has an unsupported collection envelope",
            layer.source_artifact_id
        )));
    }
    validate_finite_bbox(&collection.bbox, "source collection bbox")
}

fn validate_finite_bbox(values: &[f64], field: &str) -> Result<(), TaskError> {
    if values.iter().all(|value| value.is_finite()) {
        Ok(())
    } else {
        Err(map_error(format!("{field} contains a non-finite number")))
    }
}

fn quantize_geometry(geometry: &GeoJsonGeometry) -> Result<QuantizedContextGeometry, TaskError> {
    match geometry.kind.as_str() {
        "Point" => Ok(QuantizedContextGeometry::Point(parse_point(
            &geometry.coordinates,
        )?)),
        "LineString" => Ok(QuantizedContextGeometry::LineString(parse_line(
            &geometry.coordinates,
        )?)),
        "MultiLineString" => Ok(QuantizedContextGeometry::MultiLineString(parse_lines(
            &geometry.coordinates,
        )?)),
        "Polygon" => Ok(QuantizedContextGeometry::Polygon(parse_lines(
            &geometry.coordinates,
        )?)),
        "MultiPolygon" => Ok(QuantizedContextGeometry::MultiPolygon(parse_polygons(
            &geometry.coordinates,
        )?)),
        other => Err(map_error(format!("unsupported source geometry `{other}`"))),
    }
}

fn parse_point(value: &Value) -> Result<[i32; 2], TaskError> {
    let coordinates = value
        .as_array()
        .ok_or_else(|| map_error("coordinate tuple is not an array"))?;
    if coordinates.len() != 2 {
        return Err(map_error(
            "coordinate tuple must contain exactly longitude and latitude",
        ));
    }
    let longitude = coordinates[0]
        .as_f64()
        .ok_or_else(|| map_error("longitude is not a finite JSON number"))?;
    let latitude = coordinates[1]
        .as_f64()
        .ok_or_else(|| map_error("latitude is not a finite JSON number"))?;
    if !longitude.is_finite()
        || !latitude.is_finite()
        || !(-180.0..=180.0).contains(&longitude)
        || !(-90.0..=90.0).contains(&latitude)
    {
        return Err(map_error("coordinate tuple lies outside EPSG:4326 bounds"));
    }
    Ok([quantize(longitude)?, quantize(latitude)?])
}

fn parse_line(value: &Value) -> Result<Vec<[i32; 2]>, TaskError> {
    value
        .as_array()
        .ok_or_else(|| map_error("line coordinates are not an array"))?
        .iter()
        .map(parse_point)
        .collect()
}

fn parse_lines(value: &Value) -> Result<Vec<Vec<[i32; 2]>>, TaskError> {
    value
        .as_array()
        .ok_or_else(|| map_error("multipart coordinates are not an array"))?
        .iter()
        .map(parse_line)
        .collect()
}

fn parse_polygons(value: &Value) -> Result<Vec<Vec<Vec<[i32; 2]>>>, TaskError> {
    value
        .as_array()
        .ok_or_else(|| map_error("multipolygon coordinates are not an array"))?
        .iter()
        .map(parse_lines)
        .collect()
}

fn quantize(value: f64) -> Result<i32, TaskError> {
    let scaled = value * f64::from(QUANTIZED_CONTEXT_SCALE_PER_DEGREE);
    let rounded = scaled.round();
    if !rounded.is_finite() || rounded < f64::from(i32::MIN) || rounded > f64::from(i32::MAX) {
        return Err(map_error(
            "quantized coordinate overflows signed 32-bit storage",
        ));
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(rounded as i32)
}

fn retain_attributes(
    properties: &Map<String, Value>,
    retained: &[String],
    boundary_classes: &[String],
) -> Result<BTreeMap<String, Value>, TaskError> {
    let mut output = BTreeMap::new();
    for name in retained {
        let value = properties
            .get(name)
            .ok_or_else(|| map_error(format!("retained source attribute `{name}` is missing")))?;
        validate_retained_attribute(name, value)?;
        output.insert(name.clone(), value.clone());
    }
    if let Some(Value::String(class)) = output.get("FEATURECLA")
        && !boundary_classes.iter().any(|allowed| allowed == class)
    {
        return Err(map_error(format!(
            "administrative boundary class `{class}` is not in the exact allowlist"
        )));
    }
    Ok(output)
}

fn validate_retained_attribute(name: &str, value: &Value) -> Result<(), TaskError> {
    match name {
        "FEATURECLA" | "featurecla" | "name" => match value {
            Value::String(text)
                if !text.is_empty()
                    && text.len() <= 1_024
                    && text.trim() == text
                    && !text.chars().any(char::is_control) =>
            {
                Ok(())
            }
            _ => Err(map_error(format!(
                "retained source attribute `{name}` is not bounded non-empty text"
            ))),
        },
        "MIN_ZOOM" | "min_zoom" => {
            let number = value
                .as_f64()
                .filter(|number| number.is_finite() && (0.0..=24.0).contains(number))
                .ok_or_else(|| {
                    map_error(format!(
                        "retained source attribute `{name}` is not a finite zoom in [0, 24]"
                    ))
                })?;
            let _validated = number;
            Ok(())
        }
        "NE_ID" | "ne_id" => {
            value.as_i64().ok_or_else(|| {
                map_error(format!(
                    "retained source attribute `{name}` is not a signed integer identity"
                ))
            })?;
            Ok(())
        }
        "scalerank" => {
            value
                .as_i64()
                .filter(|rank| (0..=20).contains(rank))
                .ok_or_else(|| map_error("retained scalerank is not an integer in [0, 20]"))?;
            Ok(())
        }
        _ => Err(map_error(format!(
            "build recipe names unsupported retained attribute `{name}`"
        ))),
    }
}

fn observe_geometry(
    geometry: &QuantizedContextGeometry,
    bounds: &mut ExactBounds,
) -> Result<u64, TaskError> {
    match geometry {
        QuantizedContextGeometry::Point(point) => {
            bounds.observe(*point);
            Ok(1)
        }
        QuantizedContextGeometry::LineString(line) => observe_line(line, bounds),
        QuantizedContextGeometry::MultiLineString(lines)
        | QuantizedContextGeometry::Polygon(lines) => lines.iter().try_fold(0_u64, |sum, line| {
            checked_add(sum, observe_line(line, bounds)?, "geometry point count")
        }),
        QuantizedContextGeometry::MultiPolygon(polygons) => {
            polygons.iter().try_fold(0_u64, |polygon_sum, polygon| {
                let points = polygon.iter().try_fold(0_u64, |ring_sum, ring| {
                    checked_add(
                        ring_sum,
                        observe_line(ring, bounds)?,
                        "geometry point count",
                    )
                })?;
                checked_add(polygon_sum, points, "geometry point count")
            })
        }
    }
}

fn observe_line(line: &[[i32; 2]], bounds: &mut ExactBounds) -> Result<u64, TaskError> {
    for point in line {
        bounds.observe(*point);
    }
    u64::try_from(line.len()).map_err(|_| map_error("geometry point count does not fit u64"))
}

fn add_counts(
    left: QuantizedContextCounts,
    right: QuantizedContextCounts,
) -> Result<QuantizedContextCounts, TaskError> {
    Ok(QuantizedContextCounts {
        features: checked_add(left.features, right.features, "feature count")?,
        points: checked_add(left.points, right.points, "point count")?,
        label_candidates: checked_add(
            left.label_candidates,
            right.label_candidates,
            "label-candidate count",
        )?,
    })
}

fn checked_add(left: u64, right: u64, field: &str) -> Result<u64, TaskError> {
    left.checked_add(right)
        .ok_or_else(|| map_error(format!("{field} overflow")))
}

fn build_manifest(
    source: &VerifiedContextSourceSnapshot<'_>,
    recipe: &BuildRecipe,
    style: &ContextStyleV1,
    counts: QuantizedContextCounts,
    bounds: ExactBounds,
    package_bytes: u64,
    package_sha256: &str,
) -> Result<ContextManifestV1, TaskError> {
    let inventory = source.admitted_inventory().inventory();
    let release = &inventory.source;
    let mut limitations = inventory.known_limitations.clone();
    limitations.extend(recipe.known_limitations.iter().cloned());
    limitations.extend(style.known_limitations.iter().cloned());
    let layers = recipe
        .layers
        .iter()
        .map(|layer| ContextLayerManifest {
            id: layer.id.clone(),
            kind: layer.kind.clone(),
            min_zoom: layer.min_zoom,
            max_zoom: layer.max_zoom,
            attributes: layer.retained_attributes.clone(),
        })
        .collect();
    let package_location = ContextPackageLocation {
        kind: "bundled_file".to_owned(),
        relative_path: recipe.output.package_relative_path.clone(),
    };
    Ok(ContextManifestV1 {
        schema_version: CONTEXT_MANIFEST_SCHEMA.to_owned(),
        manifest_id: recipe.output.manifest_id.clone(),
        source: ContextSourceManifest {
            id: release.id.clone(),
            name: release.name.clone(),
            data_version: format!("{}@{}", release.release_tag, release.release_commit_sha1),
            snapshot_sha256: recipe.source.inventory_sha256.clone(),
            canonical_url: release.canonical_url.clone(),
            retrieved_at_utc: release.retrieved_at_utc.clone(),
            rights: ContextRightsManifest {
                license_expression: release.rights.license_expression.clone(),
                terms_url: release.rights.terms_url.clone(),
                attribution: release.rights.attribution.clone(),
                redistribution: release.rights.redistribution.clone(),
                cache: release.rights.cache.clone(),
                notice: release.rights.notice.clone(),
            },
            citations: vec![
                release.citation.clone(),
                format!(
                    "Natural Earth Vector {} commit {}",
                    release.release_tag, release.release_commit_sha1
                ),
            ],
        },
        style: ContextStyleManifest {
            id: recipe.style.id.clone(),
            version: recipe.style.version,
            definition_sha256: recipe.style.definition_sha256.clone(),
            layer_order: style.layer_order.clone(),
        },
        package: ContextPackageManifest {
            format_id: recipe.output.format_id.clone(),
            format_version: recipe.output.format_version,
            location: package_location,
            sha256: package_sha256.to_owned(),
            bytes: package_bytes,
            compression: recipe.output.compression.clone(),
        },
        spatial: ContextSpatialManifest {
            crs: recipe.coordinates.crs.clone(),
            axis_order: recipe.coordinates.axis_order.clone(),
            datum: recipe.coordinates.datum.clone(),
            bounds: ContextBounds {
                west_longitude_deg: microdegrees_to_degrees(bounds.west_longitude_microdegrees),
                south_latitude_deg: microdegrees_to_degrees(bounds.south_latitude_microdegrees),
                east_longitude_deg: microdegrees_to_degrees(bounds.east_longitude_microdegrees),
                north_latitude_deg: microdegrees_to_degrees(bounds.north_latitude_microdegrees),
            },
            antimeridian: recipe.coordinates.antimeridian.clone(),
            tile_matrix: recipe.coordinates.tile_matrix.clone(),
            min_zoom: recipe
                .layers
                .iter()
                .map(|layer| layer.min_zoom)
                .min()
                .ok_or_else(|| map_error("cannot build a manifest without layers"))?,
            max_zoom: recipe
                .layers
                .iter()
                .map(|layer| layer.max_zoom)
                .max()
                .ok_or_else(|| map_error("cannot build a manifest without layers"))?,
        },
        layers,
        resources: ContextResourceManifest {
            max_package_bytes: package_bytes,
            max_decompressed_bytes: package_bytes,
            max_features: counts.features,
            max_points: counts.points,
            max_label_candidates: counts.label_candidates,
            max_storage_bytes: package_bytes,
            max_network_requests: 0,
            max_network_bytes: 0,
        },
        build: ContextBuildManifest {
            generator_id: recipe.generator.id.clone(),
            generator_version: recipe.generator.version.to_string(),
            generated_at_utc: recipe.generator.generated_at_utc.clone(),
            parameters_sha256: RECIPE_SHA256.to_owned(),
        },
        known_limitations: limitations,
    })
}

fn microdegrees_to_degrees(value: i32) -> f64 {
    f64::from(value) / f64::from(QUANTIZED_CONTEXT_SCALE_PER_DEGREE)
}

fn verify_generated_assets(
    manifest_bytes: &[u8],
    package_bytes: &[u8],
    style_bytes: &[u8],
    recipe: &BuildRecipe,
    counts: QuantizedContextCounts,
    bounds: ExactBounds,
) -> Result<(), TaskError> {
    let package_len = u64::try_from(package_bytes.len())
        .map_err(|_| map_error("generated package byte count does not fit u64"))?;
    let manifest_limit = manifest_bytes.len().max(1);
    let limits = ContextAdmissionLimits::new(
        manifest_limit,
        package_len,
        package_len,
        counts.features,
        counts.points,
        counts.label_candidates,
        package_len,
    )
    .map_err(|error| map_error(format!("generated limits are invalid: {error}")))?;
    let policy = ContextAdmissionPolicy::new(
        &recipe.output.format_id,
        recipe.output.format_version,
        &recipe.style.id,
        recipe.style.version,
        limits,
    )
    .map_err(|error| map_error(format!("generated admission policy is invalid: {error}")))?;
    let admitted = admit_context_manifest(manifest_bytes, &policy)
        .map_err(|error| map_error(format!("generated manifest refused: {error}")))?;
    verify_context_style_bytes(&admitted, style_bytes)
        .map_err(|error| map_error(format!("generated style refused: {error}")))?;
    let verified = verify_context_package_bytes(&admitted, package_bytes)
        .map_err(|error| map_error(format!("generated package bytes refused: {error}")))?;
    let decoded = decode_quantized_context_package(&verified)
        .map_err(|error| map_error(format!("generated package decode refused: {error}")))?;
    let receipt = decoded.receipt();
    if receipt.features != counts.features
        || receipt.points != counts.points
        || receipt.label_candidates != counts.label_candidates
        || receipt.west_longitude_microdegrees != bounds.west_longitude_microdegrees
        || receipt.south_latitude_microdegrees != bounds.south_latitude_microdegrees
        || receipt.east_longitude_microdegrees != bounds.east_longitude_microdegrees
        || receipt.north_latitude_microdegrees != bounds.north_latitude_microdegrees
        || receipt.network_access
    {
        return Err(map_error(
            "generated decoder receipt disagrees with exact generated work bounds",
        ));
    }
    Ok(())
}

fn bundled_policy() -> Result<ContextAdmissionPolicy, TaskError> {
    let limits = ContextAdmissionLimits::new(
        64 * 1024,
        MAX_BUNDLED_PACKAGE_BYTES,
        MAX_BUNDLED_PACKAGE_BYTES,
        EXPECTED_FEATURES,
        EXPECTED_POINTS,
        EXPECTED_LABELS,
        MAX_BUNDLED_PACKAGE_BYTES,
    )
    .map_err(|error| map_error(format!("bundled resource policy is invalid: {error}")))?;
    ContextAdmissionPolicy::new(
        QUANTIZED_CONTEXT_FORMAT_ID,
        QUANTIZED_CONTEXT_FORMAT_VERSION,
        "eew.context.muted",
        1,
        limits,
    )
    .map_err(|error| map_error(format!("bundled admission policy is invalid: {error}")))
}

fn validate_bundled_manifest(
    manifest: &ContextManifestV1,
    recipe: &BuildRecipe,
) -> Result<(), TaskError> {
    if manifest.manifest_id != recipe.output.manifest_id
        || manifest.source.snapshot_sha256 != recipe.source.inventory_sha256
        || manifest.style.definition_sha256 != recipe.style.definition_sha256
        || manifest.build.generator_id != recipe.generator.id
        || manifest.build.generator_version != recipe.generator.version.to_string()
        || manifest.build.parameters_sha256 != RECIPE_SHA256
        || manifest.package.location.relative_path != recipe.output.package_relative_path
        || manifest.resources.max_features != EXPECTED_FEATURES
        || manifest.resources.max_points != EXPECTED_POINTS
        || manifest.resources.max_label_candidates != EXPECTED_LABELS
    {
        return Err(map_error(
            "bundled manifest disagrees with compiled source/build/resource pins",
        ));
    }
    Ok(())
}

fn write_outputs(
    output_directory: &Path,
    recipe: &BuildRecipe,
    package: &[u8],
    manifest: &[u8],
) -> Result<(), TaskError> {
    let output_root = fs::canonicalize(output_directory)
        .map_err(|source| map_error(format!("could not resolve output directory: {source}")))?;
    if !output_root.is_dir() {
        return Err(map_error("output directory is not a directory"));
    }
    let package_path = output_root.join(&recipe.output.package_relative_path);
    let manifest_path = output_root.join(&recipe.output.manifest_relative_path);
    if package_path.parent() != Some(output_root.as_path())
        || manifest_path.parent() != Some(output_root.as_path())
    {
        return Err(map_error("recipe output paths must be direct child files"));
    }
    if package_path.exists() || manifest_path.exists() {
        return Err(map_error(
            "refusing to replace an existing generated package or manifest",
        ));
    }
    write_new_file(&package_path, package, "write generated context package")?;
    if let Err(error) = write_new_file(&manifest_path, manifest, "write generated context manifest")
    {
        let _cleanup_result = fs::remove_file(&package_path);
        return Err(error);
    }
    Ok(())
}

fn write_new_file(path: &Path, bytes: &[u8], operation: &'static str) -> Result<(), TaskError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|source| TaskError::Io(operation, source))?;
    file.write_all(bytes)
        .map_err(|source| TaskError::Io(operation, source))?;
    file.sync_all()
        .map_err(|source| TaskError::Io(operation, source))
}

fn write_receipt(receipt: &NaturalEarthBuildReceipt) -> Result<(), TaskError> {
    let rendered = serde_json::to_string_pretty(receipt)
        .map_err(|error| map_error(format!("could not serialize build receipt: {error}")))?;
    writeln!(io::stdout().lock(), "{rendered}")
        .map_err(|source| TaskError::Io("write map-context build receipt", source))
}

fn read_bounded_file(path: &Path, maximum: u64, description: &str) -> Result<Vec<u8>, TaskError> {
    let metadata = fs::metadata(path)
        .map_err(|source| map_error(format!("could not inspect {description}: {source}")))?;
    if !metadata.is_file() || metadata.len() > maximum {
        return Err(map_error(format!(
            "{description} is not a regular file within the {maximum}-byte limit"
        )));
    }
    let bytes = fs::read(path)
        .map_err(|source| map_error(format!("could not read {description}: {source}")))?;
    let observed = u64::try_from(bytes.len())
        .map_err(|_| map_error(format!("{description} byte count does not fit u64")))?;
    if observed != metadata.len() {
        return Err(map_error(format!(
            "{description} changed size while it was being read"
        )));
    }
    Ok(bytes)
}

fn require_hash(description: &str, bytes: &[u8], expected: &str) -> Result<(), TaskError> {
    let observed = sha256(bytes);
    if observed == expected {
        Ok(())
    } else {
        Err(map_error(format!(
            "{description} SHA-256 mismatch: expected {expected}, observed {observed}"
        )))
    }
}

fn require_exact_size(description: &str, bytes: &[u8], expected: u64) -> Result<(), TaskError> {
    let observed = u64::try_from(bytes.len())
        .map_err(|_| map_error(format!("{description} byte count does not fit u64")))?;
    if observed == expected {
        Ok(())
    } else {
        Err(map_error(format!(
            "{description} size mismatch: expected {expected}, observed {observed}"
        )))
    }
}

fn sha256(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn require_text(field: &str, observed: &str, expected: &str) -> Result<(), TaskError> {
    if observed == expected {
        Ok(())
    } else {
        Err(map_error(format!(
            "{field} mismatch: expected `{expected}`, observed `{observed}`"
        )))
    }
}

fn require_u16(field: &str, observed: u16, expected: u16) -> Result<(), TaskError> {
    if observed == expected {
        Ok(())
    } else {
        Err(map_error(format!(
            "{field} mismatch: expected {expected}, observed {observed}"
        )))
    }
}

fn map_error(message: impl Into<String>) -> TaskError {
    TaskError::MapContext(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_microdegree_quantization_is_nearest_with_halves_away_from_zero() {
        assert_eq!(quantize(1.000_000_5).expect("positive half"), 1_000_001);
        assert_eq!(quantize(-1.000_000_5).expect("negative half"), -1_000_001);
        assert_eq!(quantize(0.000_000_49).expect("below half"), 0);
        assert_eq!(quantize(-0.000_000_49).expect("above negative half"), 0);
    }

    #[test]
    fn coordinate_parser_refuses_third_coordinate_and_out_of_range_values() {
        assert!(parse_point(&serde_json::json!([1.0, 2.0, 3.0])).is_err());
        assert!(parse_point(&serde_json::json!([180.000_001, 2.0])).is_err());
        assert!(parse_point(&serde_json::json!([1.0, -90.000_001])).is_err());
    }

    #[test]
    fn retained_attribute_filter_is_exact_and_refuses_unknown_boundary_classes() {
        let properties = serde_json::json!({
            "FEATURECLA": "Claim boundary",
            "MIN_ZOOM": 0.0,
            "NE_ID": 7,
            "discarded": "not copied"
        })
        .as_object()
        .expect("object")
        .clone();
        let retained = ["FEATURECLA", "MIN_ZOOM", "NE_ID"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let allowed = vec!["Claim boundary".to_owned()];
        let output = retain_attributes(&properties, &retained, &allowed).expect("retained");
        assert_eq!(output.len(), 3);
        assert!(!output.contains_key("discarded"));

        let mut refused = properties;
        refused.insert(
            "FEATURECLA".to_owned(),
            Value::String("Future class".to_owned()),
        );
        assert!(retain_attributes(&refused, &retained, &allowed).is_err());
    }

    #[test]
    fn committed_recipe_and_style_match_compiled_contracts() {
        let root = super::super::workspace_root().expect("workspace root");
        let directory = root.join(ASSET_DIRECTORY);
        let (_recipe_bytes, recipe) = read_recipe(&directory).expect("recipe");
        let (_style_bytes, _style) = read_style(&directory, &recipe).expect("style");
    }
}
