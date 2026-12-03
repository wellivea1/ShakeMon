"""Build packaged relief from pinned USGS exports and Mapzen elevation tiles.

The console never calls either service. Run with --fetch to populate a local cache.
"""

import argparse
import hashlib
import io
import math
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import urlencode
from urllib.request import Request, urlopen

import numpy as np
from PIL import Image
from pyramid import pyramid

ROOT = Path(__file__).resolve().parent
LOCK = ROOT / "relief-sources.sha256"
# Bounds in EPSG:4326, output dimensions, and Terrarium zoom (None for 3DEP).
REGIONS = {
    "western": ((-125, 31, -112, 43), (2080, 1920), 8),
    "japan": ((122, 23, 150, 47), (3920, 3360), 8),
    "france": ((-5.8, 41, 9.9, 51.5), (3925, 2625), 9),
    "southeast-france": ((4.4, 42.9, 7.7, 46.6), (1980, 2220), 10),
    "ogasawara": ((141.95, 26.50, 142.45, 27.35), (650, 1105), 11),
    "southern-california": ((-121.25, 31.5, -115, 36.5), (4000, 3200), None),
    "south-bay": ((-119.3, 33.1, -117.3, 34.55), (4000, 2900), None),
}
S3 = "https://s3.amazonaws.com/elevation-tiles-prod/terrarium/"
USGS = (
    "https://elevation.nationalmap.gov/arcgis/rest/services/3DEPElevation/ImageServer/exportImage"
)


def raster_xy(lon, lat, zoom):
    span = 256 * (2**zoom)
    return (lon + 180) * (span / 360), (1 - np.arcsinh(np.tan(np.radians(lat))) / math.pi) * (
        span / 2
    )


def tile_extent(bounds, zoom):
    west, south, east, north = bounds
    left, top = raster_xy(west, north, zoom)
    right, bottom = raster_xy(east, south, zoom)
    # Include the neighbouring samples needed by interpolation at the edge.
    return tuple(math.floor(v / 256) for v in (left - 2, top - 2, right + 2, bottom + 2))


def inputs():
    paths = {}
    for name, (bounds, size, zoom) in REGIONS.items():
        if zoom is None:
            query = urlencode(
                {
                    "bbox": ",".join(map(str, bounds)),
                    "bboxSR": 4326,
                    "imageSR": 4326,
                    "size": ",".join(map(str, size)),
                    "format": "png32",
                    "f": "image",
                    "renderingRule": '{"rasterFunction":"Hillshade Multidirectional"}',
                    "interpolation": "RSP_BilinearInterpolation",
                    "adjustAspectRatio": "false",
                }
            )
            paths[f"3dep/{name}.png"] = USGS + "?" + query
        else:
            x0, y0, x1, y1 = tile_extent(bounds, zoom)
            for x in range(x0, x1 + 1):
                for y in range(y0, y1 + 1):
                    suffix = f"{zoom}/{x}/{y}.png"
                    paths["terrarium/" + suffix] = S3 + suffix
    return paths


def fetch(cache, pair):
    name, url = pair
    path = cache / name
    if path.exists():
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    for attempt in range(3):
        try:
            request = Request(url, headers={"User-Agent": "ShakeMon offline cartography builder"})
            with urlopen(request, timeout=120) as response:
                content = response.read(48 * 1024 * 1024 + 1)
            if len(content) > 48 * 1024 * 1024:
                raise ValueError("Oversized terrain response")
            with Image.open(io.BytesIO(content)) as img:
                img.verify()
            path.write_bytes(content)
            return
        except (OSError, ValueError):
            if attempt == 2:
                raise
            time.sleep(1 + 2 * attempt)


def read_elevations(cache, bounds, zoom):
    x0, y0, x1, y1 = tile_extent(bounds, zoom)
    heights = np.empty(((y1 - y0 + 1) * 256, (x1 - x0 + 1) * 256), dtype=np.float32)
    for x in range(x0, x1 + 1):
        for y in range(y0, y1 + 1):
            with Image.open(cache / f"terrarium/{zoom}/{x}/{y}.png") as tile:
                if tile.mode != "RGB" or tile.size != (256, 256):
                    raise ValueError("Unexpected Terrarium encoding")
                rgb = np.asarray(tile, dtype=np.float32)
            j, i = (y - y0) * 256, (x - x0) * 256
            heights[j : j + 256, i : i + 256] = (
                rgb[:, :, 0] * 256 + rgb[:, :, 1] + rgb[:, :, 2] / 256 - 32768
            )
    return heights, x0, y0


def terrain(cache, bounds, size, zoom):
    heights, x0, y0 = read_elevations(cache, bounds, zoom)
    # Shade at the source spacing before filtering. Mercator pixels have the
    # same ground spacing on both axes at a given latitude.
    n = 256 * 2**zoom
    world_y = y0 * 256 + np.arange(heights.shape[0]) + 0.5
    latitudes = np.arctan(np.sinh(math.pi * (1 - 2 * world_y / n)))
    metres = (40075016.686 / n * np.cos(latitudes)).astype(np.float32)[:, None]
    down, east = np.gradient(heights)
    down /= metres
    east /= metres
    norm = np.sqrt(1 + down * down + east * east)
    # Primary northwest light and a softer northeast light preserve ridges
    # of both orientations. Flat land is the paper base.
    illumination = (0.72 + 0.38 * east + 0.52 * down) / norm
    shadow = np.clip(8 + (0.72 - illumination) * 185, 0, 145).astype(np.uint8)
    # Sample geographic pixel centres. Each row has a different Mercator y.
    west, south, east_deg, north = bounds
    width, height = size
    xs, _ = raster_xy(west + (np.arange(width) + 0.5) * (east_deg - west) / width, north, zoom)
    xs = xs - 256 * x0 - 0.5
    # Lanczos has a low-pass footprint when reducing the source. Reproject in
    # short strips so that latitude remains accurate between Mercator rows.
    img = Image.fromarray(shadow)
    output = Image.new("L", size)
    xstep = xs[1] - xs[0]
    for y in range(0, height, 8):
        end = min(y + 8, height)
        _, yedges = raster_xy(west, north - np.array([y, end]) * (north - south) / height, zoom)
        box = (
            xs[0] + 0.5 - xstep / 2,
            yedges[0] - 256 * y0,
            xs[-1] + 0.5 + xstep / 2,
            yedges[1] - 256 * y0,
        )
        strip = img.resize((width, end - y), Image.Resampling.LANCZOS, box=box)
        output.paste(strip, (0, y))
    return output


def build(cache):
    for name, (bounds, size, zoom) in REGIONS.items():
        if zoom is None:
            with Image.open(cache / f"3dep/{name}.png") as source:
                if source.size != size:
                    raise ValueError(f"Wrong 3DEP extent size for {name}: {source.size}")
                rgba = np.asarray(source.convert("RGBA"))
                shade = np.clip((241 - rgba[:, :, 0].astype(np.float32)) * 0.86, 0, 145)
                image = Image.fromarray(np.where(rgba[:, :, 3] == 0, 255, shade).astype(np.uint8))
        else:
            image = terrain(cache, bounds, size, zoom)
        pyramid(image).save(ROOT / f"{name}.png", optimize=True)
        print(name, image.size, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cache", type=Path)
    parser.add_argument("--fetch", action="store_true")
    args = parser.parse_args()
    sources = inputs()
    if args.fetch:
        with ThreadPoolExecutor(max_workers=4) as workers:
            list(workers.map(lambda pair: fetch(args.cache, pair), sources.items()))
    expected = LOCK.read_text().splitlines()
    actual = [
        f"{hashlib.sha256((args.cache / name).read_bytes()).hexdigest()}  {name}"
        for name in sorted(sources)
    ]
    if actual != expected:
        raise ValueError("Relief inputs differ from relief-sources.sha256")
    build(args.cache)


if __name__ == "__main__":
    main()
