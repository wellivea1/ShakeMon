"""Build the offline western US display context from pinned Natural Earth inputs.

Usage: python build.py INPUT_DIRECTORY
Requires Pillow and pyshp. Output is written alongside this script.
"""
import hashlib
import json
import sys
import zipfile
from pathlib import Path

import shapefile
from PIL import Image

ROOT = Path(__file__).resolve().parent
WEST, SOUTH, EAST, NORTH = -125, 31, -112, 43
INPUTS = {
    "SR_HR.zip": "b2619fff2fc73c17152983c066adfaa25c4b626916b822bad2fae8bcd9be41a5",
    "roads.zip": "880b235383a1e1ccf33f4ea6f82b6755a2ffbce07e3974e412b43e88fe954ae9",
    "places.geojson": "fd3fa867a320cbd5c5b6bb5bc550afeec2939fb2cef688e508007282a55ac42f",
}


def build(inputs):
    for name, expected in INPUTS.items():
        with (inputs / name).open("rb") as source:
            if hashlib.file_digest(source, "sha256").hexdigest() != expected:
                raise ValueError(f"Unexpected source bytes in {name}")

    with zipfile.ZipFile(inputs / "SR_HR.zip") as source:
        # Source is global geographic, 60 pixels per degree. The world file
        # locates the centre of the upper-left pixel half a pixel inside.
        transform = list(map(float, source.read("SR_HR.tfw").split()))
        if any(abs(a - b) > 1e-10 for a, b in zip(
            transform, [1/60, 0, 0, -1/60, -180+1/120, 90-1/120], strict=True
        )):
            raise ValueError("Unexpected source grid transform")
        Image.MAX_IMAGE_PIXELS = 21600 * 10800
        with source.open("SR_HR.tif") as stream, Image.open(stream) as raster:
            if raster.mode != "L" or raster.size != (21600, 10800):
                raise ValueError("Unexpected relief raster")
            raster.crop(((WEST+180)*60, (90-NORTH)*60, (EAST+180)*60,
                         (90-SOUTH)*60)).save(ROOT / "relief.png")

    roads = []
    with shapefile.Reader(str(inputs / "roads.zip")) as source:
        for row in source.iterShapeRecords(bbox=[WEST, SOUTH, EAST, NORTH]):
            if row.record.type != "Major Highway" or row.record.scalerank > 6:
                continue
            shape = row.shape
            parts = list(shape.parts) + [len(shape.points)]
            for start, end in zip(parts, parts[1:]):
                points = [[round(x, 4), round(y, 4)] for x, y in shape.points[start:end]]
                if len(points) >= 2:
                    xs, ys = zip(*points)
                    roads.append([[min(xs), min(ys), max(xs), max(ys)], points])
    places = []
    for feature in json.loads((inputs / "places.geojson").read_bytes())["features"]:
        x, y = feature["geometry"]["coordinates"]
        if WEST <= x <= EAST and SOUTH <= y <= NORTH:
            props = feature["properties"]
            places.append((props["scalerank"], -props["pop_max"], props["name"], x, y))
    labels = [[name, [x, y]] for _, _, name, x, y in sorted(places)]
    (ROOT / "detail.json").write_bytes(json.dumps([roads, labels],
        ensure_ascii=False, separators=(",", ":")).encode("utf-8") + b"\n")


if __name__ == "__main__":
    build(Path(sys.argv[1]))
