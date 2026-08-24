//! Deterministic exact and synthetic fixture construction.

use std::collections::BTreeMap;

use eew_map_context::{QuantizedContextGeometry, QuantizedContextPackageV1};
use geo_types::{Coord, Geometry, LineString, Point, Polygon, Rect};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::model::{LogicalFeature, Query};

/// Registered synthetic fixture identity.
pub const SYNTHETIC_FIXTURE_SCHEMA: &str = "eew.gis3.synthetic-detailed-context/1";
/// Exact base tile west/east range at zoom 6.
pub const BASE_X_MIN: u32 = 10;
/// Inclusive base tile east edge at zoom 6.
pub const BASE_X_MAX: u32 = 11;
/// Exact base tile north/south range at zoom 6.
pub const BASE_Y_MIN: u32 = 24;
/// Inclusive base tile south edge at zoom 6.
pub const BASE_Y_MAX: u32 = 25;
/// First registered zoom.
pub const MIN_ZOOM: u8 = 6;
/// Last registered zoom.
pub const MAX_ZOOM: u8 = 9;
/// MVT extent used by every synthetic tile.
pub const TILE_EXTENT: u32 = 4096;

/// One exact tile and its logical features.
#[derive(Clone, Debug)]
pub struct LogicalTile {
    /// Zoom.
    pub zoom: u8,
    /// Tile column.
    pub x: u32,
    /// Tile row.
    pub y: u32,
    /// Stable ordered features wholly inside this tile.
    pub features: Vec<LogicalFeature>,
}

/// Stable value-free summary of a generated fixture.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureReceipt {
    /// Fixture schema.
    pub schema_version: String,
    /// Tile count.
    pub tiles: u64,
    /// Feature count.
    pub features: u64,
    /// Coordinate count.
    pub points: u64,
    /// Query count.
    pub queries: u64,
    /// SHA-256 over canonical logical content and queries.
    pub semantic_sha256: String,
}

/// Generates the registered 340-tile, 32,640-feature synthetic fixture.
pub fn synthetic_tiles() -> anyhow::Result<Vec<LogicalTile>> {
    let mut tiles = Vec::with_capacity(340);
    for zoom in MIN_ZOOM..=MAX_ZOOM {
        let factor = 1_u32 << u32::from(zoom - MIN_ZOOM);
        let x_start = BASE_X_MIN * factor;
        let x_end = (BASE_X_MAX + 1) * factor;
        let y_start = BASE_Y_MIN * factor;
        let y_end = (BASE_Y_MAX + 1) * factor;
        for x in x_start..x_end {
            for y in y_start..y_end {
                tiles.push(LogicalTile {
                    zoom,
                    x,
                    y,
                    features: tile_features(zoom, x, y)?,
                });
            }
        }
    }
    Ok(tiles)
}

/// Flattens the registered synthetic fixture in tile/feature order.
pub fn synthetic_features() -> anyhow::Result<Vec<LogicalFeature>> {
    Ok(synthetic_tiles()?
        .into_iter()
        .flat_map(|tile| tile.features)
        .collect())
}

/// Generates the frozen 256-query sequence.
pub fn registered_queries() -> anyhow::Result<Vec<Query>> {
    let extent = registered_extent();
    let mut queries = Vec::with_capacity(256);
    for zoom in MIN_ZOOM..=MAX_ZOOM {
        let factor = 1_u32 << u32::from(zoom - MIN_ZOOM);
        let tile_width = (extent.max().x - extent.min().x) / f64::from(2 * factor);
        let tile_height = (extent.max().y - extent.min().y) / f64::from(2 * factor);
        for width_tiles in [0.75_f64, 1.0, 1.5, 2.0] {
            for row in 0_u8..4 {
                for column in 0_u8..4 {
                    let centre_x = extent.min().x
                        + (f64::from(column) + 0.5) * (extent.max().x - extent.min().x) / 4.0;
                    let centre_y = extent.min().y
                        + (f64::from(row) + 0.5) * (extent.max().y - extent.min().y) / 4.0;
                    let half_width = width_tiles * tile_width / 2.0;
                    let half_height = width_tiles * tile_height / 2.0;
                    let raw_west = centre_x - half_width;
                    let raw_east = centre_x + half_width;
                    let raw_south = centre_y - half_height;
                    let raw_north = centre_y + half_height;
                    let west = raw_west.max(extent.min().x);
                    let east = raw_east.min(extent.max().x);
                    let south = raw_south.max(extent.min().y);
                    let north = raw_north.min(extent.max().y);
                    queries.push(Query {
                        index: u16::try_from(queries.len())?,
                        zoom,
                        west,
                        south,
                        east,
                        north,
                        clamped: west != raw_west
                            || east != raw_east
                            || south != raw_south
                            || north != raw_north,
                    });
                }
            }
        }
    }
    Ok(queries)
}

/// Computes the stable fixture receipt.
pub fn synthetic_receipt() -> anyhow::Result<FixtureReceipt> {
    let tiles = synthetic_tiles()?;
    let queries = registered_queries()?;
    let mut hasher = Sha256::new();
    let mut feature_count = 0_u64;
    let mut point_count = 0_u64;
    for tile in &tiles {
        hasher.update([tile.zoom]);
        hasher.update(tile.x.to_le_bytes());
        hasher.update(tile.y.to_le_bytes());
        for feature in &tile.features {
            hasher.update(serde_json::to_vec(feature)?);
            feature_count = feature_count
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("feature count overflow"))?;
            point_count = point_count
                .checked_add(u64::try_from(feature.point_count())?)
                .ok_or_else(|| anyhow::anyhow!("point count overflow"))?;
        }
    }
    for query in &queries {
        hasher.update(serde_json::to_vec(query)?);
    }
    Ok(FixtureReceipt {
        schema_version: SYNTHETIC_FIXTURE_SCHEMA.to_owned(),
        tiles: u64::try_from(tiles.len())?,
        features: feature_count,
        points: point_count,
        queries: u64::try_from(queries.len())?,
        semantic_sha256: hex::encode(hasher.finalize()),
    })
}

/// Converts the exact bundled package into format-neutral features.
pub fn real_features(package: &QuantizedContextPackageV1) -> anyhow::Result<Vec<LogicalFeature>> {
    let mut features = Vec::with_capacity(usize::try_from(package.counts.features)?);
    for layer in &package.layers {
        for feature in &layer.features {
            let fallback_id = format!("{}/{}", layer.id, feature.source_feature_index);
            let mut attributes = BTreeMap::new();
            for (key, value) in &feature.attributes {
                attributes.insert(key.clone(), canonical_attribute(value)?);
            }
            let id = attributes.get("id").cloned().unwrap_or(fallback_id);
            let logical_layer = attributes
                .get("kind")
                .cloned()
                .unwrap_or_else(|| layer.id.clone());
            let zoom = attributes
                .get("zoom")
                .map(|value| value.parse::<u8>())
                .transpose()?;
            let display_class = attributes
                .get("display_class")
                .map(|value| value.parse::<u8>())
                .transpose()?
                .unwrap_or(0);
            features.push(LogicalFeature {
                id,
                layer: logical_layer,
                zoom,
                display_class,
                geometry: quantized_geometry(&feature.geometry),
                attributes,
            });
        }
    }
    Ok(features)
}

/// Geographic bounds of one Web Mercator tile.
#[must_use]
pub fn tile_bounds(zoom: u8, x: u32, y: u32) -> Rect<f64> {
    let scale = f64::from(1_u32 << u32::from(zoom));
    let west = f64::from(x) / scale * 360.0 - 180.0;
    let east = f64::from(x + 1) / scale * 360.0 - 180.0;
    let north = mercator_y_to_lat(f64::from(y) / scale);
    let south = mercator_y_to_lat(f64::from(y + 1) / scale);
    Rect::new(Coord { x: west, y: south }, Coord { x: east, y: north })
}

/// Converts longitude/latitude to tile-local coordinates.
#[must_use]
pub fn to_tile_local(zoom: u8, x: u32, y: u32, coordinate: Coord<f64>) -> Coord<f64> {
    let scale = f64::from(1_u32 << u32::from(zoom));
    let world_x = (coordinate.x + 180.0) / 360.0 * scale;
    let latitude = coordinate
        .y
        .clamp(-85.051_128_78, 85.051_128_78)
        .to_radians();
    let world_y = (1.0 - latitude.tan().asinh() / std::f64::consts::PI) / 2.0 * scale;
    Coord {
        x: (world_x - f64::from(x)) * f64::from(TILE_EXTENT),
        y: (world_y - f64::from(y)) * f64::from(TILE_EXTENT),
    }
}

/// Converts tile-local coordinates back to longitude/latitude.
#[must_use]
pub fn from_tile_local(zoom: u8, x: u32, y: u32, coordinate: Coord<f64>) -> Coord<f64> {
    let scale = f64::from(1_u32 << u32::from(zoom));
    let world_x = f64::from(x) + coordinate.x / f64::from(TILE_EXTENT);
    let world_y = f64::from(y) + coordinate.y / f64::from(TILE_EXTENT);
    Coord {
        x: world_x / scale * 360.0 - 180.0,
        y: mercator_y_to_lat(world_y / scale),
    }
}

fn registered_extent() -> Rect<f64> {
    let north_west = tile_bounds(MIN_ZOOM, BASE_X_MIN, BASE_Y_MIN);
    let south_east = tile_bounds(MIN_ZOOM, BASE_X_MAX, BASE_Y_MAX);
    Rect::new(
        Coord {
            x: north_west.min().x,
            y: south_east.min().y,
        },
        Coord {
            x: south_east.max().x,
            y: north_west.max().y,
        },
    )
}

fn tile_features(zoom: u8, x: u32, y: u32) -> anyhow::Result<Vec<LogicalFeature>> {
    let bounds = tile_bounds(zoom, x, y);
    let width = bounds.max().x - bounds.min().x;
    let height = bounds.max().y - bounds.min().y;
    let mut features = Vec::with_capacity(96);
    for index in 0_u8..32 {
        let fraction_x = f64::from((u16::from(index) * 37 + 17) % 257) / 257.0;
        let fraction_y = f64::from((u16::from(index) * 61 + 23) % 509) / 509.0;
        let centre = Coord {
            x: bounds.min().x + (0.1 + 0.8 * fraction_x) * width,
            y: bounds.min().y + (0.1 + 0.8 * fraction_y) * height,
        };
        let class = index % 8;
        features.push(feature(
            zoom,
            x,
            y,
            "point",
            index,
            class,
            Geometry::Point(Point::from(centre)),
        ));
        let dx = width * 0.025;
        let dy = height * 0.025;
        features.push(feature(
            zoom,
            x,
            y,
            "line",
            index,
            class,
            Geometry::LineString(LineString::from(vec![
                (centre.x - dx, centre.y - dy),
                (centre.x - dx / 3.0, centre.y + dy),
                (centre.x + dx / 3.0, centre.y - dy),
                (centre.x + dx, centre.y + dy),
            ])),
        ));
        features.push(feature(
            zoom,
            x,
            y,
            "polygon",
            index,
            class,
            Geometry::Polygon(Polygon::new(
                LineString::from(vec![
                    (centre.x - dx, centre.y - dy),
                    (centre.x + dx, centre.y - dy),
                    (centre.x + dx, centre.y + dy),
                    (centre.x - dx, centre.y + dy),
                    (centre.x - dx, centre.y - dy),
                ]),
                Vec::new(),
            )),
        ));
    }
    if features.len() != 96 {
        anyhow::bail!("synthetic tile feature count drifted");
    }
    Ok(features)
}

fn feature(
    zoom: u8,
    x: u32,
    y: u32,
    kind: &str,
    index: u8,
    class: u8,
    geometry: Geometry<f64>,
) -> LogicalFeature {
    let id = format!("{zoom}/{x}/{y}/{kind}/{index}");
    LogicalFeature {
        id: id.clone(),
        layer: kind.to_owned(),
        zoom: Some(zoom),
        display_class: class,
        geometry,
        attributes: BTreeMap::from([
            ("id".to_owned(), id),
            ("kind".to_owned(), kind.to_owned()),
            ("zoom".to_owned(), zoom.to_string()),
            ("display_class".to_owned(), class.to_string()),
        ]),
    }
}

fn canonical_attribute(value: &serde_json::Value) -> anyhow::Result<String> {
    match value {
        serde_json::Value::String(text) => Ok(text.clone()),
        serde_json::Value::Number(number) => Ok(number.to_string()),
        serde_json::Value::Bool(value) => Ok(value.to_string()),
        _ => anyhow::bail!("context attribute is not a retained scalar"),
    }
}

fn quantized_geometry(geometry: &QuantizedContextGeometry) -> Geometry<f64> {
    let point = |coordinate: [i32; 2]| Coord {
        x: f64::from(coordinate[0]) / 1_000_000.0,
        y: f64::from(coordinate[1]) / 1_000_000.0,
    };
    match geometry {
        QuantizedContextGeometry::Point(coordinate) => Geometry::Point(Point(point(*coordinate))),
        QuantizedContextGeometry::LineString(line) => {
            Geometry::LineString(LineString(line.iter().copied().map(point).collect()))
        }
        QuantizedContextGeometry::MultiLineString(lines) => {
            Geometry::MultiLineString(geo_types::MultiLineString(
                lines
                    .iter()
                    .map(|line| LineString(line.iter().copied().map(point).collect()))
                    .collect(),
            ))
        }
        QuantizedContextGeometry::Polygon(rings) => Geometry::Polygon(polygon(rings, &point)),
        QuantizedContextGeometry::MultiPolygon(polygons) => {
            Geometry::MultiPolygon(geo_types::MultiPolygon(
                polygons
                    .iter()
                    .map(|rings| polygon(rings, &point))
                    .collect(),
            ))
        }
    }
}

fn polygon(rings: &[Vec<[i32; 2]>], point: &impl Fn([i32; 2]) -> Coord<f64>) -> Polygon<f64> {
    let mut converted = rings
        .iter()
        .map(|ring| LineString(ring.iter().copied().map(point).collect()));
    let exterior = converted.next().unwrap_or_else(|| LineString(Vec::new()));
    Polygon::new(exterior, converted.collect())
}

fn mercator_y_to_lat(world_y: f64) -> f64 {
    (std::f64::consts::PI * (1.0 - 2.0 * world_y))
        .sinh()
        .atan()
        .to_degrees()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_fixture_counts_are_exact() -> anyhow::Result<()> {
        let receipt = synthetic_receipt()?;
        assert_eq!(receipt.tiles, 340);
        assert_eq!(receipt.features, 32_640);
        assert_eq!(receipt.points, 108_800);
        assert_eq!(receipt.queries, 256);
        Ok(())
    }

    #[test]
    fn tile_projection_round_trips_inside_registered_tolerance() {
        let bounds = tile_bounds(8, 42, 99);
        let coordinate = Coord {
            x: (bounds.min().x + bounds.max().x) / 2.0,
            y: (bounds.min().y + bounds.max().y) / 2.0,
        };
        let local = to_tile_local(8, 42, 99, coordinate);
        let round_trip = from_tile_local(8, 42, 99, local);
        assert!((round_trip.x - coordinate.x).abs() < 1.0e-12);
        assert!((round_trip.y - coordinate.y).abs() < 1.0e-12);
    }

    #[test]
    fn every_synthetic_feature_stays_inside_its_tile() -> anyhow::Result<()> {
        for tile in synthetic_tiles()? {
            let bounds = tile_bounds(tile.zoom, tile.x, tile.y);
            for feature in tile.features {
                let envelope = feature
                    .envelope()
                    .ok_or_else(|| anyhow::anyhow!("envelope"))?;
                assert!(envelope.min().x >= bounds.min().x);
                assert!(envelope.max().x <= bounds.max().x);
                assert!(envelope.min().y >= bounds.min().y);
                assert!(envelope.max().y <= bounds.max().y);
            }
        }
        Ok(())
    }
}
