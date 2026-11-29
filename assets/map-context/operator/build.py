"""Compile public-domain geographic context into indexed, north-up terrain textures."""

import argparse
import hashlib
import json
from pathlib import Path
from zipfile import ZipFile

import numpy as np
import shapefile
from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent
HASHES = {
    "land.zip": "e547d749445eaa0964aba76738090ec88f5e63c4585122170f98c67a7ea922dc",
    "lakes.zip": "0803a06f9c3cb4671d89b68c48b142aad9366ba40f665245e12a913fbc61722a",
    "SR_HR.zip": "b2619fff2fc73c17152983c066adfaa25c4b626916b822bad2fae8bcd9be41a5",
    "places.geojson": "fd3fa867a320cbd5c5b6bb5bc550afeec2939fb2cef688e508007282a55ac42f",
    "south-bay-hillshade.png": "34ba8b399c3cccddc65865f078d23cd939ced808a1c07f60ffebbf98bd26ab70",
}


def verify(path, expected_sha256):
    with path.open("rb") as file:
        if hashlib.file_digest(file, "sha256").hexdigest() != expected_sha256:
            raise ValueError(f"Unexpected source bytes in {path.name}")


def mask_shape(draw, shape, xy, fill, background):
    # ESRI exterior rings have clockwise geographic winding.
    for first, last in zip(shape.parts, list(shape.parts[1:]) + [len(shape.points)]):
        ring = shape.points[first:last]
        if len(ring) >= 3:
            draw.polygon(
                [xy(x, y) for x, y in ring],
                fill=fill if shapefile.signed_area(ring) < 0 else background,
            )


def image(bounds, size, relief, land, lakes):
    west, south, east, north = bounds
    w, h = size

    def xy(x, y):
        return ((x - west) * w / (east - west), (north - y) * h / (north - south))

    mask = Image.new("L", size, 0)
    draw = ImageDraw.Draw(mask)
    for source, fill, back in ((land, 255, 0), (lakes, 0, 255)):
        for shape in source.iterShapes(bbox=bounds):
            mask_shape(draw, shape, xy, fill, back)
    source_px = relief.width / 360
    bbox = tuple(
        round(v)
        for v in (
            (west + 180) * source_px,
            (90 - north) * source_px,
            (east + 180) * source_px,
            (90 - south) * source_px,
        )
    )
    shade = np.asarray(
        relief.crop(bbox).resize(size, Image.Resampling.BILINEAR), dtype=np.float32
    )
    shade = np.clip((220 - shade) * 0.65, 0, 78).astype(np.uint8)
    return Image.fromarray(
        np.where(np.asarray(mask) > 0, 1 + shade, 0).astype(np.uint8)
    )


def local(shade_file):
    geo = json.loads((ROOT / "south-bay.json").read_bytes())
    west, south, east, north = geo["bounds"]
    size = (2560, 1856)

    def ring_points(ring):
        return [
            (
                (x - west) * size[0] / (east - west),
                (north - y) * size[1] / (north - south),
            )
            for x, y in ring
        ]

    mask = Image.new("L", size, 0)
    draw = ImageDraw.Draw(mask)
    for key, fill in (("land", 1), ("parks", 81), ("airports", 161), ("water", 0)):
        for ring in geo[key]:
            draw.polygon(
                ring_points(ring["points"] if isinstance(ring, dict) else ring),
                fill=fill,
            )
    base = np.asarray(mask)
    shade = np.asarray(
        Image.open(shade_file).convert("L").resize(size, Image.Resampling.BILINEAR),
        dtype=np.float32,
    )
    shade = np.clip((242 - shade) * 0.82, 0, 78).astype(np.uint8)
    Image.fromarray(np.where(base > 0, base + shade, 0).astype(np.uint8)).save(
        ROOT / "south-bay.png", optimize=True
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("inputs", type=Path)
    args = parser.parse_args()
    for name, expected in HASHES.items():
        verify(args.inputs / name, expected)
    verify(
        ROOT / "south-bay.json",
        "354f6c7c53bb97b55149e5d60746024468c36156e386fb5e1596c20251a14941",
    )
    Image.MAX_IMAGE_PIXELS = 250_000_000
    with ZipFile(args.inputs / "SR_HR.zip") as z, z.open("SR_HR.tif") as tif:
        relief = Image.open(tif).convert("L")
    with (
        shapefile.Reader(str(args.inputs / "land.zip")) as land,
        shapefile.Reader(str(args.inputs / "lakes.zip")) as lakes,
    ):
        for name, box, dims in [
            ("world", (-180, -90, 180, 90), (8192, 4096)),
            ("western", (-125, 31, -112, 43), (1300, 1200)),
            ("japan", (122, 23, 150, 47), (2240, 1920)),
        ]:
            image(box, dims, relief, land, lakes).save(
                ROOT / (name + ".png"), optimize=True
            )
    features = json.loads((args.inputs / "places.geojson").read_bytes())["features"]
    places = []
    for item in features:
        p = item["properties"]
        lon, lat = item["geometry"]["coordinates"]
        places.append(
            [p["scalerank"], -p["pop_max"], p["name"], round(lon, 4), round(lat, 4)]
        )
    places.sort()
    (ROOT / "places.json").write_text(
        json.dumps(
            [[r, n, x, y] for r, _, n, x, y in places],
            ensure_ascii=False,
            separators=(",", ":"),
        )
        + "\n",
        encoding="utf8",
        newline="\n",
    )
    Image.open(ROOT / "world.png").resize((1024, 512), Image.Resampling.NEAREST).save(
        ROOT / "overview.png", optimize=True
    )
    local(args.inputs / "south-bay-hillshade.png")


if __name__ == "__main__":
    main()
