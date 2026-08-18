"""Offline intensity references: Worden MMI and finalized JMA intensity.

MMI and JMA instrumental intensity are different scales produced by different
methods. They are never interchangeable, and this module keeps them in separate
result types so a caller cannot accidentally treat one as the other.

Nothing here is a calibrated regional ground-motion model. These are published
conversion relations applied to whatever amplitude the caller supplies.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Final, Literal

import numpy as np
import numpy.typing as npt

from .dsp import as_float_array

MmiBasis = Literal["pga", "pgv"]

#: Worden et al. (2012) reverse (ground motion to MMI) California coefficients.
#: The relation is piecewise linear in log10 amplitude about a breakpoint.
#: PGA is in cm/s^2 and PGV is in cm/s.
WORDEN_PGA: Final[tuple[float, float, float, float, float, float]] = (
    1.78,
    1.55,
    -1.60,
    3.70,
    1.57,
    0.66,
)
WORDEN_PGV: Final[tuple[float, float, float, float, float, float]] = (
    3.78,
    1.47,
    2.89,
    3.16,
    0.53,
    0.63,
)

MMI_MINIMUM: Final[float] = 1.0
MMI_MAXIMUM: Final[float] = 10.0


@dataclass(frozen=True, slots=True)
class MmiEstimate:
    """An MMI value with its basis, conversion model, and uncertainty."""

    value: float
    basis: MmiBasis
    sigma: float
    conversion_model: str
    clipped: bool

    def describe(self) -> dict[str, object]:
        """Return the serializable intensity estimate."""
        return {
            "scale": "MMI",
            "value": self.value,
            "basis_measure": self.basis,
            "sigma": self.sigma,
            "conversion_model": self.conversion_model,
            "clipped": self.clipped,
            "status": "finalized_offline_reference",
        }


def _worden(amplitude: float, coefficients: tuple[float, ...]) -> tuple[float, bool]:
    if amplitude <= 0.0:
        message = "amplitude must be positive to convert to intensity"
        raise ValueError(message)
    c1, c2, c3, c4, breakpoint_log10, _sigma = coefficients
    log_amplitude = math.log10(amplitude)
    if log_amplitude <= breakpoint_log10:
        raw = c1 + c2 * log_amplitude
    else:
        raw = c3 + c4 * log_amplitude
    clamped = min(MMI_MAXIMUM, max(MMI_MINIMUM, raw))
    return clamped, clamped != raw


def mmi_from_pga(pga_cm_s2: float) -> MmiEstimate:
    """Worden et al. (2012) MMI from PGA in cm/s^2."""
    value, clipped = _worden(pga_cm_s2, WORDEN_PGA)
    return MmiEstimate(
        value=value,
        basis="pga",
        sigma=WORDEN_PGA[5],
        conversion_model="worden2012_california_pga_to_mmi",
        clipped=clipped,
    )


def mmi_from_pgv(pgv_cm_s: float) -> MmiEstimate:
    """Worden et al. (2012) MMI from PGV in cm/s."""
    value, clipped = _worden(pgv_cm_s, WORDEN_PGV)
    return MmiEstimate(
        value=value,
        basis="pgv",
        sigma=WORDEN_PGV[5],
        conversion_model="worden2012_california_pgv_to_mmi",
        clipped=clipped,
    )


@dataclass(frozen=True, slots=True)
class JmaIntensity:
    """A finalized JMA instrumental intensity value and its class."""

    measured_intensity: float
    intensity_class: str
    a0_cm_s2: float

    def describe(self) -> dict[str, object]:
        """Return the serializable JMA product."""
        return {
            "scale": "JMA_instrumental_intensity",
            "measured_intensity": self.measured_intensity,
            "intensity_class": self.intensity_class,
            "a0_cm_s2": self.a0_cm_s2,
            "status": "finalized_reference",
            "note": (
                "offline frequency-domain reference; not a causal real-time "
                "approximation and not an agency-provided observation"
            ),
        }


def _jma_filter(frequencies: npt.NDArray[np.float64]) -> npt.NDArray[np.float64]:
    """Return the combined JMA period-effect, high-cut, and low-cut weighting."""
    weights = np.zeros_like(frequencies)
    positive = frequencies > 0.0
    freq = frequencies[positive]

    period_effect = np.sqrt(1.0 / freq)

    y = freq / 10.0
    high_cut = 1.0 / np.sqrt(
        1.0
        + 0.694 * y**2
        + 0.241 * y**4
        + 0.0557 * y**6
        + 0.009664 * y**8
        + 0.00134 * y**10
        + 0.000155 * y**12
    )

    low_cut = np.sqrt(1.0 - np.exp(-((freq / 0.5) ** 3)))

    weights[positive] = period_effect * high_cut * low_cut
    return weights


def jma_instrumental_intensity(
    east_cm_s2: npt.ArrayLike,
    north_cm_s2: npt.ArrayLike,
    vertical_cm_s2: npt.ArrayLike,
    sample_rate_hz: float,
) -> JmaIntensity:
    """Compute the finalized three-component JMA instrumental intensity.

    Applies the official frequency-domain weighting to each component, combines
    the three filtered components as a vector magnitude, takes the acceleration
    exceeded for a cumulative 0.3 seconds, and evaluates
    ``I = 2 log10(a0) + 0.94``.
    """
    if sample_rate_hz <= 0.0:
        message = "sample rate must be positive"
        raise ValueError(message)

    components = [
        as_float_array(east_cm_s2),
        as_float_array(north_cm_s2),
        as_float_array(vertical_cm_s2),
    ]
    length = components[0].size
    if any(component.size != length for component in components):
        message = "all three components must have the same length"
        raise ValueError(message)

    required = round(0.3 * sample_rate_hz)
    if required < 1 or length < required:
        message = (
            "record is too short to determine the acceleration exceeded for 0.3 seconds"
        )
        raise ValueError(message)

    frequencies = np.fft.rfftfreq(length, d=1.0 / sample_rate_hz)
    weights = _jma_filter(frequencies)

    filtered = [
        np.fft.irfft(np.fft.rfft(component) * weights, n=length)
        for component in components
    ]
    vector = np.sqrt(filtered[0] ** 2 + filtered[1] ** 2 + filtered[2] ** 2)

    ordered = np.sort(vector)[::-1]
    a0 = float(ordered[required - 1])
    if a0 <= 0.0:
        message = "filtered acceleration is zero; intensity is undefined"
        raise ValueError(message)

    raw = 2.0 * math.log10(a0) + 0.94
    # The official rule rounds to two decimals, then truncates to one.
    measured = math.floor(round(raw, 2) * 10.0) / 10.0
    return JmaIntensity(
        measured_intensity=measured,
        intensity_class=jma_class(measured),
        a0_cm_s2=a0,
    )


def jma_class(measured_intensity: float) -> str:
    """Map a JMA measured intensity to its ten-degree class label."""
    thresholds: list[tuple[float, str]] = [
        (0.5, "0"),
        (1.5, "1"),
        (2.5, "2"),
        (3.5, "3"),
        (4.5, "4"),
        (5.0, "5-"),
        (5.5, "5+"),
        (6.0, "6-"),
        (6.5, "6+"),
    ]
    for limit, label in thresholds:
        if measured_intensity < limit:
            return label
    return "7"
