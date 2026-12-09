"""Build app-icon.svg and app-icon.ico from mark.svg (standard library only).

The mark is centered on its ink bounds inside the rounded tile. Each icon size
is rendered at its own pixel size, not scaled from a larger image. Sizes up to
32 px shift the mark by a fraction of a pixel to land the strokes on whole
pixels and keep a minimum stroke width. Sizes up to 96 px are stored as
uncompressed bitmaps, which Windows Installer dialogs and older shell paths
read; 256 px is PNG.
"""

import math
import re
import struct
import zlib
from pathlib import Path

root = Path(__file__).resolve().parent
TILE = (0x18, 0x36, 0x38)
INK = (0xDA, 0xE9, 0xD8)
CORNER = 8.0  # tile corner radius in 64-unit icon space
SCALE = 0.85  # mark units to icon units
STROKE = 4.0  # mark units
SIZES = (256, 96, 64, 48, 40, 32, 24, 20, 16)

traces = [
    [tuple(float(v) for v in pair.split(",")) for pair in points.split()]
    for points in re.findall(r'points="([^"]+)"', (root / "mark.svg").read_text("utf8"))
]
half = STROKE / 2
ink_x = (min(x for t in traces for x, _ in t) - half, max(x for t in traces for x, _ in t) + half)
ink_y = (min(y for t in traces for _, y in t) - half, max(y for t in traces for _, y in t) + half)
OFFSET = (
    round(32 - SCALE * (ink_x[0] + ink_x[1]) / 2, 3),
    round(32 - SCALE * (ink_y[0] + ink_y[1]) / 2, 3),
)
segments = [(a, b) for t in traces for a, b in zip(t, t[1:])]


def svg() -> str:
    body = (root / "mark.svg").read_text("utf8").split("<g ", 1)[1].split("</svg>", 1)[0]
    body = body.replace('stroke="currentColor"', 'stroke="#%02x%02x%02x"' % INK)
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" role="img" aria-labelledby="title">\n'
        '  <title id="title">ShakeMon application icon</title>\n'
        '  <rect width="64" height="64" rx="8" fill="#%02x%02x%02x"/>\n' % TILE
        + f'  <g transform="translate({OFFSET[0]:g} {OFFSET[1]:g}) scale({SCALE:g})">\n'
        + "  <g "
        + body.rstrip()
        + "\n  </g>\n</svg>\n"
    )


def distance(px: float, py: float, a, b) -> float:
    dx, dy = b[0] - a[0], b[1] - a[1]
    t = max(0.0, min(1.0, ((px - a[0]) * dx + (py - a[1]) * dy) / (dx * dx + dy * dy)))
    return math.hypot(px - a[0] - dx * t, py - a[1] - dy * t)


def render(size: int, shift=(0.0, 0.0)):
    """Coverage of tile and ink per pixel, by supersampling in icon space."""
    unit = size / 64  # pixels per icon unit
    stroke_px = max(STROKE * SCALE * unit, 1.3)
    reach = stroke_px / 2 / (SCALE * unit)  # half stroke in mark units
    samples = 16 if size <= 32 else 8 if size <= 96 else 3
    ox, oy = OFFSET[0] + shift[0] / unit, OFFSET[1] + shift[1] / unit
    boxes = [
        (min(a[0], b[0]) - reach, max(a[0], b[0]) + reach, min(a[1], b[1]) - reach, max(a[1], b[1]) + reach, a, b)
        for a, b in segments
    ]
    tile, ink = [], []
    for row in range(size):
        for column in range(size):
            inside = stroked = 0
            for sy in range(samples):
                for sx in range(samples):
                    x = (column + (sx + 0.5) / samples) / unit
                    y = (row + (sy + 0.5) / samples) / unit
                    cx = min(max(x, CORNER), 64 - CORNER)
                    cy = min(max(y, CORNER), 64 - CORNER)
                    if math.hypot(x - cx, y - cy) > CORNER:
                        continue
                    inside += 1
                    mx, my = (x - ox) / SCALE, (y - oy) / SCALE
                    if any(
                        x0 <= mx <= x1 and y0 <= my <= y1 and distance(mx, my, a, b) <= reach
                        for x0, x1, y0, y1, a, b in boxes
                    ):
                        stroked += 1
            total = samples * samples
            tile.append(inside / total)
            ink.append(stroked / max(inside, 1))
    return tile, ink


def softness(ink) -> float:
    return sum(c * (1 - c) for c in ink)


def best(size: int):
    if size > 32:
        return render(size)
    steps = [i / 8 for i in range(-4, 5)]
    trials = ((softness(render(size, (dx, dy))[1]), abs(dx) + abs(dy), (dx, dy)) for dx in steps for dy in steps)
    return render(size, min(trials)[2])


def rgba(tile, ink):
    pixels = []
    for alpha, cover in zip(tile, ink):
        colour = [round(t + (i - t) * cover) for t, i in zip(TILE, INK)]
        pixels.append((*colour, round(255 * alpha)))
    return pixels


def png(size: int, pixels) -> bytes:
    raw = b"".join(b"\0" + bytes(v for p in pixels[r * size:(r + 1) * size] for v in p) for r in range(size))

    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def dib(size: int, pixels) -> bytes:
    colour = b"".join(
        bytes((p[2], p[1], p[0], p[3])) for r in reversed(range(size)) for p in pixels[r * size:(r + 1) * size]
    )
    mask = bytes(((size + 31) // 32) * 4 * size)
    header = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, len(colour) + len(mask), 0, 0, 0, 0)
    return header + colour + mask


images = []
for size in SIZES:
    pixels = rgba(*best(size))
    images.append((size, png(size, pixels) if size >= 256 else dib(size, pixels)))
directory = struct.pack("<HHH", 0, 1, len(images))
offset = 6 + 16 * len(images)
payload = b""
for size, data in images:
    directory += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset + len(payload))
    payload += data
(root / "app-icon.ico").write_bytes(directory + payload)
(root / "app-icon.svg").write_bytes(svg().encode("utf8"))
print("mark offset", OFFSET, "sizes", [size for size, _ in images])
