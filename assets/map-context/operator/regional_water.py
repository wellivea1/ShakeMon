"""Fetch and polygonize regional ESA WorldCover 2021 v200 permanent-water samples.

Regional samples use published overviews of immutable, versioned COGs. No-data
is a third state and always preserves the broader geographic context.
"""

import argparse
import hashlib
import math
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from itertools import pairwise
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

import numpy as np
from PIL import Image
from scipy.ndimage import gaussian_filter
from shapely import make_valid, union_all
from shapely.geometry import Polygon, box

ROOT = Path(__file__).resolve().parent
LOCK = ROOT / "water-sources.sha256"
REGIONS = [
    ("france", (-5.8, 41, 9.9, 51.5), 16),
    ("california", (-121.25, 31.5, -115, 36.5), 16),
    ("provence", (4.75, 42.95, 6.35, 43.57), 4),
    ("leman", (5.97, 46.16, 7.01, 46.58), 4),
]


# ESA WorldCover v200 has no tile for these oceanic islands. MLIT publishes
# the shoreline enclosing the Tokyo administrative polygons under CC BY 4.0.
BONIN = (141.95, 26.50, 142.45, 27.35)
MLIT = "N03-20260101_13_GML.zip"
MLIT_URL = "https://nlftp.mlit.go.jp/ksj/gml/data/N03/N03-2026/" + MLIT
MLIT_SHA256 = "94f10b26256566db970dd74b09d614f059c1e8a432f9244ac9c4add76c32ff16"


def island_coast(cache):
    import shapefile
    from rasterio.warp import transform_geom
    from shapely.geometry import shape

    path = cache / MLIT
    if hashlib.sha256(path.read_bytes()).hexdigest() != MLIT_SHA256:
        raise ValueError("Unexpected Japanese administrative land geometry")
    extent = box(*BONIN)
    with shapefile.Reader(str(path)) as reader:
        fragments = [
            make_valid(shape(transform_geom("EPSG:6668", "EPSG:4326", feature.__geo_interface__)))
            for feature in reader.iterShapes(bbox=BONIN)
        ]
    if not fragments:
        raise ValueError("The pinned Tokyo file lacks the Ogasawara shoreline")
    return extent.difference(union_all(fragments)).simplify(0.000025, preserve_topology=True)


def chunks():
    for name, (west, south, east, north), factor in REGIONS:
        for y in range(math.floor(south), math.ceil(north)):
            for x in range(math.floor(west), math.ceil(east)):
                w, s, e, n = max(west, x), max(south, y), min(east, x + 1), min(north, y + 1)
                px, py = x // 3 * 3, y // 3 * 3
                tag = (
                    f"{'N' if py >= 0 else 'S'}{abs(py):02d}{'E' if px >= 0 else 'W'}{abs(px):03d}"
                )
                url = f"https://esa-worldcover.s3.eu-central-1.amazonaws.com/v200/2021/map/ESA_WorldCover_10m_2021_v200_{tag}_Map.tif"
                yield f"{name}/{x}_{y}.png", (w, s, e, n), factor, url, (px, py)


def acquire(cache):
    import certifi
    import rasterio
    from rasterio.windows import from_bounds

    cache.mkdir(parents=True, exist_ok=True)
    if not (cache / MLIT).exists():
        with urlopen(MLIT_URL, timeout=60) as response:
            content = response.read(20 * 1024 * 1024)
        if hashlib.sha256(content).hexdigest() != MLIT_SHA256:
            raise ValueError("Unexpected MLIT archive")
        (cache / MLIT).write_bytes(content)
    groups = defaultdict(list)
    for name, bounds, factor, url, _ in chunks():
        if not (cache / name).exists():
            groups[url].append((name, bounds, factor))

    def read(group):
        url, items = group
        try:
            with urlopen(Request(url, method="HEAD"), timeout=25):
                pass
        except HTTPError as exc:
            if exc.code != 404:
                raise
            # The public catalogue omits tiles without coverage.
            for name, _, _ in items:
                path = cache / name
                path.parent.mkdir(parents=True, exist_ok=True)
                Image.new("L", (1, 1), 0).save(path)
            return
        with (
            rasterio.Env(
                GDAL_DISABLE_READDIR_ON_OPEN="EMPTY_DIR",
                GDAL_HTTP_TIMEOUT="50",
                GDAL_HTTP_MAX_RETRY="2",
                CURL_CA_BUNDLE=certifi.where(),
            ),
            rasterio.open(url) as ds,
        ):
            if ds.crs.to_epsg() != 4326 or ds.shape != (36000, 36000) or ds.nodata != 0:
                raise ValueError(f"Unexpected WorldCover geography: {url}")
            for name, bounds, factor in items:
                window = from_bounds(*bounds, ds.transform)
                h = max(1, round(window.height / factor))
                w = max(1, round(window.width / factor))
                classes = ds.read(
                    1,
                    window=window,
                    out_shape=(h, w),
                    resampling=rasterio.enums.Resampling.nearest,
                )
                path = cache / name
                path.parent.mkdir(parents=True, exist_ok=True)
                Image.fromarray(
                    np.where(classes == 0, 0, np.where(classes == 80, 2, 1)).astype(np.uint8)
                ).save(path)

    with ThreadPoolExecutor(max_workers=3) as pool:
        list(pool.map(read, groups.items()))


def hashes(cache):
    return [
        f"{hashlib.sha256((cache / name).read_bytes()).hexdigest()}  {name}"
        for name, *_ in chunks()
    ]


def contour(mask, bounds):
    from contourpy import contour_generator

    if mask.all():
        return box(*bounds)
    if not mask.any():
        return Polygon()
    west, south, east, north = bounds
    h, w = mask.shape
    dx = (east - west) / w
    dy = (north - south) / h
    # Use fractional coverage solely to trace the cartographic waterline.
    # Half-cell padding brings it to the extent shared with the next chunk.
    z = gaussian_filter(np.pad(mask.astype(np.float32), 1, mode="edge"), 0.8)
    xs = west + (np.arange(w + 2) - 0.5) * dx
    ys = north - (np.arange(h + 2) - 0.5) * dy
    gen = contour_generator(x=xs, y=ys, z=z, fill_type="OuterOffset")
    rings, offsets = gen.filled(0.5, 1.1)
    polys = []
    for points, ends in zip(rings, offsets, strict=True):
        parts = [points[a:b] for a, b in pairwise(ends)]
        poly = Polygon(parts[0], parts[1:]).simplify(0.7 * min(dx, dy), preserve_topology=True)
        if not poly.is_valid:
            poly = make_valid(poly)
        if poly.area > dx * dy:
            polys.append(poly)
    return union_all(polys).intersection(box(*bounds))


def overrides(cache):
    if hashes(cache) != LOCK.read_text(encoding="utf8").splitlines():
        raise ValueError("WorldCover inputs differ from water-sources.sha256")
    patches = defaultdict(list)
    for name, bounds, _, _, (west, south) in chunks():
        with Image.open(cache / name) as img:
            arr = np.asarray(img)
        if not arr.any():
            continue
        # Preserve all unknown coverage, including small holes in a valid map.
        if np.all(arr != 0):
            known = box(*bounds)
        else:
            from rasterio.features import shapes
            from rasterio.transform import from_bounds
            from shapely.geometry import shape

            valid = (arr != 0).astype(np.uint8)
            known = union_all(
                [
                    shape(g)
                    for g, _ in shapes(
                        valid,
                        mask=valid.astype(bool),
                        transform=from_bounds(*bounds, arr.shape[1], arr.shape[0]),
                    )
                ]
            )
        wet = contour(arr == 2, bounds).intersection(known)
        patches[(west, south)].append((known, wet))
    coast = island_coast(cache)
    for south in (24, 27):
        cell = box(141, south, 144, south + 3)
        patches[(141, south)].append((box(*BONIN).intersection(cell), coast.intersection(cell)))
    return patches


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cache", type=Path)
    args = parser.parse_args()
    acquire(args.cache)
    if hashes(args.cache) != LOCK.read_text(encoding="utf8").splitlines():
        raise SystemExit("WorldCover sample identities differ")
