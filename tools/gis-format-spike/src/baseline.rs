//! Current quantized-JSON baseline helpers.

use std::path::Path;

use eew_map_context::{
    CONTEXT_MANIFEST_SCHEMA, ContextAdmissionLimits, ContextAdmissionPolicy, ContextBounds,
    ContextBuildManifest, ContextLayerManifest, ContextManifestV1, ContextPackageLocation,
    ContextPackageManifest, ContextResourceManifest, ContextRightsManifest, ContextSourceManifest,
    ContextSpatialManifest, ContextStyleManifest, HARD_MAX_CONTEXT_MANIFEST_BYTES,
    QUANTIZED_CONTEXT_COORDINATE_ENCODING, QUANTIZED_CONTEXT_FORMAT_ID,
    QUANTIZED_CONTEXT_FORMAT_VERSION, QUANTIZED_CONTEXT_PACKAGE_SCHEMA,
    QUANTIZED_CONTEXT_SCALE_PER_DEGREE, QuantizedContextBuildIdentity,
    QuantizedContextCoordinateProfile, QuantizedContextCounts, QuantizedContextFeature,
    QuantizedContextGeometry, QuantizedContextLayer, QuantizedContextPackageV1,
    QuantizedContextStyleIdentity, admit_context_manifest, decode_quantized_context_package,
    verify_context_package_bytes, verify_context_style_bytes,
};
use geo_types::Geometry;

use crate::fixture::synthetic_features;
use crate::model::{LogicalFeature, Query, QueryReceipt, intersects};
use crate::preflight::sha256;
use crate::{MAX_FEATURES_PER_ITEM, MAX_PACKAGE_BYTES, MAX_POINTS_PER_ITEM};

const STYLE_ID: &str = "eew.context.muted";
const FIXED_UTC: &str = "2026-08-24T00:00:00Z";
const SYNTHETIC_STYLE: &[u8] = br#"{"schema_version":"eew.context.style/1","id":"eew.context.muted","version":1,"layer_order":["polygons","lines","points"]}"#;

/// Exact admitted baseline bytes plus their format-neutral decoded features.
#[derive(Clone, Debug)]
pub struct BaselineBundle {
    /// Exact manifest bytes.
    pub manifest_bytes: Vec<u8>,
    /// Exact package bytes.
    pub package_bytes: Vec<u8>,
    /// Exact style bytes.
    pub style_bytes: Vec<u8>,
    /// Features produced only after the public admission and decoder gates.
    pub features: Vec<LogicalFeature>,
}

/// Loads the checked-in baseline through the production admission boundary.
pub fn load_files(
    package_path: &Path,
    manifest_path: &Path,
    style_path: &Path,
) -> anyhow::Result<BaselineBundle> {
    let package_bytes = std::fs::read(package_path)?;
    let manifest_bytes = std::fs::read(manifest_path)?;
    let style_bytes = std::fs::read(style_path)?;
    admit_bytes(manifest_bytes, package_bytes, style_bytes)
}

/// Builds the exact registered synthetic baseline and re-admits its bytes.
pub fn synthetic_bundle() -> anyhow::Result<BaselineBundle> {
    let features = synthetic_features()?;
    let style_bytes = SYNTHETIC_STYLE.to_vec();
    let style_sha256 = sha256(&style_bytes);
    let source_sha256 = crate::fixture::synthetic_receipt()?.semantic_sha256;
    let parameters_sha256 = sha256(b"EXP-0006 synthetic quantized JSON build recipe v1");

    let mut layers = Vec::new();
    for (id, kind, logical_layer) in [
        ("polygons", "land", "polygon"),
        ("lines", "administrative_boundary", "line"),
        ("points", "place", "point"),
    ] {
        let selected: Vec<&LogicalFeature> = features
            .iter()
            .filter(|feature| feature.layer == logical_layer)
            .collect();
        let mut encoded = Vec::with_capacity(selected.len());
        let mut points = 0_u64;
        for (position, feature) in selected.into_iter().enumerate() {
            points = points
                .checked_add(u64::try_from(feature.point_count())?)
                .ok_or_else(|| anyhow::anyhow!("synthetic point count overflow"))?;
            encoded.push(QuantizedContextFeature {
                source_feature_index: u32::try_from(position)?,
                geometry: quantize_geometry(&feature.geometry)?,
                attributes: feature
                    .attributes
                    .iter()
                    .map(|(key, value)| (key.clone(), serde_json::Value::String(value.clone())))
                    .collect(),
            });
        }
        layers.push(QuantizedContextLayer {
            id: id.to_owned(),
            kind: kind.to_owned(),
            attributes: vec![
                "display_class".to_owned(),
                "id".to_owned(),
                "kind".to_owned(),
                "zoom".to_owned(),
            ],
            counts: QuantizedContextCounts {
                features: u64::try_from(encoded.len())?,
                points,
                label_candidates: 0,
            },
            features: encoded,
        });
    }
    let counts = sum_counts(&layers)?;
    let package = QuantizedContextPackageV1 {
        schema_version: QUANTIZED_CONTEXT_PACKAGE_SCHEMA.to_owned(),
        manifest_id: "exp-0006-synthetic-context-v1".to_owned(),
        source_inventory_sha256: source_sha256.clone(),
        style: QuantizedContextStyleIdentity {
            id: STYLE_ID.to_owned(),
            version: 1,
            definition_sha256: style_sha256.clone(),
        },
        build: QuantizedContextBuildIdentity {
            generator_id: "eew.gis-format-spike".to_owned(),
            generator_version: "exp-0006-v1".to_owned(),
            parameters_sha256: parameters_sha256.clone(),
        },
        coordinates: QuantizedContextCoordinateProfile {
            crs: "EPSG:4326".to_owned(),
            axis_order: "longitude_latitude".to_owned(),
            datum: "WGS84".to_owned(),
            encoding: QUANTIZED_CONTEXT_COORDINATE_ENCODING.to_owned(),
            scale_per_degree: QUANTIZED_CONTEXT_SCALE_PER_DEGREE,
        },
        counts,
        layers,
    };
    let package_bytes = serde_json::to_vec(&package)?;
    let bounds = quantized_bounds(&package)?;
    let package_len = u64::try_from(package_bytes.len())?;
    let manifest = ContextManifestV1 {
        schema_version: CONTEXT_MANIFEST_SCHEMA.to_owned(),
        manifest_id: package.manifest_id.clone(),
        source: ContextSourceManifest {
            id: "exp-0006-project-synthetic".to_owned(),
            name: "EXP-0006 project-authored synthetic GIS fixture".to_owned(),
            data_version: "1".to_owned(),
            snapshot_sha256: source_sha256,
            canonical_url: "https://github.com/wellivea1/seismic-code".to_owned(),
            retrieved_at_utc: FIXED_UTC.to_owned(),
            rights: ContextRightsManifest {
                license_expression: "GPL-3.0-only".to_owned(),
                terms_url: "https://www.gnu.org/licenses/gpl-3.0.html".to_owned(),
                attribution: "Project-authored deterministic synthetic test fixture.".to_owned(),
                redistribution: "allowed".to_owned(),
                cache: "allowed".to_owned(),
                notice: "Synthetic coordinates are not geographic claims or scientific evidence."
                    .to_owned(),
            },
            citations: vec!["EXP-0006 registered synthetic fixture".to_owned()],
        },
        style: ContextStyleManifest {
            id: STYLE_ID.to_owned(),
            version: 1,
            definition_sha256: style_sha256,
            layer_order: vec![
                "polygons".to_owned(),
                "lines".to_owned(),
                "points".to_owned(),
            ],
        },
        package: ContextPackageManifest {
            format_id: QUANTIZED_CONTEXT_FORMAT_ID.to_owned(),
            format_version: QUANTIZED_CONTEXT_FORMAT_VERSION,
            location: ContextPackageLocation {
                kind: "bundled_file".to_owned(),
                relative_path: "synthetic-context-v1.json".to_owned(),
            },
            sha256: sha256(&package_bytes),
            bytes: package_len,
            compression: "none".to_owned(),
        },
        spatial: ContextSpatialManifest {
            crs: "EPSG:4326".to_owned(),
            axis_order: "longitude_latitude".to_owned(),
            datum: "WGS84".to_owned(),
            bounds,
            antimeridian: "no_wrap".to_owned(),
            tile_matrix: "none".to_owned(),
            min_zoom: crate::fixture::MIN_ZOOM,
            max_zoom: crate::fixture::MAX_ZOOM,
        },
        layers: vec![
            layer_manifest("polygons", "land"),
            layer_manifest("lines", "administrative_boundary"),
            layer_manifest("points", "place"),
        ],
        resources: ContextResourceManifest {
            max_package_bytes: package_len,
            max_decompressed_bytes: package_len,
            max_features: counts.features,
            max_points: counts.points,
            max_label_candidates: 0,
            max_storage_bytes: package_len,
            max_network_requests: 0,
            max_network_bytes: 0,
        },
        build: ContextBuildManifest {
            generator_id: package.build.generator_id,
            generator_version: package.build.generator_version,
            generated_at_utc: FIXED_UTC.to_owned(),
            parameters_sha256,
        },
        known_limitations: vec![
            "Project-authored deterministic stress data; it proves no real-world cartographic need."
                .to_owned(),
        ],
    };
    let manifest_bytes = serde_json::to_vec(&manifest)?;
    admit_bytes(manifest_bytes, package_bytes, style_bytes)
}

fn admit_bytes(
    manifest_bytes: Vec<u8>,
    package_bytes: Vec<u8>,
    style_bytes: Vec<u8>,
) -> anyhow::Result<BaselineBundle> {
    let limits = ContextAdmissionLimits::new(
        HARD_MAX_CONTEXT_MANIFEST_BYTES,
        u64::try_from(MAX_PACKAGE_BYTES)?,
        u64::try_from(MAX_PACKAGE_BYTES)?,
        u64::try_from(MAX_FEATURES_PER_ITEM)?,
        u64::try_from(MAX_POINTS_PER_ITEM)?,
        u64::try_from(MAX_FEATURES_PER_ITEM)?,
        u64::try_from(MAX_PACKAGE_BYTES)?,
    )?;
    let policy = ContextAdmissionPolicy::new(
        QUANTIZED_CONTEXT_FORMAT_ID,
        QUANTIZED_CONTEXT_FORMAT_VERSION,
        STYLE_ID,
        1,
        limits,
    )?;
    let admitted = admit_context_manifest(&manifest_bytes, &policy)?;
    let _verified_style = verify_context_style_bytes(&admitted, &style_bytes)?;
    let verified = verify_context_package_bytes(&admitted, &package_bytes)?;
    let decoded = decode_quantized_context_package(&verified)?;
    let features = crate::fixture::real_features(decoded.package())?;
    Ok(BaselineBundle {
        manifest_bytes,
        package_bytes,
        style_bytes,
        features,
    })
}

fn layer_manifest(id: &str, kind: &str) -> ContextLayerManifest {
    ContextLayerManifest {
        id: id.to_owned(),
        kind: kind.to_owned(),
        min_zoom: crate::fixture::MIN_ZOOM,
        max_zoom: crate::fixture::MAX_ZOOM,
        attributes: vec![
            "display_class".to_owned(),
            "id".to_owned(),
            "kind".to_owned(),
            "zoom".to_owned(),
        ],
    }
}

fn sum_counts(layers: &[QuantizedContextLayer]) -> anyhow::Result<QuantizedContextCounts> {
    layers
        .iter()
        .try_fold(QuantizedContextCounts::default(), |sum, layer| {
            Ok(QuantizedContextCounts {
                features: sum
                    .features
                    .checked_add(layer.counts.features)
                    .ok_or_else(|| anyhow::anyhow!("feature count overflow"))?,
                points: sum
                    .points
                    .checked_add(layer.counts.points)
                    .ok_or_else(|| anyhow::anyhow!("point count overflow"))?,
                label_candidates: sum
                    .label_candidates
                    .checked_add(layer.counts.label_candidates)
                    .ok_or_else(|| anyhow::anyhow!("label count overflow"))?,
            })
        })
}

fn quantize_geometry(geometry: &Geometry<f64>) -> anyhow::Result<QuantizedContextGeometry> {
    let point = |coordinate: geo_types::Coord<f64>| -> anyhow::Result<[i32; 2]> {
        let longitude = (coordinate.x * f64::from(QUANTIZED_CONTEXT_SCALE_PER_DEGREE)).round();
        let latitude = (coordinate.y * f64::from(QUANTIZED_CONTEXT_SCALE_PER_DEGREE)).round();
        if !longitude.is_finite() || !latitude.is_finite() {
            anyhow::bail!("non-finite synthetic coordinate")
        }
        Ok([longitude as i32, latitude as i32])
    };
    match geometry {
        Geometry::Point(value) => Ok(QuantizedContextGeometry::Point(point(value.0)?)),
        Geometry::LineString(value) => Ok(QuantizedContextGeometry::LineString(
            value
                .0
                .iter()
                .copied()
                .map(point)
                .collect::<Result<_, _>>()?,
        )),
        Geometry::Polygon(value) => {
            let mut rings = Vec::with_capacity(1 + value.interiors().len());
            rings.push(
                value
                    .exterior()
                    .0
                    .iter()
                    .copied()
                    .map(point)
                    .collect::<Result<_, _>>()?,
            );
            for ring in value.interiors() {
                rings.push(
                    ring.0
                        .iter()
                        .copied()
                        .map(point)
                        .collect::<Result<_, _>>()?,
                );
            }
            Ok(QuantizedContextGeometry::Polygon(rings))
        }
        _ => anyhow::bail!("synthetic baseline contains an unsupported geometry"),
    }
}

fn quantized_bounds(package: &QuantizedContextPackageV1) -> anyhow::Result<ContextBounds> {
    let mut west = i32::MAX;
    let mut south = i32::MAX;
    let mut east = i32::MIN;
    let mut north = i32::MIN;
    for layer in &package.layers {
        for feature in &layer.features {
            visit_quantized(&feature.geometry, &mut |[x, y]| {
                west = west.min(x);
                south = south.min(y);
                east = east.max(x);
                north = north.max(y);
            });
        }
    }
    if west == i32::MAX {
        anyhow::bail!("synthetic package is empty")
    }
    let scale = f64::from(QUANTIZED_CONTEXT_SCALE_PER_DEGREE);
    Ok(ContextBounds {
        west_longitude_deg: f64::from(west) / scale,
        south_latitude_deg: f64::from(south) / scale,
        east_longitude_deg: f64::from(east) / scale,
        north_latitude_deg: f64::from(north) / scale,
    })
}

fn visit_quantized(geometry: &QuantizedContextGeometry, visitor: &mut impl FnMut([i32; 2])) {
    match geometry {
        QuantizedContextGeometry::Point(point) => visitor(*point),
        QuantizedContextGeometry::LineString(line) => line.iter().copied().for_each(visitor),
        QuantizedContextGeometry::MultiLineString(lines)
        | QuantizedContextGeometry::Polygon(lines) => {
            for line in lines {
                line.iter().copied().for_each(&mut *visitor);
            }
        }
        QuantizedContextGeometry::MultiPolygon(polygons) => {
            for polygon in polygons {
                for ring in polygon {
                    ring.iter().copied().for_each(&mut *visitor);
                }
            }
        }
    }
}

/// Selects the format-neutral features intersecting one query.
pub fn query(features: &[LogicalFeature], query: Query) -> anyhow::Result<QueryReceipt> {
    let rect = query.rect();
    let selected: Vec<LogicalFeature> = features
        .iter()
        .filter(|feature| feature.zoom.is_none_or(|zoom| zoom == query.zoom))
        .filter(|feature| {
            feature
                .envelope()
                .is_some_and(|bounds| intersects(bounds, rect))
        })
        .cloned()
        .collect();
    QueryReceipt::from_features(query, &selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_baseline_passes_production_admission() -> anyhow::Result<()> {
        let bundle = synthetic_bundle()?;
        assert_eq!(bundle.features.len(), 32_640);
        assert!(
            bundle.package_bytes.len()
                <= eew_map_context::HARD_MAX_QUANTIZED_CONTEXT_BYTES as usize
        );
        Ok(())
    }
}
