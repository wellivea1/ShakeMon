"""Pack a display-only mip pyramid into the right-hand margin of a grayscale PNG."""

import numpy as np
from PIL import Image


def pyramid(source, indexed_world=False):
    width, height = source.size
    packed = Image.new("L", (width + (width + 1) // 2, height))
    packed.paste(source)
    level = np.asarray(source)
    row = 0
    while max(level.shape) > 256:
        h, w = level.shape
        size = ((w + 1) // 2, (h + 1) // 2)
        # Equal geographic extents at every level, including odd dimensions.
        # Track wet coverage independently from dry relief on the world map.
        valid = level != (0 if indexed_world else 255)
        weights = np.asarray(
            Image.fromarray(valid.astype(np.float32)).resize(size, Image.Resampling.BOX)
        )
        total = np.asarray(
            Image.fromarray(np.where(valid, level, 0).astype(np.float32)).resize(
                size, Image.Resampling.BOX
            )
        )
        mean = np.rint(total / np.maximum(weights, 1e-8))
        threshold = 0.5 if indexed_world else 0.001
        level = np.where(weights >= threshold, mean, 0 if indexed_world else 255).astype(np.uint8)
        packed.paste(Image.fromarray(level), (width, row))
        row += size[1]
    return packed
