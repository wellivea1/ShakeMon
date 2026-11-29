"""Outline the ShakeMon wordmark with the bundled Inter face (fontTools)."""

from pathlib import Path

from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.ttLib import TTFont

root = Path(__file__).resolve().parent
font = TTFont(root.parents[1] / "apps/eew-console/assets/fonts/Inter-Regular.ttf")
cmap = font.getBestCmap()
glyphs = font.getGlyphSet()
upem = font["head"].unitsPerEm
scale = 36 / upem
tracking = -0.024 * upem
mark = (
    (root / "mark.svg")
    .read_text(encoding="utf8")
    .split("<g ", 1)[1]
    .split("</svg>", 1)[0]
)
parts = [
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 254 64" role="img" aria-labelledby="title">',
    '  <title id="title">ShakeMon</title>',
    "  <g " + mark.strip(),
]
x = 70
for character in "ShakeMon":
    name = cmap[ord(character)]
    glyph = glyphs[name]
    pen = SVGPathPen(glyphs)
    glyph.draw(pen)
    parts.append(
        f'  <path fill="currentColor" transform="translate({x:.4f} 43) scale({scale:.8f} {-scale:.8f})" d="{pen.getCommands()}"/>'
    )
    x += (font["hmtx"][name][0] + tracking) * scale
parts[0] = parts[0].replace("254 64", f"{x + 4:.1f} 64")
parts.append("</svg>")
(root / "wordmark.svg").write_text(
    "\n".join(parts) + "\n", encoding="utf8", newline="\n"
)
