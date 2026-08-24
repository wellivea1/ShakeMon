//! PMTiles v3 plus MVT candidate stack.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::future::Future;
use std::io::Read;
use std::path::Path;

use bytes::Bytes;
use geo_types::{
    Coord, Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon,
};
use mvt::{GeomEncoder, GeomType, Tile};
use pmtiles::{
    AsyncBackend, AsyncPmTilesReader, BackendResponse, Compression, PmTilesWriter, TileCoord,
    TileId, TileType,
};

use crate::fixture::{
    LogicalTile, MAX_ZOOM, MIN_ZOOM, TILE_EXTENT, from_tile_local, synthetic_tiles, to_tile_local,
};
use crate::model::LogicalFeature;
use crate::preflight::{PreflightError, u64_le};
use crate::{
    MAX_DECOMPRESSED_ITEM_BYTES, MAX_FEATURES_PER_ITEM, MAX_ITEM_BYTES, MAX_PACKAGE_BYTES,
    MAX_POINTS_PER_ITEM,
};

const HEADER_BYTES: usize = 127;
const INITIAL_BYTES: usize = 16_384;
const MAX_LAYERS_PER_TILE: usize = 32;
const MAX_PROPERTIES_PER_FEATURE: usize = 64;
const MAX_DICTIONARY_ENTRIES: usize = 10_000;
const MAX_DIRECTORY_ENTRIES: usize = 100_000;

/// Result of the project-owned preflight before upstream PMTiles code runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PmtilesPreflight {
    /// Number of root tile entries. This narrow profile rejects leaves.
    pub root_entries: usize,
    /// Number of addressable tiles declared by the header.
    pub addressed_tiles: u64,
    /// Tile compression selected by the archive.
    pub tile_compression: Compression,
    /// Exact root offset.
    pub root_offset: u64,
    /// Exact root length.
    pub root_length: u64,
}

#[derive(Clone, Debug)]
struct OwnedBackend {
    bytes: Bytes,
}

impl AsyncBackend for OwnedBackend {
    fn read(
        &self,
        offset: usize,
        length: usize,
    ) -> impl Future<Output = pmtiles::PmtResult<BackendResponse>> + Send {
        let bytes = self.bytes.clone();
        async move {
            let start = offset.min(bytes.len());
            let end = start.saturating_add(length).min(bytes.len());
            Ok(BackendResponse::new(bytes.slice(start..end)))
        }
    }
}

/// Bounded owned-file PMTiles reader. It deliberately cannot mmap or fetch.
pub struct PmtilesArchive {
    bytes: Bytes,
    reader: AsyncPmTilesReader<OwnedBackend>,
    preflight: PmtilesPreflight,
}

impl PmtilesArchive {
    /// Opens only after the complete bounded no-leaf profile preflight passes.
    pub async fn open(path: &Path) -> anyhow::Result<Self> {
        let raw = std::fs::read(path)?;
        let preflight = preflight_pmtiles(&raw)?;
        let bytes = Bytes::from(raw);
        let backend = OwnedBackend {
            bytes: bytes.clone(),
        };
        let reader = AsyncPmTilesReader::try_from_source(backend).await?;
        let header = reader.get_header();
        if header.spec_version() != 3
            || header.tile_type != TileType::Mvt
            || header.tile_compression != preflight.tile_compression
        {
            anyhow::bail!("upstream PMTiles header disagrees with bounded preflight")
        }
        Ok(Self {
            bytes,
            reader,
            preflight,
        })
    }

    /// Exact package bytes retained by the owned backend.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Preflight receipt.
    #[must_use]
    pub const fn preflight(&self) -> &PmtilesPreflight {
        &self.preflight
    }

    /// Decodes one exact tile through bounded gzip/protobuf preflights.
    pub async fn tile_features(
        &self,
        zoom: u8,
        x: u32,
        y: u32,
    ) -> anyhow::Result<Vec<LogicalFeature>> {
        let coord = TileCoord::new(zoom, x, y)?;
        let Some(compressed) = self.reader.get_tile(coord).await? else {
            return Ok(Vec::new());
        };
        if compressed.len() > MAX_ITEM_BYTES {
            anyhow::bail!("compressed MVT tile exceeds registered ceiling")
        }
        let tile = match self.preflight.tile_compression {
            Compression::None => compressed.to_vec(),
            Compression::Gzip => bounded_gzip(&compressed, MAX_DECOMPRESSED_ITEM_BYTES)?,
            _ => anyhow::bail!("preflight admitted unsupported tile compression"),
        };
        preflight_mvt(&tile)?;
        decode_mvt(&tile, zoom, x, y)
    }

    /// Decodes every address in the registered synthetic tile matrix.
    pub async fn synthetic_features(&self) -> anyhow::Result<Vec<LogicalFeature>> {
        let mut features = Vec::with_capacity(32_640);
        for tile in synthetic_tiles()? {
            features.extend(self.tile_features(tile.zoom, tile.x, tile.y).await?);
        }
        Ok(features)
    }

    /// Decodes the exact real-context single tile.
    pub async fn real_features(&self) -> anyhow::Result<Vec<LogicalFeature>> {
        self.tile_features(0, 0, 0).await
    }
}

/// Writes a deterministic PMTiles/MVT package, refusing to clobber a file.
pub fn build_synthetic(path: &Path, features: &[LogicalFeature]) -> anyhow::Result<()> {
    let mut by_tile: BTreeMap<(u8, u32, u32), Vec<LogicalFeature>> = BTreeMap::new();
    for feature in features {
        let (zoom, x, y) = synthetic_address(feature)?;
        by_tile
            .entry((zoom, x, y))
            .or_default()
            .push(feature.clone());
    }
    let mut tiles: Vec<LogicalTile> = by_tile
        .into_iter()
        .map(|((zoom, x, y), features)| LogicalTile {
            zoom,
            x,
            y,
            features,
        })
        .collect();
    if tiles.len() != 340 || tiles.iter().any(|tile| tile.features.len() != 96) {
        anyhow::bail!("synthetic logical sequence does not cover the exact registered tile matrix")
    }
    tiles.sort_by_key(|tile| tile_id(tile.zoom, tile.x, tile.y));
    build_tiles(path, MIN_ZOOM, MAX_ZOOM, &tiles)
}

/// Writes the exact admitted real-context sequence into one standard z0 MVT.
pub fn build_real(path: &Path, features: &[LogicalFeature]) -> anyhow::Result<()> {
    let tile = LogicalTile {
        zoom: 0,
        x: 0,
        y: 0,
        features: features.to_vec(),
    };
    build_tiles(path, 0, 0, &[tile])
}

fn build_tiles(
    path: &Path,
    min_zoom: u8,
    max_zoom: u8,
    tiles: &[LogicalTile],
) -> anyhow::Result<()> {
    let file = File::options().write(true).create_new(true).open(path)?;
    let layer_ids: BTreeSet<&str> = tiles
        .iter()
        .flat_map(|tile| tile.features.iter().map(|feature| feature.layer.as_str()))
        .collect();
    let vector_layers: Vec<serde_json::Value> = layer_ids
        .into_iter()
        .map(|id| {
            serde_json::json!({
                "id": id,
                "fields": {
                    "__eew_display_class": "Number",
                    "__eew_id": "String",
                    "__eew_layer": "String",
                    "__eew_zoom": "Number"
                },
                "minzoom": min_zoom,
                "maxzoom": max_zoom
            })
        })
        .collect();
    let metadata = serde_json::json!({
        "attribution": "Project fixture derived from its admitted source; see inventory",
        "description": "EXP-0006 deterministic offline comparison fixture",
        "name": "eew-exp-0006",
        "vector_layers": vector_layers
    });
    let metadata = serde_json::to_string(&metadata)?;
    let mut writer = PmTilesWriter::new(TileType::Mvt)
        .min_zoom(min_zoom)
        .max_zoom(max_zoom)
        .bounds(-180.0, -85.051_128_7, 180.0, 85.051_128_7)
        .metadata(&metadata)
        .create(file)?;
    for tile in tiles {
        let bytes = encode_mvt(tile.zoom, tile.x, tile.y, &tile.features)?;
        if bytes.len() > MAX_DECOMPRESSED_ITEM_BYTES {
            anyhow::bail!("encoded MVT exceeds registered decompressed ceiling")
        }
        writer.add_tile(TileCoord::new(tile.zoom, tile.x, tile.y)?, &bytes)?;
    }
    writer.finalize()?;
    let length = std::fs::metadata(path)?.len();
    if length > u64::try_from(MAX_PACKAGE_BYTES)? {
        anyhow::bail!("PMTiles package exceeds registered package ceiling")
    }
    Ok(())
}

fn encode_mvt(zoom: u8, x: u32, y: u32, features: &[LogicalFeature]) -> anyhow::Result<Vec<u8>> {
    let mut by_layer: BTreeMap<&str, Vec<&LogicalFeature>> = BTreeMap::new();
    for feature in features {
        by_layer.entry(&feature.layer).or_default().push(feature);
    }
    let mut tile = Tile::new(TILE_EXTENT);
    for (layer_name, values) in by_layer {
        let mut layer = tile.create_layer(layer_name);
        for (index, value) in values.into_iter().enumerate() {
            let geometry = encode_geometry(zoom, x, y, &value.geometry)?;
            let mut feature = layer.into_feature(geometry);
            feature.set_id(u64::try_from(index)?);
            feature.add_tag_string("__eew_id", &value.id);
            feature.add_tag_string("__eew_layer", &value.layer);
            feature.add_tag_uint("__eew_display_class", u64::from(value.display_class));
            if let Some(feature_zoom) = value.zoom {
                feature.add_tag_uint("__eew_zoom", u64::from(feature_zoom));
            }
            for (key, attribute) in &value.attributes {
                feature.add_tag_string(key, attribute);
            }
            layer = feature.into_layer();
        }
        tile.add_layer(layer)?;
    }
    Ok(tile.to_bytes()?)
}

fn encode_geometry(
    zoom: u8,
    x: u32,
    y: u32,
    geometry: &Geometry<f64>,
) -> anyhow::Result<mvt::GeomData> {
    let local = |coord| to_tile_local(zoom, x, y, coord);
    match geometry {
        Geometry::Point(point) => {
            let point = local(point.0);
            Ok(GeomEncoder::new(GeomType::Point)
                .point(point.x, point.y)?
                .encode()?)
        }
        Geometry::MultiPoint(points) => {
            let mut encoder = GeomEncoder::new(GeomType::Point);
            for point in &points.0 {
                let point = local(point.0);
                encoder.add_point(point.x, point.y)?;
            }
            Ok(encoder.encode()?)
        }
        Geometry::LineString(line) => encode_lines(zoom, x, y, std::slice::from_ref(line)),
        Geometry::MultiLineString(lines) => encode_lines(zoom, x, y, &lines.0),
        Geometry::Polygon(polygon) => encode_polygons(zoom, x, y, std::slice::from_ref(polygon)),
        Geometry::MultiPolygon(polygons) => encode_polygons(zoom, x, y, &polygons.0),
        _ => anyhow::bail!("MVT builder received unsupported geometry"),
    }
}

fn encode_lines(
    zoom: u8,
    x: u32,
    y: u32,
    lines: &[LineString<f64>],
) -> anyhow::Result<mvt::GeomData> {
    let mut encoder = GeomEncoder::new(GeomType::Linestring);
    for line in lines {
        for coordinate in &line.0 {
            let point = to_tile_local(zoom, x, y, *coordinate);
            encoder.add_point(point.x, point.y)?;
        }
        encoder.complete_geom()?;
    }
    Ok(encoder.encode()?)
}

fn encode_polygons(
    zoom: u8,
    x: u32,
    y: u32,
    polygons: &[Polygon<f64>],
) -> anyhow::Result<mvt::GeomData> {
    let mut encoder = GeomEncoder::new(GeomType::Polygon);
    for polygon in polygons {
        for ring in std::iter::once(polygon.exterior()).chain(polygon.interiors()) {
            let coordinates = ring.0.strip_suffix(&[ring.0[0]]).unwrap_or(&ring.0);
            for coordinate in coordinates {
                let point = to_tile_local(zoom, x, y, *coordinate);
                encoder.add_point(point.x, point.y)?;
            }
            encoder.complete_geom()?;
        }
    }
    Ok(encoder.encode()?)
}

fn decode_mvt(bytes: &[u8], zoom: u8, x: u32, y: u32) -> anyhow::Result<Vec<LogicalFeature>> {
    let reader = mvt_reader::Reader::new(bytes.to_vec())?;
    let layers = reader.get_layer_metadata()?;
    let mut decoded = Vec::new();
    for layer in layers {
        for feature in reader.get_features_as::<i32>(layer.layer_index)? {
            let properties = feature
                .properties
                .ok_or_else(|| anyhow::anyhow!("MVT feature has no properties"))?;
            let id = string_property(&properties, "__eew_id")?;
            let logical_layer = string_property(&properties, "__eew_layer")?;
            let display_class = u8::try_from(uint_property(&properties, "__eew_display_class")?)?;
            let feature_zoom = properties
                .get("__eew_zoom")
                .map(value_as_u64)
                .transpose()?
                .map(u8::try_from)
                .transpose()?;
            let attributes = properties
                .iter()
                .filter(|(key, _)| !key.starts_with("__eew_"))
                .map(|(key, value)| Ok((key.clone(), canonical_mvt_value(value)?)))
                .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
            decoded.push(LogicalFeature {
                id,
                layer: logical_layer,
                zoom: feature_zoom,
                display_class,
                geometry: inverse_geometry(feature.geometry, zoom, x, y)?,
                attributes,
            });
        }
    }
    if decoded.len() > MAX_FEATURES_PER_ITEM {
        anyhow::bail!("decoded MVT feature count exceeds registered ceiling")
    }
    let points = decoded.iter().try_fold(0_usize, |sum, feature| {
        sum.checked_add(feature.point_count())
            .ok_or_else(|| anyhow::anyhow!("decoded MVT point count overflow"))
    })?;
    if points > MAX_POINTS_PER_ITEM {
        anyhow::bail!("decoded MVT point count exceeds registered ceiling")
    }
    Ok(decoded)
}

fn inverse_geometry(
    geometry: Geometry<i32>,
    zoom: u8,
    x: u32,
    y: u32,
) -> anyhow::Result<Geometry<f64>> {
    let point = |coordinate: Coord<i32>| {
        from_tile_local(
            zoom,
            x,
            y,
            Coord {
                x: f64::from(coordinate.x),
                y: f64::from(coordinate.y),
            },
        )
    };
    match geometry {
        Geometry::Point(value) => Ok(Geometry::Point(Point(point(value.0)))),
        Geometry::MultiPoint(values) => Ok(Geometry::MultiPoint(MultiPoint(
            values
                .0
                .into_iter()
                .map(|value| Point(point(value.0)))
                .collect(),
        ))),
        Geometry::LineString(value) => Ok(Geometry::LineString(LineString(
            value.0.into_iter().map(point).collect(),
        ))),
        Geometry::MultiLineString(values) => Ok(Geometry::MultiLineString(MultiLineString(
            values
                .0
                .into_iter()
                .map(|line| LineString(line.0.into_iter().map(point).collect()))
                .collect(),
        ))),
        Geometry::Polygon(value) => Ok(Geometry::Polygon(Polygon::new(
            LineString(value.exterior().0.iter().copied().map(point).collect()),
            value
                .interiors()
                .iter()
                .map(|ring| LineString(ring.0.iter().copied().map(point).collect()))
                .collect(),
        ))),
        Geometry::MultiPolygon(values) => Ok(Geometry::MultiPolygon(MultiPolygon(
            values
                .0
                .into_iter()
                .map(|value| {
                    Polygon::new(
                        LineString(value.exterior().0.iter().copied().map(point).collect()),
                        value
                            .interiors()
                            .iter()
                            .map(|ring| LineString(ring.0.iter().copied().map(point).collect()))
                            .collect(),
                    )
                })
                .collect(),
        ))),
        _ => anyhow::bail!("MVT reader returned an unsupported geometry family"),
    }
}

fn string_property(
    properties: &std::collections::HashMap<String, mvt_reader::feature::Value>,
    key: &'static str,
) -> anyhow::Result<String> {
    match properties.get(key) {
        Some(mvt_reader::feature::Value::String(value)) => Ok(value.clone()),
        _ => anyhow::bail!("MVT property {key} is missing or not a string"),
    }
}

fn uint_property(
    properties: &std::collections::HashMap<String, mvt_reader::feature::Value>,
    key: &'static str,
) -> anyhow::Result<u64> {
    properties
        .get(key)
        .ok_or_else(|| anyhow::anyhow!("MVT property {key} is missing"))
        .and_then(value_as_u64)
}

fn value_as_u64(value: &mvt_reader::feature::Value) -> anyhow::Result<u64> {
    match value {
        mvt_reader::feature::Value::UInt(value) => Ok(*value),
        mvt_reader::feature::Value::Int(value) | mvt_reader::feature::Value::SInt(value) => {
            Ok(u64::try_from(*value)?)
        }
        _ => anyhow::bail!("MVT property is not an unsigned integer"),
    }
}

fn canonical_mvt_value(value: &mvt_reader::feature::Value) -> anyhow::Result<String> {
    match value {
        mvt_reader::feature::Value::String(value) => Ok(value.clone()),
        mvt_reader::feature::Value::UInt(value) => Ok(value.to_string()),
        mvt_reader::feature::Value::Int(value) | mvt_reader::feature::Value::SInt(value) => {
            Ok(value.to_string())
        }
        mvt_reader::feature::Value::Bool(value) => Ok(value.to_string()),
        mvt_reader::feature::Value::Float(value) if value.is_finite() => Ok(value.to_string()),
        mvt_reader::feature::Value::Double(value) if value.is_finite() => Ok(value.to_string()),
        _ => anyhow::bail!("MVT property is null or non-finite"),
    }
}

/// Complete bounded PMTiles header/directory/range preflight.
pub fn preflight_pmtiles(bytes: &[u8]) -> Result<PmtilesPreflight, PreflightError> {
    if bytes.len() > MAX_PACKAGE_BYTES {
        return Err(limit("package bytes", bytes.len(), MAX_PACKAGE_BYTES));
    }
    if bytes.len() < HEADER_BYTES || bytes.get(..7) != Some(b"PMTiles") {
        return Err(invalid(
            "PMTiles header",
            "missing v3 magic or truncated header",
        ));
    }
    if bytes[7] != 3 {
        return Err(invalid("PMTiles version", "only version 3 is admitted"));
    }
    let fields: Vec<u64> = (0..11)
        .map(|index| u64_le(bytes, 8 + index * 8))
        .collect::<Result<_, _>>()?;
    let root_offset = fields[0];
    let root_length = fields[1];
    let metadata_offset = fields[2];
    let metadata_length = fields[3];
    let leaf_offset = fields[4];
    let leaf_length = fields[5];
    let data_offset = fields[6];
    let data_length = fields[7];
    let addressed_tiles = fields[8];
    let tile_entries = fields[9];
    let tile_contents = fields[10];
    if addressed_tiles == 0 || tile_entries == 0 || tile_contents == 0 {
        return Err(invalid("PMTiles counts", "all tile counts must be nonzero"));
    }
    if tile_entries > u64::try_from(MAX_DIRECTORY_ENTRIES).unwrap_or(u64::MAX)
        || addressed_tiles > u64::try_from(MAX_DIRECTORY_ENTRIES).unwrap_or(u64::MAX)
    {
        return Err(limit(
            "directory entries",
            usize::try_from(tile_entries).unwrap_or(usize::MAX),
            MAX_DIRECTORY_ENTRIES,
        ));
    }
    if root_offset < u64::try_from(HEADER_BYTES).unwrap_or(u64::MAX)
        || checked_end(root_offset, root_length, bytes.len())?
            > u64::try_from(INITIAL_BYTES).unwrap_or(u64::MAX)
    {
        return Err(invalid(
            "PMTiles root range",
            "root must be wholly inside bytes 127..16384",
        ));
    }
    if root_offset != u64::try_from(HEADER_BYTES).unwrap_or(u64::MAX)
        || metadata_offset != u64::try_from(INITIAL_BYTES).unwrap_or(u64::MAX)
    {
        return Err(invalid(
            "PMTiles narrow layout",
            "root and metadata offsets differ from the registered writer profile",
        ));
    }
    let _metadata_end = checked_end(metadata_offset, metadata_length, bytes.len())?;
    let _data_end = checked_end(data_offset, data_length, bytes.len())?;
    if leaf_length != 0 || leaf_offset != 0 {
        return Err(invalid(
            "PMTiles leaf directory",
            "the registered narrow candidate profile admits no leaves",
        ));
    }
    let ranges = [
        (root_offset, root_length),
        (metadata_offset, metadata_length),
        (data_offset, data_length),
    ];
    for (index, left) in ranges.iter().enumerate() {
        for right in ranges.iter().skip(index + 1) {
            if ranges_overlap(*left, *right)? {
                return Err(invalid("PMTiles ranges", "archive sections overlap"));
            }
        }
    }
    if bytes[96] != 1 {
        return Err(invalid(
            "PMTiles clustering",
            "registered packages must be clustered",
        ));
    }
    let internal_compression = bytes[97];
    let tile_compression = bytes[98];
    if internal_compression != 2 {
        return Err(invalid(
            "PMTiles internal compression",
            "registered writer requires gzip",
        ));
    }
    let tile_compression = match tile_compression {
        1 => Compression::None,
        2 => Compression::Gzip,
        _ => {
            return Err(invalid(
                "PMTiles tile compression",
                "only none or gzip is admitted",
            ));
        }
    };
    if bytes[99] != 1 {
        return Err(invalid("PMTiles tile type", "only MVT is admitted"));
    }
    let min_zoom = bytes[100];
    let max_zoom = bytes[101];
    if min_zoom > max_zoom || max_zoom > 24 {
        return Err(invalid("PMTiles zoom range", "zoom range is invalid"));
    }
    validate_header_coordinates(bytes)?;
    let root = exact_range(bytes, root_offset, root_length)?;
    let directory = bounded_gzip(root, MAX_DECOMPRESSED_ITEM_BYTES)?;
    let stats = parse_directory(&directory, data_length)?;
    if u64::try_from(stats.entries).map_err(|_| {
        invalid(
            "PMTiles directory count",
            "entry count does not fit an unsigned 64-bit field",
        )
    })? != tile_entries
    {
        return Err(invalid(
            "PMTiles directory count",
            "decoded root entry count differs from header",
        ));
    }
    if stats.addressed_tiles != addressed_tiles || stats.tile_contents != tile_contents {
        return Err(invalid(
            "PMTiles header counts",
            "addressed-tile or unique-content count differs from the directory",
        ));
    }
    let metadata = exact_range(bytes, metadata_offset, metadata_length)?;
    let metadata = bounded_gzip(metadata, 1024 * 1024)?;
    let metadata: serde_json::Value = serde_json::from_slice(&metadata)
        .map_err(|_| invalid("PMTiles metadata", "metadata is not valid JSON"))?;
    if !metadata.is_object() {
        return Err(invalid(
            "PMTiles metadata",
            "metadata must be a JSON object",
        ));
    }
    let reserved_start = usize::try_from(root_offset.saturating_add(root_length))
        .map_err(|_| invalid("PMTiles reserved bytes", "range does not fit this process"))?;
    if bytes
        .get(reserved_start..INITIAL_BYTES)
        .is_none_or(|reserved| reserved.iter().any(|byte| *byte != 0))
    {
        return Err(invalid(
            "PMTiles reserved bytes",
            "unused initial-directory bytes must be zero",
        ));
    }
    Ok(PmtilesPreflight {
        root_entries: stats.entries,
        addressed_tiles,
        tile_compression,
        root_offset,
        root_length,
    })
}

struct DirectoryStats {
    entries: usize,
    addressed_tiles: u64,
    tile_contents: u64,
}

fn parse_directory(bytes: &[u8], data_length: u64) -> Result<DirectoryStats, PreflightError> {
    let mut cursor = 0_usize;
    let count = usize::try_from(read_varint(bytes, &mut cursor)?).map_err(|_| {
        invalid(
            "PMTiles directory count",
            "entry count does not fit this process",
        )
    })?;
    if count == 0 || count > MAX_DIRECTORY_ENTRIES {
        return Err(limit("directory entries", count, MAX_DIRECTORY_ENTRIES));
    }
    let mut ids = Vec::with_capacity(count);
    let mut tile_id = 0_u64;
    for _ in 0..count {
        let delta = read_varint(bytes, &mut cursor)?;
        tile_id = tile_id
            .checked_add(delta)
            .ok_or_else(|| invalid("PMTiles tile ID", "delta overflow"))?;
        if ids.last().is_some_and(|last| *last >= tile_id) {
            return Err(invalid(
                "PMTiles tile ID",
                "IDs must be strictly increasing",
            ));
        }
        ids.push(tile_id);
    }
    let mut run_lengths = Vec::with_capacity(count);
    let mut addressed_tiles = 0_u64;
    for _ in 0..count {
        let run = read_varint(bytes, &mut cursor)?;
        if run == 0 || run > u64::from(u32::MAX) {
            return Err(invalid(
                "PMTiles run length",
                "leaf pointers and invalid runs are rejected",
            ));
        }
        addressed_tiles = addressed_tiles
            .checked_add(run)
            .ok_or_else(|| invalid("PMTiles run length", "addressed-tile sum overflow"))?;
        run_lengths.push(run);
    }
    for (id, run) in ids.iter().zip(&run_lengths) {
        let last = id
            .checked_add(run.saturating_sub(1))
            .ok_or_else(|| invalid("PMTiles run length", "tile-ID run overflow"))?;
        if last > pmtiles::MAX_TILE_ID {
            return Err(invalid(
                "PMTiles run length",
                "tile-ID run exceeds the format maximum",
            ));
        }
    }
    let mut lengths = Vec::with_capacity(count);
    for _ in 0..count {
        let length = read_varint(bytes, &mut cursor)?;
        if length == 0 || length > u64::try_from(MAX_ITEM_BYTES).unwrap_or(u64::MAX) {
            return Err(limit(
                "compressed tile bytes",
                usize::try_from(length).unwrap_or(usize::MAX),
                MAX_ITEM_BYTES,
            ));
        }
        lengths.push(length);
    }
    let mut previous: Option<(u64, u64)> = None;
    let mut content_ranges = BTreeSet::new();
    for length in lengths {
        let raw = read_varint(bytes, &mut cursor)?;
        let offset = if raw == 0 {
            let (prior_offset, prior_length) = previous.ok_or_else(|| {
                invalid(
                    "PMTiles tile offset",
                    "first offset uses invalid zero shorthand",
                )
            })?;
            prior_offset
                .checked_add(prior_length)
                .ok_or_else(|| invalid("PMTiles tile offset", "offset overflow"))?
        } else {
            raw - 1
        };
        let end = offset
            .checked_add(length)
            .ok_or_else(|| invalid("PMTiles tile range", "range overflow"))?;
        if end > data_length {
            return Err(invalid("PMTiles tile range", "tile escapes data section"));
        }
        content_ranges.insert((offset, length));
        previous = Some((offset, length));
    }
    let mut ordered_ranges: Vec<(u64, u64)> = content_ranges.iter().copied().collect();
    ordered_ranges.sort_unstable();
    for pair in ordered_ranges.windows(2) {
        if pair[0]
            .0
            .checked_add(pair[0].1)
            .is_none_or(|end| end > pair[1].0)
        {
            return Err(invalid(
                "PMTiles tile ranges",
                "distinct tile payload ranges overlap",
            ));
        }
    }
    if cursor != bytes.len() {
        return Err(invalid(
            "PMTiles directory",
            "trailing bytes after exact directory",
        ));
    }
    Ok(DirectoryStats {
        entries: count,
        addressed_tiles,
        tile_contents: u64::try_from(content_ranges.len()).map_err(|_| {
            invalid(
                "PMTiles tile contents",
                "unique-content count does not fit an unsigned 64-bit field",
            )
        })?,
    })
}

fn validate_header_coordinates(bytes: &[u8]) -> Result<(), PreflightError> {
    let coordinate = |offset: usize| -> Result<f64, PreflightError> {
        let raw = bytes
            .get(offset..offset.saturating_add(4))
            .ok_or_else(|| invalid("PMTiles coordinate", "truncated i32"))?;
        let word: [u8; 4] = raw
            .try_into()
            .map_err(|_| invalid("PMTiles coordinate", "truncated i32"))?;
        Ok(f64::from(i32::from_le_bytes(word)) / 10_000_000.0)
    };
    let west = coordinate(102)?;
    let south = coordinate(106)?;
    let east = coordinate(110)?;
    let north = coordinate(114)?;
    let center_zoom = bytes[118];
    let center_longitude = coordinate(119)?;
    let center_latitude = coordinate(123)?;
    if west < -180.0
        || east > 180.0
        || west >= east
        || south < -90.0
        || north > 90.0
        || south >= north
        || center_zoom > 24
        || !(-180.0..=180.0).contains(&center_longitude)
        || !(-90.0..=90.0).contains(&center_latitude)
    {
        return Err(invalid(
            "PMTiles coordinates",
            "bounds or center are outside the admitted geographic profile",
        ));
    }
    Ok(())
}

/// Allocation-free protobuf/MVT structure and geometry-count preflight.
pub fn preflight_mvt(bytes: &[u8]) -> Result<(), PreflightError> {
    if bytes.len() > MAX_DECOMPRESSED_ITEM_BYTES {
        return Err(limit(
            "decompressed MVT bytes",
            bytes.len(),
            MAX_DECOMPRESSED_ITEM_BYTES,
        ));
    }
    let mut cursor = 0_usize;
    let mut layers = 0_usize;
    let mut names = BTreeSet::new();
    let mut features = 0_usize;
    let mut points = 0_usize;
    while cursor < bytes.len() {
        let (field, wire) = read_key(bytes, &mut cursor)?;
        if field == 3 && wire == 2 {
            let layer = read_delimited(bytes, &mut cursor)?;
            layers = layers
                .checked_add(1)
                .ok_or_else(|| invalid("MVT layers", "count overflow"))?;
            if layers > MAX_LAYERS_PER_TILE {
                return Err(limit("MVT layers", layers, MAX_LAYERS_PER_TILE));
            }
            let (name, layer_features, layer_points) = preflight_mvt_layer(layer)?;
            if !names.insert(name) {
                return Err(invalid("MVT layers", "duplicate layer name"));
            }
            features = features
                .checked_add(layer_features)
                .ok_or_else(|| invalid("MVT features", "tile feature count overflow"))?;
            points = points
                .checked_add(layer_points)
                .ok_or_else(|| invalid("MVT points", "tile point count overflow"))?;
            if features > MAX_FEATURES_PER_ITEM {
                return Err(limit("MVT tile features", features, MAX_FEATURES_PER_ITEM));
            }
            if points > MAX_POINTS_PER_ITEM {
                return Err(limit("MVT tile points", points, MAX_POINTS_PER_ITEM));
            }
        } else {
            return Err(invalid(
                "MVT tile field",
                "narrow profile admits only repeated layer field 3",
            ));
        }
    }
    if layers == 0 {
        return Err(invalid("MVT layers", "tile has no layers"));
    }
    Ok(())
}

fn preflight_mvt_layer(bytes: &[u8]) -> Result<(String, usize, usize), PreflightError> {
    let mut cursor = 0_usize;
    let mut name = None;
    let mut version = None;
    let mut extent = None;
    let mut features = 0_usize;
    let mut keys = BTreeSet::new();
    let mut values = 0_usize;
    while cursor < bytes.len() {
        let (field, wire) = read_key(bytes, &mut cursor)?;
        match (field, wire) {
            (1, 2) => {
                if name.is_some() {
                    return Err(invalid("MVT layer name", "duplicate name field"));
                }
                let raw = read_delimited(bytes, &mut cursor)?;
                let text = std::str::from_utf8(raw)
                    .map_err(|_| invalid("MVT layer name", "name is not UTF-8"))?;
                if text.is_empty() || text.len() > 128 {
                    return Err(invalid("MVT layer name", "name is empty or oversized"));
                }
                name = Some(text.to_owned());
            }
            (2, 2) => {
                let _raw = read_delimited(bytes, &mut cursor)?;
                features = features
                    .checked_add(1)
                    .ok_or_else(|| invalid("MVT features", "count overflow"))?;
                if features > MAX_FEATURES_PER_ITEM {
                    return Err(limit("MVT features", features, MAX_FEATURES_PER_ITEM));
                }
            }
            (3, 2) => {
                let raw = read_delimited(bytes, &mut cursor)?;
                let key =
                    std::str::from_utf8(raw).map_err(|_| invalid("MVT key", "key is not UTF-8"))?;
                if key.is_empty() || key.len() > 128 || !keys.insert(key.to_owned()) {
                    return Err(invalid("MVT key", "key is empty, oversized, or duplicate"));
                }
                if keys.len() > MAX_DICTIONARY_ENTRIES {
                    return Err(limit("MVT keys", keys.len(), MAX_DICTIONARY_ENTRIES));
                }
            }
            (4, 2) => {
                let raw = read_delimited(bytes, &mut cursor)?;
                preflight_mvt_value(raw)?;
                values = values
                    .checked_add(1)
                    .ok_or_else(|| invalid("MVT values", "count overflow"))?;
                if values > MAX_DICTIONARY_ENTRIES {
                    return Err(limit("MVT values", values, MAX_DICTIONARY_ENTRIES));
                }
            }
            (5, 0) => {
                if extent.is_some() {
                    return Err(invalid("MVT extent", "duplicate extent field"));
                }
                extent = Some(u32::try_from(read_varint(bytes, &mut cursor)?).unwrap_or(u32::MAX));
            }
            (15, 0) => {
                if version.is_some() {
                    return Err(invalid("MVT version", "duplicate version field"));
                }
                version = Some(read_varint(bytes, &mut cursor)?);
            }
            _ => {
                return Err(invalid(
                    "MVT layer field",
                    "unknown field or wrong wire type",
                ));
            }
        }
    }
    let extent = extent.unwrap_or(TILE_EXTENT);
    if version != Some(2) || extent != TILE_EXTENT {
        return Err(invalid(
            "MVT layer profile",
            "registered profile requires MVT version 2 and extent 4096",
        ));
    }
    if features == 0 {
        return Err(invalid("MVT features", "layer has no features"));
    }
    let mut cursor = 0_usize;
    let mut points = 0_usize;
    while cursor < bytes.len() {
        let (field, wire) = read_key(bytes, &mut cursor)?;
        if field == 2 && wire == 2 {
            let raw = read_delimited(bytes, &mut cursor)?;
            points = points
                .checked_add(preflight_mvt_feature(raw, keys.len(), values, extent)?)
                .ok_or_else(|| invalid("MVT points", "layer point count overflow"))?;
            if points > MAX_POINTS_PER_ITEM {
                return Err(limit("MVT layer points", points, MAX_POINTS_PER_ITEM));
            }
        } else {
            skip_wire(bytes, &mut cursor, wire)?;
        }
    }
    Ok((
        name.ok_or_else(|| invalid("MVT layer name", "missing layer name"))?,
        features,
        points,
    ))
}

fn preflight_mvt_feature(
    bytes: &[u8],
    key_count: usize,
    value_count: usize,
    extent: u32,
) -> Result<usize, PreflightError> {
    let mut cursor = 0_usize;
    let mut geometry = None;
    let mut geometry_type = None;
    let mut tags = None;
    let mut id_seen = false;
    while cursor < bytes.len() {
        let (field, wire) = read_key(bytes, &mut cursor)?;
        match (field, wire) {
            (1, 0) => {
                if id_seen {
                    return Err(invalid("MVT feature ID", "duplicate ID field"));
                }
                let _id = read_varint(bytes, &mut cursor)?;
                id_seen = true;
            }
            (2, 2) => {
                if tags.is_some() {
                    return Err(invalid("MVT tags", "duplicate tags field"));
                }
                tags = Some(read_delimited(bytes, &mut cursor)?);
            }
            (3, 0) => {
                if geometry_type.is_some() {
                    return Err(invalid("MVT geometry type", "duplicate type field"));
                }
                geometry_type = Some(read_varint(bytes, &mut cursor)?);
            }
            (4, 2) => {
                if geometry.is_some() {
                    return Err(invalid("MVT geometry", "duplicate geometry field"));
                }
                geometry = Some(read_delimited(bytes, &mut cursor)?);
            }
            _ => {
                return Err(invalid(
                    "MVT feature field",
                    "unknown field or wrong wire type",
                ));
            }
        }
    }
    preflight_tags(tags.unwrap_or_default(), key_count, value_count)?;
    let geometry_type = geometry_type
        .filter(|value| (1..=3).contains(value))
        .ok_or_else(|| invalid("MVT geometry type", "missing or unsupported type"))?;
    let geometry = geometry.ok_or_else(|| invalid("MVT geometry", "missing geometry"))?;
    preflight_geometry_commands(geometry, geometry_type, extent)
}

fn preflight_tags(
    bytes: &[u8],
    key_count: usize,
    value_count: usize,
) -> Result<(), PreflightError> {
    let mut cursor = 0_usize;
    let mut pairs = 0_usize;
    while cursor < bytes.len() {
        let key = usize::try_from(read_varint(bytes, &mut cursor)?)
            .map_err(|_| invalid("MVT tag key", "index does not fit this process"))?;
        let value = usize::try_from(read_varint(bytes, &mut cursor)?)
            .map_err(|_| invalid("MVT tag value", "index does not fit this process"))?;
        if key >= key_count || value >= value_count {
            return Err(invalid("MVT tags", "key or value index is out of bounds"));
        }
        pairs = pairs
            .checked_add(1)
            .ok_or_else(|| invalid("MVT tags", "pair count overflow"))?;
        if pairs > MAX_PROPERTIES_PER_FEATURE {
            return Err(limit("MVT properties", pairs, MAX_PROPERTIES_PER_FEATURE));
        }
    }
    Ok(())
}

fn preflight_mvt_value(bytes: &[u8]) -> Result<(), PreflightError> {
    let mut cursor = 0_usize;
    let mut fields = 0_usize;
    while cursor < bytes.len() {
        let (field, wire) = read_key(bytes, &mut cursor)?;
        fields = fields
            .checked_add(1)
            .ok_or_else(|| invalid("MVT value", "field count overflow"))?;
        if fields > 1 {
            return Err(invalid("MVT value", "value carries multiple typed fields"));
        }
        match (field, wire) {
            (1, 2) => {
                let raw = read_delimited(bytes, &mut cursor)?;
                if raw.len() > 16 * 1024 || std::str::from_utf8(raw).is_err() {
                    return Err(invalid("MVT string value", "text is invalid or oversized"));
                }
            }
            (2, 5) => {
                let raw = exact_local_range(bytes, &mut cursor, 4)?;
                let word: [u8; 4] = raw
                    .try_into()
                    .map_err(|_| invalid("MVT float value", "truncated float"))?;
                if !f32::from_le_bytes(word).is_finite() {
                    return Err(invalid("MVT float value", "non-finite float"));
                }
            }
            (3, 1) => {
                let raw = exact_local_range(bytes, &mut cursor, 8)?;
                let word: [u8; 8] = raw
                    .try_into()
                    .map_err(|_| invalid("MVT double value", "truncated double"))?;
                if !f64::from_le_bytes(word).is_finite() {
                    return Err(invalid("MVT double value", "non-finite double"));
                }
            }
            (4..=6, 0) => {
                let _value = read_varint(bytes, &mut cursor)?;
            }
            (7, 0) => {
                if read_varint(bytes, &mut cursor)? > 1 {
                    return Err(invalid("MVT bool value", "boolean is not zero or one"));
                }
            }
            _ => {
                return Err(invalid(
                    "MVT value field",
                    "unknown typed value or wrong wire type",
                ));
            }
        }
    }
    if fields != 1 {
        return Err(invalid("MVT value", "value has no typed field"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GeometryPhase {
    Move,
    Line,
    Close,
    Done,
}

fn preflight_geometry_commands(
    bytes: &[u8],
    geometry_type: u64,
    extent: u32,
) -> Result<usize, PreflightError> {
    let mut cursor = 0_usize;
    let mut points = 0_usize;
    let mut coordinate = [0_i64; 2];
    let mut phase = GeometryPhase::Move;
    let mut geometries = 0_usize;
    while cursor < bytes.len() {
        let command = read_varint(bytes, &mut cursor)?;
        if command > u64::from(u32::MAX) {
            return Err(invalid("MVT geometry command", "command exceeds u32"));
        }
        let id = command & 0x7;
        let count = command >> 3;
        if count == 0 {
            return Err(invalid("MVT geometry command", "zero command count"));
        }
        let count = usize::try_from(count)
            .map_err(|_| invalid("MVT geometry command", "count does not fit this process"))?;
        match (geometry_type, id, phase) {
            (1, 1, GeometryPhase::Move) => phase = GeometryPhase::Done,
            (2 | 3, 1, GeometryPhase::Move) if count == 1 => phase = GeometryPhase::Line,
            (2, 2, GeometryPhase::Line) => {
                geometries = geometries
                    .checked_add(1)
                    .ok_or_else(|| invalid("MVT geometry", "part count overflow"))?;
                phase = GeometryPhase::Move;
            }
            (3, 2, GeometryPhase::Line) if count >= 2 => phase = GeometryPhase::Close,
            (3, 7, GeometryPhase::Close) if count == 1 => {
                geometries = geometries
                    .checked_add(1)
                    .ok_or_else(|| invalid("MVT geometry", "ring count overflow"))?;
                points = points
                    .checked_add(1)
                    .ok_or_else(|| invalid("MVT points", "closure count overflow"))?;
                phase = GeometryPhase::Move;
                continue;
            }
            _ => return Err(invalid("MVT geometry command", "misplaced command")),
        }
        if id == 7 {
            return Err(invalid("MVT geometry command", "invalid ClosePath"));
        }
        points = points
            .checked_add(count)
            .ok_or_else(|| invalid("MVT points", "count overflow"))?;
        if points > MAX_POINTS_PER_ITEM {
            return Err(limit("MVT points", points, MAX_POINTS_PER_ITEM));
        }
        for _ in 0..count {
            for axis in &mut coordinate {
                let encoded = read_varint(bytes, &mut cursor)?;
                if encoded > u64::from(u32::MAX) {
                    return Err(invalid("MVT coordinate", "parameter exceeds u32"));
                }
                let encoded = u32::try_from(encoded)
                    .map_err(|_| invalid("MVT coordinate", "parameter exceeds u32"))?;
                let shifted = i64::from(encoded >> 1);
                let delta = if encoded & 1 == 0 {
                    shifted
                } else {
                    -shifted - 1
                };
                *axis = axis
                    .checked_add(delta)
                    .ok_or_else(|| invalid("MVT coordinate", "coordinate addition overflow"))?;
                if *axis < 0 || *axis > i64::from(extent) {
                    return Err(invalid(
                        "MVT coordinate",
                        "coordinate lies outside the declared tile extent",
                    ));
                }
            }
        }
    }
    let complete = match geometry_type {
        1 => phase == GeometryPhase::Done,
        2 | 3 => phase == GeometryPhase::Move && geometries > 0,
        _ => false,
    };
    if !complete || points == 0 || points > MAX_POINTS_PER_ITEM {
        return Err(invalid(
            "MVT geometry parameters",
            "truncated or empty geometry",
        ));
    }
    Ok(points)
}

fn exact_local_range<'a>(
    bytes: &'a [u8],
    cursor: &mut usize,
    length: usize,
) -> Result<&'a [u8], PreflightError> {
    let start = *cursor;
    advance(bytes, cursor, length)?;
    Ok(&bytes[start..*cursor])
}

fn bounded_gzip(bytes: &[u8], maximum: usize) -> Result<Vec<u8>, PreflightError> {
    let input = std::io::Cursor::new(bytes);
    let mut decoder = flate2::bufread::GzDecoder::new(input);
    let mut output = Vec::new();
    decoder
        .by_ref()
        .take(u64::try_from(maximum).unwrap_or(u64::MAX).saturating_add(1))
        .read_to_end(&mut output)
        .map_err(|error| PreflightError::Decompression(error.to_string()))?;
    if output.len() > maximum {
        return Err(limit("decompressed bytes", output.len(), maximum));
    }
    if decoder.header().is_none() {
        return Err(invalid("gzip stream", "missing gzip header"));
    }
    if decoder.get_ref().position() != u64::try_from(bytes.len()).unwrap_or(u64::MAX) {
        return Err(invalid(
            "gzip stream",
            "trailing bytes or additional gzip members are not admitted",
        ));
    }
    Ok(output)
}

fn read_key(bytes: &[u8], cursor: &mut usize) -> Result<(u64, u8), PreflightError> {
    let key = read_varint(bytes, cursor)?;
    let field = key >> 3;
    let wire = u8::try_from(key & 0x7).unwrap_or(u8::MAX);
    if field == 0 || !matches!(wire, 0 | 1 | 2 | 5) {
        return Err(invalid("protobuf key", "invalid field number or wire type"));
    }
    Ok((field, wire))
}

fn skip_wire(bytes: &[u8], cursor: &mut usize, wire: u8) -> Result<(), PreflightError> {
    match wire {
        0 => {
            let _ = read_varint(bytes, cursor)?;
        }
        1 => advance(bytes, cursor, 8)?,
        2 => {
            let _ = read_delimited(bytes, cursor)?;
        }
        5 => advance(bytes, cursor, 4)?,
        _ => return Err(invalid("protobuf wire type", "unsupported wire type")),
    }
    Ok(())
}

fn read_delimited<'a>(bytes: &'a [u8], cursor: &mut usize) -> Result<&'a [u8], PreflightError> {
    let length = usize::try_from(read_varint(bytes, cursor)?)
        .map_err(|_| invalid("protobuf length", "length does not fit this process"))?;
    let start = *cursor;
    advance(bytes, cursor, length)?;
    Ok(&bytes[start..*cursor])
}

fn read_varint(bytes: &[u8], cursor: &mut usize) -> Result<u64, PreflightError> {
    let mut value = 0_u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes
            .get(*cursor)
            .ok_or_else(|| invalid("varint", "truncated varint"))?;
        *cursor = cursor
            .checked_add(1)
            .ok_or_else(|| invalid("varint", "cursor overflow"))?;
        if shift == 63 && byte > 1 {
            return Err(invalid("varint", "unsigned 64-bit overflow"));
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(invalid("varint", "overlong varint"))
}

fn advance(bytes: &[u8], cursor: &mut usize, length: usize) -> Result<(), PreflightError> {
    let end = cursor
        .checked_add(length)
        .ok_or_else(|| invalid("byte range", "range overflow"))?;
    if end > bytes.len() {
        return Err(invalid("byte range", "range is truncated"));
    }
    *cursor = end;
    Ok(())
}

fn exact_range(bytes: &[u8], offset: u64, length: u64) -> Result<&[u8], PreflightError> {
    let start = usize::try_from(offset)
        .map_err(|_| invalid("byte range", "offset does not fit this process"))?;
    let length = usize::try_from(length)
        .map_err(|_| invalid("byte range", "length does not fit this process"))?;
    let end = start
        .checked_add(length)
        .ok_or_else(|| invalid("byte range", "range overflow"))?;
    bytes
        .get(start..end)
        .ok_or_else(|| invalid("byte range", "range escapes file"))
}

fn checked_end(offset: u64, length: u64, file_len: usize) -> Result<u64, PreflightError> {
    let end = offset
        .checked_add(length)
        .ok_or_else(|| invalid("PMTiles range", "offset plus length overflows"))?;
    if end > u64::try_from(file_len).unwrap_or(u64::MAX) {
        return Err(invalid("PMTiles range", "range escapes file"));
    }
    Ok(end)
}

fn ranges_overlap(left: (u64, u64), right: (u64, u64)) -> Result<bool, PreflightError> {
    let left_end = left
        .0
        .checked_add(left.1)
        .ok_or_else(|| invalid("PMTiles range", "left range overflow"))?;
    let right_end = right
        .0
        .checked_add(right.1)
        .ok_or_else(|| invalid("PMTiles range", "right range overflow"))?;
    Ok(left.1 != 0 && right.1 != 0 && left.0 < right_end && right.0 < left_end)
}

fn tile_id(zoom: u8, x: u32, y: u32) -> u64 {
    TileId::from(TileCoord::new(zoom, x, y).expect("registered tile coordinate")).value()
}

fn synthetic_address(feature: &LogicalFeature) -> anyhow::Result<(u8, u32, u32)> {
    let zoom = feature
        .zoom
        .ok_or_else(|| anyhow::anyhow!("synthetic feature has no zoom"))?;
    let mut parts = feature.id.split('/');
    let id_zoom = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("synthetic feature ID has no zoom"))?
        .parse::<u8>()?;
    let x = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("synthetic feature ID has no x"))?
        .parse::<u32>()?;
    let y = parts
        .next()
        .ok_or_else(|| anyhow::anyhow!("synthetic feature ID has no y"))?
        .parse::<u32>()?;
    if zoom != id_zoom {
        anyhow::bail!("synthetic feature zoom differs from its identity")
    }
    Ok((zoom, x, y))
}

fn invalid(field: &'static str, reason: &'static str) -> PreflightError {
    PreflightError::Invalid { field, reason }
}

fn limit(resource: &'static str, observed: usize, maximum: usize) -> PreflightError {
    PreflightError::Limit {
        resource,
        observed: u64::try_from(observed).unwrap_or(u64::MAX),
        maximum: u64::try_from(maximum).unwrap_or(u64::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_varints_fail_closed() {
        let mut cursor = 0;
        assert!(read_varint(&[0x80; 10], &mut cursor).is_err());
        let mut cursor = 0;
        assert!(read_varint(&[0xff; 10], &mut cursor).is_err());
    }

    #[test]
    fn synthetic_pmtiles_is_deterministic_and_round_trips() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let first = directory.path().join("first.pmtiles");
        let second = directory.path().join("second.pmtiles");
        let features = crate::baseline::synthetic_bundle()?.features;
        build_synthetic(&first, &features)?;
        build_synthetic(&second, &features)?;
        assert_eq!(std::fs::read(&first)?, std::fs::read(&second)?);
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        let decoded = runtime.block_on(async {
            let archive = PmtilesArchive::open(&first).await?;
            archive.synthetic_features().await
        })?;
        assert_eq!(decoded.len(), 32_640);
        Ok(())
    }
}
