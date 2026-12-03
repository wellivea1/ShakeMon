"""Clip Natural Earth and TIGER water polygons to the offline display grid."""

import argparse
import gzip
import hashlib
import json
from pathlib import Path

import mapbox_earcut
import numpy as np
import shapefile
from regional_water import overrides
from shapely import STRtree, clip_by_rect, make_valid, union_all
from shapely.geometry import Polygon, box, shape

ROOT = Path(__file__).resolve().parent
STEP = 3
LAND = "e547d749445eaa0964aba76738090ec88f5e63c4585122170f98c67a7ea922dc"
LAKES = "0803a06f9c3cb4671d89b68c48b142aad9366ba40f665245e12a913fbc61722a"
LOCAL = "354f6c7c53bb97b55149e5d60746024468c36156e386fb5e1596c20251a14941"


def verified(path, digest):
    with path.open("rb") as file:
        if hashlib.file_digest(file, "sha256").hexdigest() != digest:
            raise ValueError(f"Unexpected geometry source: {path.name}")
    return path


def polygons(geometry):
    if geometry.is_empty:
        return
    if geometry.geom_type == "Polygon":
        yield geometry
    elif hasattr(geometry, "geoms"):
        for item in geometry.geoms:
            yield from polygons(item)


def source_index(path, digest):
    parts = []
    with shapefile.Reader(str(verified(path, digest))) as reader:
        for item in reader.iterShapes():
            parts.extend(polygons(make_valid(shape(item.__geo_interface__))))
    return STRtree(parts)


def clip(index, area):
    pieces = []
    for i in index.query(area):
        geom = index.geometries[i]
        if geom.covers(area):
            return area
        part = clip_by_rect(geom, *area.bounds)
        if not part.is_valid:
            part = make_valid(part)
        pieces.extend(polygons(part))
    return union_all(pieces)


def mesh(geometry, west, south):
    points, triangles, ends = [], [], []
    for poly in polygons(geometry):
        verts = []
        rings = []
        for ring in [poly.exterior, *poly.interiors]:
            coords = np.array(ring.coords, dtype=np.float64)[:-1, :2]
            verts.extend(coords)
            rings.append(len(verts))
        vertices = np.asarray(verts)
        indices = mapbox_earcut.triangulate_float64(vertices, np.array(rings, dtype=np.uint32))
        if not len(indices):
            continue
        base = len(points)
        triangles.extend((indices + base).tolist())
        ends.extend(base + end for end in rings)
        packed = np.rint((vertices - [west, south]) * (65535 / STEP))
        points.extend(np.clip(packed, 0, 65535).astype(np.uint16).tolist())
    return points, triangles, ends


def build(inputs, water_cache):
    regions = overrides(water_cache)
    land = source_index(inputs / "land.zip", LAND)
    lakes = source_index(inputs / "lakes.zip", LAKES)
    local = json.loads(verified(ROOT / "south-bay.json", LOCAL).read_bytes())
    bay = box(*local["bounds"])

    def local_polygons(key):
        return union_all(
            [make_valid(Polygon(r["points"] if isinstance(r, dict) else r)) for r in local[key]]
        )

    water = bay.difference(local_polygons("land")).union(local_polygons("water")).intersection(bay)
    parks, airports = local_polygons("parks"), local_polygons("airports")
    records = []
    for row, south in enumerate(range(-90, 90, STEP)):
        for col, west in enumerate(range(-180, 180, STEP)):
            area = box(west, south, west + STEP, south + STEP)
            cell = row * (360 // STEP) + col
            wet = area.difference(clip(land, area)).union(clip(lakes, area)).intersection(area)
            for known, detail in regions.get((west, south), []):
                wet = wet.difference(known).union(detail)
            if bay.intersects(area):
                wet = wet.difference(bay).union(water.intersection(area))
                for role, geo in [(1, parks), (2, airports)]:
                    detail = geo.intersection(area).intersection(bay)
                    if detail.area:
                        records.append([cell, role, *mesh(detail, west, south)])
            if wet.area >= area.area - 1e-12:
                records.append([cell, 0, [], [], []])
            elif wet.area > 1e-12:
                records.append([cell, 0, *mesh(wet, west, south)])
    raw = json.dumps(records, separators=(",", ":")).encode("ascii")
    target = ROOT / "surface-mesh.json.gz"
    target.write_bytes(gzip.compress(raw, compresslevel=9, mtime=0))
    print(
        f"{len(records)} geographic cells/layers; {len(raw):,} JSON bytes, {target.stat().st_size:,} compressed"
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", type=Path)
    parser.add_argument("water_cache", type=Path)
    args = parser.parse_args()
    build(args.inputs, args.water_cache)
