//! Format-neutral logical features and registered viewport queries.

use std::collections::BTreeMap;

use geo_types::{Coord, Geometry, Rect};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A logical context feature shared by all representations.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogicalFeature {
    /// Stable identity, unique within the fixture.
    pub id: String,
    /// Stable display/source layer.
    pub layer: String,
    /// Zoom at which a synthetic feature exists; absent for the real fixture.
    pub zoom: Option<u8>,
    /// Bounded display-class integer.
    pub display_class: u8,
    /// Geometry in longitude/latitude degrees.
    pub geometry: Geometry<f64>,
    /// Deterministically ordered retained text attributes.
    pub attributes: BTreeMap<String, String>,
}

impl LogicalFeature {
    /// Returns the finite axis-aligned envelope of this feature.
    #[must_use]
    pub fn envelope(&self) -> Option<Rect<f64>> {
        geometry_envelope(&self.geometry)
    }

    /// Number of coordinate tuples, including polygon closure tuples.
    #[must_use]
    pub fn point_count(&self) -> usize {
        geometry_points(&self.geometry)
    }

    /// Flattened coordinate tuples in stable geometry traversal order.
    #[must_use]
    pub fn coordinates(&self) -> Vec<Coord<f64>> {
        let mut coordinates = Vec::with_capacity(self.point_count());
        visit_coords(&self.geometry, &mut |coordinate| {
            coordinates.push(coordinate)
        });
        coordinates
    }
}

/// One registered zoom/bounding-box lookup.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    /// Stable sequence number.
    pub index: u16,
    /// Requested Web Mercator zoom.
    pub zoom: u8,
    /// Western longitude.
    pub west: f64,
    /// Southern latitude.
    pub south: f64,
    /// Eastern longitude.
    pub east: f64,
    /// Northern latitude.
    pub north: f64,
    /// Whether construction clamped the viewport to the fixture extent.
    pub clamped: bool,
}

impl Query {
    /// Geographic query rectangle.
    #[must_use]
    pub fn rect(self) -> Rect<f64> {
        Rect::new(
            Coord {
                x: self.west,
                y: self.south,
            },
            Coord {
                x: self.east,
                y: self.north,
            },
        )
    }
}

/// Canonical value-free result of one viewport lookup.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryReceipt {
    /// Query sequence number.
    pub query_index: u16,
    /// Sorted feature identities.
    pub feature_ids: Vec<String>,
    /// Total decoded coordinate tuples.
    pub points: u64,
    /// SHA-256 over stable identity/layer/zoom/class tuples.
    pub semantic_sha256: String,
}

impl QueryReceipt {
    /// Creates an exact canonical receipt from selected features.
    pub fn from_features(query: Query, features: &[LogicalFeature]) -> anyhow::Result<Self> {
        let mut selected: Vec<&LogicalFeature> = features.iter().collect();
        selected.sort_by(|left, right| left.id.cmp(&right.id));
        let mut hasher = Sha256::new();
        let mut ids = Vec::with_capacity(selected.len());
        let mut points = 0_u64;
        for feature in selected {
            hasher.update(feature.id.as_bytes());
            hasher.update([0]);
            hasher.update(feature.layer.as_bytes());
            hasher.update([0, feature.zoom.unwrap_or(u8::MAX), feature.display_class]);
            for (key, value) in &feature.attributes {
                hasher.update(key.as_bytes());
                hasher.update([0]);
                hasher.update(value.as_bytes());
                hasher.update([0]);
            }
            points = points
                .checked_add(u64::try_from(feature.point_count())?)
                .ok_or_else(|| anyhow::anyhow!("query point count overflow"))?;
            ids.push(feature.id.clone());
        }
        Ok(Self {
            query_index: query.index,
            feature_ids: ids,
            points,
            semantic_sha256: hex::encode(hasher.finalize()),
        })
    }
}

/// True when two finite rectangles intersect, including shared edges.
#[must_use]
pub fn intersects(left: Rect<f64>, right: Rect<f64>) -> bool {
    left.min().x <= right.max().x
        && left.max().x >= right.min().x
        && left.min().y <= right.max().y
        && left.max().y >= right.min().y
}

fn geometry_envelope(geometry: &Geometry<f64>) -> Option<Rect<f64>> {
    let mut bounds: Option<(f64, f64, f64, f64)> = None;
    visit_coords(geometry, &mut |coord| {
        if !coord.x.is_finite() || !coord.y.is_finite() {
            return;
        }
        bounds = Some(bounds.map_or(
            (coord.x, coord.y, coord.x, coord.y),
            |(west, south, east, north)| {
                (
                    west.min(coord.x),
                    south.min(coord.y),
                    east.max(coord.x),
                    north.max(coord.y),
                )
            },
        ));
    });
    bounds.map(|(west, south, east, north)| {
        Rect::new(Coord { x: west, y: south }, Coord { x: east, y: north })
    })
}

fn geometry_points(geometry: &Geometry<f64>) -> usize {
    let mut points = 0_usize;
    visit_coords(geometry, &mut |_| points = points.saturating_add(1));
    points
}

fn visit_coords(geometry: &Geometry<f64>, visitor: &mut impl FnMut(Coord<f64>)) {
    match geometry {
        Geometry::Point(point) => visitor(point.0),
        Geometry::Line(line) => {
            visitor(line.start);
            visitor(line.end);
        }
        Geometry::LineString(line) => line.0.iter().copied().for_each(visitor),
        Geometry::Polygon(polygon) => {
            polygon.exterior().0.iter().copied().for_each(&mut *visitor);
            for ring in polygon.interiors() {
                ring.0.iter().copied().for_each(&mut *visitor);
            }
        }
        Geometry::MultiPoint(points) => points.0.iter().for_each(|point| visitor(point.0)),
        Geometry::MultiLineString(lines) => {
            for line in &lines.0 {
                line.0.iter().copied().for_each(&mut *visitor);
            }
        }
        Geometry::MultiPolygon(polygons) => {
            for polygon in &polygons.0 {
                polygon.exterior().0.iter().copied().for_each(&mut *visitor);
                for ring in polygon.interiors() {
                    ring.0.iter().copied().for_each(&mut *visitor);
                }
            }
        }
        Geometry::GeometryCollection(collection) => {
            for child in &collection.0 {
                visit_coords(child, visitor);
            }
        }
        Geometry::Rect(rect) => {
            visitor(rect.min());
            visitor(Coord {
                x: rect.max().x,
                y: rect.min().y,
            });
            visitor(rect.max());
            visitor(Coord {
                x: rect.min().x,
                y: rect.max().y,
            });
            visitor(rect.min());
        }
        Geometry::Triangle(triangle) => {
            visitor(triangle.v1());
            visitor(triangle.v2());
            visitor(triangle.v3());
            visitor(triangle.v1());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_types::{LineString, Point, polygon};

    #[test]
    fn envelopes_and_counts_cover_supported_shapes() {
        let feature = LogicalFeature {
            id: "polygon".to_owned(),
            layer: "test".to_owned(),
            zoom: Some(7),
            display_class: 1,
            geometry: Geometry::Polygon(polygon![
                (x: -2.0, y: 1.0),
                (x: 3.0, y: 1.0),
                (x: 3.0, y: 4.0),
                (x: -2.0, y: 1.0),
            ]),
            attributes: BTreeMap::new(),
        };
        assert_eq!(feature.point_count(), 4);
        let envelope = feature.envelope().expect("finite polygon has an envelope");
        assert_eq!(envelope.min(), Coord { x: -2.0, y: 1.0 });
        assert_eq!(envelope.max(), Coord { x: 3.0, y: 4.0 });

        let line = Geometry::LineString(LineString::from(vec![(0.0, 0.0), (1.0, 1.0)]));
        let point = Geometry::Point(Point::new(1.0, 2.0));
        assert_eq!(geometry_points(&line), 2);
        assert_eq!(geometry_points(&point), 1);
    }

    #[test]
    fn edge_touching_rectangles_intersect() {
        let left = Rect::new(Coord { x: 0.0, y: 0.0 }, Coord { x: 1.0, y: 1.0 });
        let right = Rect::new(Coord { x: 1.0, y: 0.0 }, Coord { x: 2.0, y: 1.0 });
        assert!(intersects(left, right));
    }
}
