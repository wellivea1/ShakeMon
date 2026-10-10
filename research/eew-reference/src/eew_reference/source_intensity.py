"""Narrow conditional GMRotI50-to-larger-horizontal reference, not selection.

Boore-Kishida 2017 LargerGM50 PGA/PGV rows from public-domain USGS ShakeMap
24eb3ff3274a475f4189160a3eb37b90114770ed. Preserve conversion scatter separately
from input-model and GMICE scatter; do not compute total uncertainty.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Literal

from .intensity import MmiEstimate, mmi_from_pga, mmi_from_pgv

Measure = Literal["pga", "pgv"]
_COEFFICIENTS = {
    "pga": (
        0.101199308326899,
        0.115947896009042,
        -0.0124559728277706,
        -0.00503384934694965,
        -0.00268300899259115,
    ),
    "pgv": (
        0.112105923493823,
        0.137480668977252,
        -0.0153151923505167,
        0.00273368041271849,
        -0.000916611151481212,
    ),
}


@dataclass(frozen=True, slots=True)
class ConditionalIntensity:
    """Conversion at the conditional amplitude; each scatter keeps its units."""

    ln_larger_over_gmroti50: float
    larger_horizontal_amplitude_si: float
    conversion_sigma_ln: float
    reference_distance_km: float
    distance_floor_applied: bool
    estimate: MmiEstimate
    total_sigma_mmi: None = None


def conditional_intensity(
    measure: Measure,
    amplitude_si: float,
    mw: float,
    rrup_km: float,
) -> ConditionalIntensity:
    """No Mw or upper-distance clipping; primary 0.01 km floor is explicit."""
    if (
        measure not in _COEFFICIENTS
        or not math.isfinite(amplitude_si)
        or amplitude_si <= 0
        or not 2 <= mw <= 9
        or not math.isfinite(rrup_km)
        or not 0 <= rrup_km <= 400
    ):
        raise ValueError(
            "requires PGA/PGV, positive finite SI amplitude, Mw 2-9 and Rrup 0-400 km"
        )
    sigma, intercept, distance_coefficient, linear, quadratic = _COEFFICIENTS[measure]
    effective_distance = max(rrup_km, 0.01)
    relative_magnitude = mw - 5.5
    ln_ratio = (
        intercept
        + distance_coefficient * math.log(effective_distance / 50)
        + linear * relative_magnitude
        + quadratic * relative_magnitude**2
    )
    converted = math.exp(ln_ratio) * amplitude_si
    if not math.isfinite(converted) or converted <= 0:
        raise ValueError("converted amplitude overflow or underflow")
    estimate = (
        mmi_from_pga(converted * 100)
        if measure == "pga"
        else mmi_from_pgv(converted * 100)
    )
    return ConditionalIntensity(
        ln_ratio, converted, sigma, effective_distance, rrup_km < 0.01, estimate
    )
