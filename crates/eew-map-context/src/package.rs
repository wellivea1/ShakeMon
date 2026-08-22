use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ContextAdmissionError, VerifiedContextPackage};

/// Schema identity for the first deterministic quantized context package.
pub const QUANTIZED_CONTEXT_PACKAGE_SCHEMA: &str = "eew.context.quantized-json/1";
/// Decoder-family identity carried by a schema-1 context manifest.
pub const QUANTIZED_CONTEXT_FORMAT_ID: &str = "eew.context.quantized-json";
/// Decoder-family version carried by a schema-1 context manifest.
pub const QUANTIZED_CONTEXT_FORMAT_VERSION: u16 = 1;
/// Stable coordinate encoding for schema 1.
pub const QUANTIZED_CONTEXT_COORDINATE_ENCODING: &str = "signed_microdegrees";
/// Number of integer coordinate units in one degree.
pub const QUANTIZED_CONTEXT_SCALE_PER_DEGREE: i32 = 1_000_000;
/// Stable receipt schema for a successfully decoded package.
pub const QUANTIZED_CONTEXT_DECODE_RECEIPT_SCHEMA: &str = "eew.context.quantized-json-decode/1";

/// Format-specific pre-parse ceiling (16 MiB).
pub const HARD_MAX_QUANTIZED_CONTEXT_BYTES: u64 = 16 * 1024 * 1024;

const MAX_ATTRIBUTE_TEXT_BYTES: usize = 1_024;
const MAX_SOURCE_FEATURE_INDEX: u64 = u32::MAX as u64;

/// Deterministic, self-identifying schema-1 context package.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuantizedContextPackageV1 {
    /// Exact schema identity.
    pub schema_version: String,
    /// Manifest identity that owns these bytes.
    pub manifest_id: String,
    /// SHA-256 of the exact admitted source inventory.
    pub source_inventory_sha256: String,
    /// Exact style definition used by the package.
    pub style: QuantizedContextStyleIdentity,
    /// Deterministic build lineage.
    pub build: QuantizedContextBuildIdentity,
    /// Coordinate interpretation shared by every geometry.
    pub coordinates: QuantizedContextCoordinateProfile,
    /// Exact decoded work counts.
    pub counts: QuantizedContextCounts,
    /// Layers in manifest/style order.
    pub layers: Vec<QuantizedContextLayer>,
}

/// Exact style identity repeated inside the immutable package.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuantizedContextStyleIdentity {
    /// Stable style identifier.
    pub id: String,
    /// Style contract version.
    pub version: u16,
    /// SHA-256 of the exact style bytes.
    pub definition_sha256: String,
}

/// Generator and build-parameter identity repeated inside the package.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuantizedContextBuildIdentity {
    /// Stable generator identifier.
    pub generator_id: String,
    /// Exact generator version.
    pub generator_version: String,
    /// SHA-256 of the exact build-recipe bytes.
    pub parameters_sha256: String,
}

/// Fixed CRS and integer coordinate encoding for schema 1.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuantizedContextCoordinateProfile {
    /// Coordinate reference system; schema 1 requires `EPSG:4326`.
    pub crs: String,
    /// Tuple order; schema 1 requires longitude then latitude.
    pub axis_order: String,
    /// Datum/reference frame; schema 1 requires `WGS84`.
    pub datum: String,
    /// Integer encoding; schema 1 requires signed microdegrees.
    pub encoding: String,
    /// Integer units per degree; schema 1 requires one million.
    pub scale_per_degree: i32,
}

/// Exact feature, point, and label-candidate counts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuantizedContextCounts {
    /// Number of decoded features.
    pub features: u64,
    /// Number of coordinate tuples, including polygon closure tuples.
    pub points: u64,
    /// Number of place features carrying a non-empty `name` string.
    pub label_candidates: u64,
}

/// One deterministic layer and its features.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuantizedContextLayer {
    /// Stable layer identity.
    pub id: String,
    /// Manifest layer kind.
    pub kind: String,
    /// Exact retained attribute names in manifest order.
    pub attributes: Vec<String>,
    /// Exact work counts for this layer.
    pub counts: QuantizedContextCounts,
    /// Features in source feature-index order.
    pub features: Vec<QuantizedContextFeature>,
}

/// One source feature after deterministic coordinate quantization and filtering.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuantizedContextFeature {
    /// Zero-based position in the pinned source feature collection.
    pub source_feature_index: u32,
    /// Geometry with signed-microdegree coordinates.
    pub geometry: QuantizedContextGeometry,
    /// Every and only the layer's retained source attributes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, Value>,
}

/// Geometry forms admitted by the schema-1 decoder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "coordinates")]
pub enum QuantizedContextGeometry {
    /// One longitude/latitude tuple.
    Point([i32; 2]),
    /// One line with two or more tuples.
    LineString(Vec<[i32; 2]>),
    /// One or more independent lines.
    MultiLineString(Vec<Vec<[i32; 2]>>),
    /// One or more closed rings, preserving source ring order.
    Polygon(Vec<Vec<[i32; 2]>>),
    /// One or more polygons, preserving source polygon and ring order.
    MultiPolygon(Vec<Vec<Vec<[i32; 2]>>>),
}

/// Stable summary proving a package was decoded under all manifest bounds.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct QuantizedContextDecodeReceipt {
    /// Receipt schema identity.
    pub schema_version: &'static str,
    /// Owning manifest identity.
    pub manifest_id: String,
    /// Exact package SHA-256 already checked before decode.
    pub package_sha256: String,
    /// Exact package byte count.
    pub package_bytes: u64,
    /// Exact decoded feature count.
    pub features: u64,
    /// Exact decoded coordinate-tuple count.
    pub points: u64,
    /// Exact decoded label-candidate count.
    pub label_candidates: u64,
    /// Exact western longitude in signed microdegrees.
    pub west_longitude_microdegrees: i32,
    /// Exact southern latitude in signed microdegrees.
    pub south_latitude_microdegrees: i32,
    /// Exact eastern longitude in signed microdegrees.
    pub east_longitude_microdegrees: i32,
    /// Exact northern latitude in signed microdegrees.
    pub north_latitude_microdegrees: i32,
    /// Schema-1 packages perform no network access.
    pub network_access: bool,
}

/// Parsed package available only after exact-byte and bounded semantic checks.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedQuantizedContextPackage {
    package: QuantizedContextPackageV1,
    receipt: QuantizedContextDecodeReceipt,
}

impl DecodedQuantizedContextPackage {
    /// Fully validated package value.
    #[must_use]
    pub const fn package(&self) -> &QuantizedContextPackageV1 {
        &self.package
    }

    /// Stable count and extent receipt.
    #[must_use]
    pub const fn receipt(&self) -> &QuantizedContextDecodeReceipt {
        &self.receipt
    }
}

#[derive(Deserialize)]
struct PackageVersionProbe {
    schema_version: String,
}

#[derive(Clone, Copy, Debug)]
struct QuantizedBounds {
    west: i32,
    south: i32,
    east: i32,
    north: i32,
}

impl QuantizedBounds {
    const fn empty() -> Self {
        Self {
            west: i32::MAX,
            south: i32::MAX,
            east: i32::MIN,
            north: i32::MIN,
        }
    }

    fn observe(&mut self, point: [i32; 2]) -> Result<(), ContextAdmissionError> {
        let [longitude, latitude] = point;
        if !(-180_000_000..=180_000_000).contains(&longitude) {
            return Err(ContextAdmissionError::InvalidField {
                field: "package.geometry.longitude",
                requirement: "must be within [-180000000, 180000000] signed microdegrees",
            });
        }
        if !(-90_000_000..=90_000_000).contains(&latitude) {
            return Err(ContextAdmissionError::InvalidField {
                field: "package.geometry.latitude",
                requirement: "must be within [-90000000, 90000000] signed microdegrees",
            });
        }
        self.west = self.west.min(longitude);
        self.south = self.south.min(latitude);
        self.east = self.east.max(longitude);
        self.north = self.north.max(latitude);
        Ok(())
    }
}

/// Decodes a size/hash-verified package and checks every declared work bound.
///
/// The function performs no file or network I/O. It rejects future schemas,
/// unknown fields, unsupported geometry/layer combinations, malformed rings,
/// non-contiguous source indices, attribute drift, count drift, and any
/// coordinate outside the exact manifest extent.
pub fn decode_quantized_context_package(
    verified: &VerifiedContextPackage<'_>,
) -> Result<DecodedQuantizedContextPackage, ContextAdmissionError> {
    let admitted = verified.admitted_manifest();
    let manifest = admitted.manifest();
    let package_bytes =
        u64::try_from(verified.bytes().len()).map_err(|_| ContextAdmissionError::InvalidField {
            field: "package.actual_bytes",
            requirement: "count must fit an unsigned 64-bit field",
        })?;
    if package_bytes > HARD_MAX_QUANTIZED_CONTEXT_BYTES {
        return Err(ContextAdmissionError::ResourceLimit {
            resource: "quantized_json.package_bytes",
            declared: package_bytes,
            maximum: HARD_MAX_QUANTIZED_CONTEXT_BYTES,
        });
    }
    if package_bytes > manifest.resources.max_decompressed_bytes {
        return Err(ContextAdmissionError::ResourceLimit {
            resource: "quantized_json.decoded_bytes",
            declared: package_bytes,
            maximum: manifest.resources.max_decompressed_bytes,
        });
    }
    require_equal(
        "package.format_id",
        &manifest.package.format_id,
        QUANTIZED_CONTEXT_FORMAT_ID,
    )?;
    if manifest.package.format_version != QUANTIZED_CONTEXT_FORMAT_VERSION {
        return Err(ContextAdmissionError::UnsupportedValue {
            field: "package.format_version",
            observed: manifest.package.format_version.to_string(),
            supported: QUANTIZED_CONTEXT_FORMAT_VERSION.to_string(),
        });
    }

    let probe: PackageVersionProbe =
        serde_json::from_slice(verified.bytes()).map_err(|source| ContextAdmissionError::Json {
            stage: "quantized context package version",
            source,
        })?;
    if probe.schema_version != QUANTIZED_CONTEXT_PACKAGE_SCHEMA {
        return Err(ContextAdmissionError::UnsupportedSchema {
            found: probe.schema_version,
            supported: QUANTIZED_CONTEXT_PACKAGE_SCHEMA,
        });
    }
    let package: QuantizedContextPackageV1 =
        serde_json::from_slice(verified.bytes()).map_err(|source| ContextAdmissionError::Json {
            stage: "quantized context package",
            source,
        })?;
    validate_identities(&package, manifest)?;
    require_resource(
        "package.declared_features",
        package.counts.features,
        manifest.resources.max_features,
    )?;
    require_resource(
        "package.declared_points",
        package.counts.points,
        manifest.resources.max_points,
    )?;
    require_resource(
        "package.declared_label_candidates",
        package.counts.label_candidates,
        manifest.resources.max_label_candidates,
    )?;

    if package.layers.len() != manifest.layers.len() {
        return Err(ContextAdmissionError::InvalidField {
            field: "package.layers",
            requirement: "must contain exactly the manifest layer count",
        });
    }

    let mut totals = QuantizedContextCounts::default();
    let mut bounds = QuantizedBounds::empty();
    let observed_feature_slots = package.layers.iter().try_fold(0_u64, |sum, layer| {
        let count = u64::try_from(layer.features.len()).map_err(|_| {
            ContextAdmissionError::InvalidField {
                field: "package.layers[].features",
                requirement: "count must fit an unsigned 64-bit field",
            }
        })?;
        sum.checked_add(count)
            .ok_or(ContextAdmissionError::ResourceLimit {
                resource: "package.feature_slots",
                declared: u64::MAX,
                maximum: manifest.resources.max_features,
            })
    })?;
    require_resource(
        "package.feature_slots",
        observed_feature_slots,
        manifest.resources.max_features,
    )?;
    for (layer_index, (layer, declared)) in package.layers.iter().zip(&manifest.layers).enumerate()
    {
        let style_id = manifest.style.layer_order.get(layer_index).ok_or(
            ContextAdmissionError::InvalidField {
                field: "style.layer_order",
                requirement: "must align exactly with package layers",
            },
        )?;
        if layer.id != declared.id || layer.id != *style_id {
            return Err(ContextAdmissionError::InvalidField {
                field: "package.layers[].id",
                requirement: "must equal the manifest and style layer at the same position",
            });
        }
        if layer.kind != declared.kind {
            return Err(ContextAdmissionError::InvalidField {
                field: "package.layers[].kind",
                requirement: "must equal the manifest layer kind",
            });
        }
        if layer.attributes != declared.attributes {
            return Err(ContextAdmissionError::InvalidField {
                field: "package.layers[].attributes",
                requirement: "must equal the exact manifest attribute list and order",
            });
        }
        require_resource(
            "package.layers[].declared_features",
            layer.counts.features,
            manifest.resources.max_features,
        )?;
        require_resource(
            "package.layers[].declared_points",
            layer.counts.points,
            manifest.resources.max_points,
        )?;
        require_resource(
            "package.layers[].declared_label_candidates",
            layer.counts.label_candidates,
            manifest.resources.max_label_candidates,
        )?;
        let observed = validate_layer(layer, &mut bounds)?;
        if observed != layer.counts {
            return Err(ContextAdmissionError::InvalidField {
                field: "package.layers[].counts",
                requirement: "must equal the exact decoded layer counts",
            });
        }
        totals = checked_add_counts(totals, observed)?;
        require_resource(
            "package.features",
            totals.features,
            manifest.resources.max_features,
        )?;
        require_resource(
            "package.points",
            totals.points,
            manifest.resources.max_points,
        )?;
        require_resource(
            "package.label_candidates",
            totals.label_candidates,
            manifest.resources.max_label_candidates,
        )?;
    }

    if totals != package.counts {
        return Err(ContextAdmissionError::InvalidField {
            field: "package.counts",
            requirement: "must equal the sum of exact decoded layer counts",
        });
    }
    require_resource(
        "package.features",
        totals.features,
        manifest.resources.max_features,
    )?;
    require_resource(
        "package.points",
        totals.points,
        manifest.resources.max_points,
    )?;
    require_resource(
        "package.label_candidates",
        totals.label_candidates,
        manifest.resources.max_label_candidates,
    )?;
    if totals.features == 0 || totals.points == 0 {
        return Err(ContextAdmissionError::InvalidField {
            field: "package.counts",
            requirement: "must contain at least one feature and one coordinate tuple",
        });
    }
    validate_exact_bounds(bounds, manifest)?;

    let receipt = QuantizedContextDecodeReceipt {
        schema_version: QUANTIZED_CONTEXT_DECODE_RECEIPT_SCHEMA,
        manifest_id: manifest.manifest_id.clone(),
        package_sha256: manifest.package.sha256.clone(),
        package_bytes,
        features: totals.features,
        points: totals.points,
        label_candidates: totals.label_candidates,
        west_longitude_microdegrees: bounds.west,
        south_latitude_microdegrees: bounds.south,
        east_longitude_microdegrees: bounds.east,
        north_latitude_microdegrees: bounds.north,
        network_access: false,
    };
    Ok(DecodedQuantizedContextPackage { package, receipt })
}

fn validate_identities(
    package: &QuantizedContextPackageV1,
    manifest: &crate::ContextManifestV1,
) -> Result<(), ContextAdmissionError> {
    require_equal(
        "package.manifest_id",
        &package.manifest_id,
        &manifest.manifest_id,
    )?;
    require_equal(
        "package.source_inventory_sha256",
        &package.source_inventory_sha256,
        &manifest.source.snapshot_sha256,
    )?;
    require_equal("package.style.id", &package.style.id, &manifest.style.id)?;
    if package.style.version != manifest.style.version {
        return Err(ContextAdmissionError::InvalidField {
            field: "package.style.version",
            requirement: "must equal the manifest style version",
        });
    }
    require_equal(
        "package.style.definition_sha256",
        &package.style.definition_sha256,
        &manifest.style.definition_sha256,
    )?;
    require_equal(
        "package.build.generator_id",
        &package.build.generator_id,
        &manifest.build.generator_id,
    )?;
    require_equal(
        "package.build.generator_version",
        &package.build.generator_version,
        &manifest.build.generator_version,
    )?;
    require_equal(
        "package.build.parameters_sha256",
        &package.build.parameters_sha256,
        &manifest.build.parameters_sha256,
    )?;
    require_equal(
        "package.coordinates.crs",
        &package.coordinates.crs,
        "EPSG:4326",
    )?;
    require_equal(
        "package.coordinates.axis_order",
        &package.coordinates.axis_order,
        "longitude_latitude",
    )?;
    require_equal(
        "package.coordinates.datum",
        &package.coordinates.datum,
        "WGS84",
    )?;
    require_equal(
        "package.coordinates.encoding",
        &package.coordinates.encoding,
        QUANTIZED_CONTEXT_COORDINATE_ENCODING,
    )?;
    if package.coordinates.scale_per_degree != QUANTIZED_CONTEXT_SCALE_PER_DEGREE {
        return Err(ContextAdmissionError::UnsupportedValue {
            field: "package.coordinates.scale_per_degree",
            observed: package.coordinates.scale_per_degree.to_string(),
            supported: QUANTIZED_CONTEXT_SCALE_PER_DEGREE.to_string(),
        });
    }
    Ok(())
}

fn validate_layer(
    layer: &QuantizedContextLayer,
    bounds: &mut QuantizedBounds,
) -> Result<QuantizedContextCounts, ContextAdmissionError> {
    let declared_attributes = layer
        .attributes
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    if declared_attributes.len() != layer.attributes.len() {
        return Err(ContextAdmissionError::DuplicateValue {
            field: "package.layers[].attributes",
            value: "duplicate attribute".to_owned(),
        });
    }
    let mut counts = QuantizedContextCounts::default();
    for (position, feature) in layer.features.iter().enumerate() {
        let expected_index =
            u32::try_from(position).map_err(|_| ContextAdmissionError::ResourceLimit {
                resource: "package.source_feature_index",
                declared: u64::try_from(position).unwrap_or(u64::MAX),
                maximum: MAX_SOURCE_FEATURE_INDEX,
            })?;
        if feature.source_feature_index != expected_index {
            return Err(ContextAdmissionError::InvalidField {
                field: "package.features[].source_feature_index",
                requirement: "must be contiguous from zero in source order",
            });
        }
        let observed_attributes = feature
            .attributes
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if observed_attributes != declared_attributes {
            return Err(ContextAdmissionError::InvalidField {
                field: "package.features[].attributes",
                requirement: "must contain every and only the layer's retained attributes",
            });
        }
        for value in feature.attributes.values() {
            validate_attribute_value(value)?;
        }
        let points = validate_geometry(&feature.geometry, &layer.kind, bounds)?;
        counts.features =
            counts
                .features
                .checked_add(1)
                .ok_or(ContextAdmissionError::ResourceLimit {
                    resource: "package.features",
                    declared: u64::MAX,
                    maximum: u64::MAX - 1,
                })?;
        counts.points =
            counts
                .points
                .checked_add(points)
                .ok_or(ContextAdmissionError::ResourceLimit {
                    resource: "package.points",
                    declared: u64::MAX,
                    maximum: u64::MAX - 1,
                })?;
        if layer.kind == "place" && is_label_candidate(feature) {
            counts.label_candidates = counts.label_candidates.checked_add(1).ok_or(
                ContextAdmissionError::ResourceLimit {
                    resource: "package.label_candidates",
                    declared: u64::MAX,
                    maximum: u64::MAX - 1,
                },
            )?;
        }
    }
    Ok(counts)
}

fn validate_attribute_value(value: &Value) -> Result<(), ContextAdmissionError> {
    match value {
        Value::String(text)
            if !text.is_empty()
                && text.len() <= MAX_ATTRIBUTE_TEXT_BYTES
                && text.trim() == text
                && !text.chars().any(char::is_control) =>
        {
            Ok(())
        }
        Value::Number(_) => Ok(()),
        _ => Err(ContextAdmissionError::InvalidField {
            field: "package.features[].attributes[]",
            requirement: "must be a bounded non-control string or finite JSON number",
        }),
    }
}

fn is_label_candidate(feature: &QuantizedContextFeature) -> bool {
    matches!(feature.attributes.get("name"), Some(Value::String(name)) if !name.is_empty())
}

fn validate_geometry(
    geometry: &QuantizedContextGeometry,
    layer_kind: &str,
    bounds: &mut QuantizedBounds,
) -> Result<u64, ContextAdmissionError> {
    match geometry {
        QuantizedContextGeometry::Point(point) if layer_kind == "place" => {
            bounds.observe(*point)?;
            Ok(1)
        }
        QuantizedContextGeometry::LineString(line)
            if matches!(layer_kind, "coastline" | "administrative_boundary") =>
        {
            validate_line(line, bounds)
        }
        QuantizedContextGeometry::MultiLineString(lines)
            if matches!(layer_kind, "coastline" | "administrative_boundary") =>
        {
            if lines.is_empty() {
                return geometry_shape_error();
            }
            checked_sum(lines.iter().map(|line| validate_line(line, bounds)))
        }
        QuantizedContextGeometry::Polygon(rings) if matches!(layer_kind, "land" | "water") => {
            validate_polygon(rings, bounds)
        }
        QuantizedContextGeometry::MultiPolygon(polygons)
            if matches!(layer_kind, "land" | "water") =>
        {
            if polygons.is_empty() {
                return geometry_shape_error();
            }
            checked_sum(
                polygons
                    .iter()
                    .map(|polygon| validate_polygon(polygon, bounds)),
            )
        }
        _ => Err(ContextAdmissionError::UnsupportedValue {
            field: "package.features[].geometry",
            observed: geometry.type_name().to_owned(),
            supported: supported_geometry(layer_kind).to_owned(),
        }),
    }
}

impl QuantizedContextGeometry {
    const fn type_name(&self) -> &'static str {
        match self {
            Self::Point(_) => "Point",
            Self::LineString(_) => "LineString",
            Self::MultiLineString(_) => "MultiLineString",
            Self::Polygon(_) => "Polygon",
            Self::MultiPolygon(_) => "MultiPolygon",
        }
    }
}

fn supported_geometry(layer_kind: &str) -> &'static str {
    match layer_kind {
        "place" => "Point",
        "coastline" | "administrative_boundary" => "LineString|MultiLineString",
        "land" | "water" => "Polygon|MultiPolygon",
        _ => "no geometry for unsupported layer kind",
    }
}

fn validate_line(
    line: &[[i32; 2]],
    bounds: &mut QuantizedBounds,
) -> Result<u64, ContextAdmissionError> {
    if line.len() < 2 || line.windows(2).all(|pair| pair[0] == pair[1]) {
        return geometry_shape_error();
    }
    for point in line {
        bounds.observe(*point)?;
    }
    u64::try_from(line.len()).map_err(|_| ContextAdmissionError::InvalidField {
        field: "package.geometry.points",
        requirement: "count must fit an unsigned 64-bit field",
    })
}

fn validate_polygon(
    rings: &[Vec<[i32; 2]>],
    bounds: &mut QuantizedBounds,
) -> Result<u64, ContextAdmissionError> {
    if rings.is_empty() {
        return geometry_shape_error();
    }
    checked_sum(rings.iter().map(|ring| {
        if ring.len() < 4 || ring.first() != ring.last() {
            return geometry_shape_error();
        }
        let distinct = ring[..ring.len() - 1].iter().collect::<BTreeSet<_>>();
        if distinct.len() < 3 {
            return geometry_shape_error();
        }
        for point in ring {
            bounds.observe(*point)?;
        }
        u64::try_from(ring.len()).map_err(|_| ContextAdmissionError::InvalidField {
            field: "package.geometry.points",
            requirement: "count must fit an unsigned 64-bit field",
        })
    }))
}

fn geometry_shape_error<T>() -> Result<T, ContextAdmissionError> {
    Err(ContextAdmissionError::InvalidField {
        field: "package.features[].geometry",
        requirement: "must contain nondegenerate lines or closed nondegenerate polygon rings",
    })
}

fn checked_sum(
    mut values: impl Iterator<Item = Result<u64, ContextAdmissionError>>,
) -> Result<u64, ContextAdmissionError> {
    values.try_fold(0_u64, |sum, value| {
        sum.checked_add(value?)
            .ok_or(ContextAdmissionError::ResourceLimit {
                resource: "package.points",
                declared: u64::MAX,
                maximum: u64::MAX - 1,
            })
    })
}

fn checked_add_counts(
    left: QuantizedContextCounts,
    right: QuantizedContextCounts,
) -> Result<QuantizedContextCounts, ContextAdmissionError> {
    Ok(QuantizedContextCounts {
        features: left.features.checked_add(right.features).ok_or(
            ContextAdmissionError::ResourceLimit {
                resource: "package.features",
                declared: u64::MAX,
                maximum: u64::MAX - 1,
            },
        )?,
        points: left.points.checked_add(right.points).ok_or(
            ContextAdmissionError::ResourceLimit {
                resource: "package.points",
                declared: u64::MAX,
                maximum: u64::MAX - 1,
            },
        )?,
        label_candidates: left
            .label_candidates
            .checked_add(right.label_candidates)
            .ok_or(ContextAdmissionError::ResourceLimit {
                resource: "package.label_candidates",
                declared: u64::MAX,
                maximum: u64::MAX - 1,
            })?,
    })
}

fn validate_exact_bounds(
    observed: QuantizedBounds,
    manifest: &crate::ContextManifestV1,
) -> Result<(), ContextAdmissionError> {
    let expected = QuantizedBounds {
        west: manifest_bound_to_microdegrees(manifest.spatial.bounds.west_longitude_deg)?,
        south: manifest_bound_to_microdegrees(manifest.spatial.bounds.south_latitude_deg)?,
        east: manifest_bound_to_microdegrees(manifest.spatial.bounds.east_longitude_deg)?,
        north: manifest_bound_to_microdegrees(manifest.spatial.bounds.north_latitude_deg)?,
    };
    if observed.west != expected.west
        || observed.south != expected.south
        || observed.east != expected.east
        || observed.north != expected.north
    {
        return Err(ContextAdmissionError::InvalidField {
            field: "spatial.bounds",
            requirement: "must equal the exact extrema of decoded signed-microdegree coordinates",
        });
    }
    Ok(())
}

fn manifest_bound_to_microdegrees(value: f64) -> Result<i32, ContextAdmissionError> {
    let scaled = value * f64::from(QUANTIZED_CONTEXT_SCALE_PER_DEGREE);
    let rounded = scaled.round();
    if !scaled.is_finite()
        || (scaled - rounded).abs() > 0.000_001
        || rounded < f64::from(i32::MIN)
        || rounded > f64::from(i32::MAX)
    {
        return Err(ContextAdmissionError::InvalidField {
            field: "spatial.bounds",
            requirement: "must be exactly representable as signed microdegrees",
        });
    }
    #[allow(clippy::cast_possible_truncation)]
    Ok(rounded as i32)
}

fn require_equal(
    field: &'static str,
    observed: &str,
    expected: &str,
) -> Result<(), ContextAdmissionError> {
    if observed != expected {
        return Err(ContextAdmissionError::UnsupportedValue {
            field,
            observed: observed.to_owned(),
            supported: expected.to_owned(),
        });
    }
    Ok(())
}

fn require_resource(
    resource: &'static str,
    declared: u64,
    maximum: u64,
) -> Result<(), ContextAdmissionError> {
    if declared > maximum {
        return Err(ContextAdmissionError::ResourceLimit {
            resource,
            declared,
            maximum,
        });
    }
    Ok(())
}
