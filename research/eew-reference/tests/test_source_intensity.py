"""Pinned primary component expectations and independent authored conversions."""

from __future__ import annotations

import json
import math
from pathlib import Path
from typing import cast

import pytest

from eew_reference.source_intensity import Measure, conditional_intensity

_FIXTURE = (
    Path(__file__).resolve().parents[3]
    / "crates/eew-products/tests/fixtures/source-intensity-reference.json"
)


def test_primary_component_oracle() -> None:
    vectors = json.loads(_FIXTURE.read_text(encoding="utf-8"))["primary_vectors"]
    assert len(vectors) == 12
    for row in vectors:
        result = conditional_intensity(
            cast(Measure, row["measure"]),
            row["amplitude_si"],
            row["mw"],
            row["rrup_km"],
        )
        assert math.log(result.larger_horizontal_amplitude_si) == pytest.approx(
            row["expected_ln_amplitude"], abs=5.1e-9
        )
        assert result.total_sigma_mmi is None


@pytest.mark.parametrize(
    "amplitude,mw,distance",
    [
        (0.0, 6.0, 10.0),
        (math.nan, 6.0, 10.0),
        (1.0, math.nan, 10.0),
        (1.0, 1.9, 10.0),
        (1.0, 9.1, 10.0),
        (1.0, 6.0, -1.0),
        (1.0, 6.0, 400.1),
    ],
)
def test_scope_refusals(amplitude: float, mw: float, distance: float) -> None:
    with pytest.raises(ValueError):
        conditional_intensity("pga", amplitude, mw, distance)
