"""Primary USGS model-conformance checks, not recorded-event validation."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from eew_reference.ground_motion import ba08_prediction

_FIXTURE = (
    Path(__file__).resolve().parents[3]
    / "crates/eew-source/tests/fixtures/ba08-usgs-reference.json"
)


def test_ba08_matches_published_usgs_vectors() -> None:
    vectors = json.loads(_FIXTURE.read_text(encoding="utf-8"))["vectors"]
    assert len(vectors) == 440
    for row in vectors:
        i = row["input"]
        measure = row["measure"]
        result = ba08_prediction(
            magnitude=i["magnitude"]["value"],
            magnitude_scale=i["magnitude"]["scale"],
            rjb_km=i["r_jb_km"],
            vs30_mps=i["vs30_mps"],
            fault_style=i["fault_style"],
            region=i["region"],
            measure=measure["measure"].upper(),
            period_s=measure.get("period_s"),
        )
        assert result.median_si == pytest.approx(
            row["median_native"] * 9.80665, rel=0, abs=5.1e-10
        )
        assert result.model_aleatory_sigma_ln == pytest.approx(
            row["sigma_ln"], abs=1e-12
        )
        assert result.total_sigma_ln is None


@pytest.mark.parametrize(
    "scale", ["ML", "Mlr", "Ms", "ML_hutton_boore1987_development"]
)
def test_ba08_does_not_convert_magnitude_scales(scale: str) -> None:
    with pytest.raises(ValueError, match="explicit Mw"):
        ba08_prediction(
            magnitude=6,
            magnitude_scale=scale,
            rjb_km=20,
            vs30_mps=760,
            fault_style="unspecified",
            region="western_north_america_active_shallow_crust",
            measure="PGA",
        )


def test_ba08_velocity_and_spectral_units_are_explicit() -> None:
    result = ba08_prediction(
        magnitude=6,
        magnitude_scale="Mw",
        rjb_km=20,
        vs30_mps=760,
        fault_style="unspecified",
        region="western_north_america_active_shallow_crust",
        measure="PGV",
    )
    assert result.median_si > 0
    assert result.model_aleatory_sigma_ln == 0.576
    assert result.total_sigma_ln is None
