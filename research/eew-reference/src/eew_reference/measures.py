"""Offline waveform and engineering ground-motion measures.

Unit convention
---------------
Acceleration series are in cm/s^2 (gal). Derived measures follow:

===================  =========
measure              unit
===================  =========
PGA                  cm/s^2
PGV                  cm/s
CAV                  cm/s
Arias intensity      cm/s
pseudo-spectral acc  cm/s^2
===================  =========

These are offline reference values. The causal and finalized paths are
deliberately separate: a zero-phase filter may only be used where a finalized,
acausal contract is declared.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Literal

import numpy as np
import numpy.typing as npt

from .dsp import (
    FloatArray,
    as_float_array,
    butterworth_sos,
    detrend_linear,
    matrix_exponential,
    remove_mean,
    sos_filter,
    sos_filter_zero_phase,
)

#: Standard gravity in cm/s^2, used by the Arias-intensity normalization.
STANDARD_GRAVITY_CM_S2 = 980.665

ProcessingPath = Literal["causal", "finalized_acausal"]


@dataclass(frozen=True, slots=True)
class PassbandSpec:
    """A declared filter passband and its processing path."""

    low_hz: float
    high_hz: float
    order: int
    path: ProcessingPath

    def describe(self) -> dict[str, object]:
        """Return the serializable passband declaration."""
        return {
            "low_hz": self.low_hz,
            "high_hz": self.high_hz,
            "order": self.order,
            "path": self.path,
            "zero_phase": self.path == "finalized_acausal",
        }


def apply_passband(
    samples: npt.ArrayLike, sample_rate_hz: float, spec: PassbandSpec
) -> FloatArray:
    """Filter ``samples`` according to a declared passband specification."""
    sections = butterworth_sos(
        spec.order, (spec.low_hz, spec.high_hz), sample_rate_hz, "bandpass"
    )
    if spec.path == "finalized_acausal":
        return sos_filter_zero_phase(sections, samples)
    return sos_filter(sections, samples)


def peak_ground_acceleration(acceleration_cm_s2: npt.ArrayLike) -> float:
    """Peak absolute acceleration in cm/s^2."""
    return float(np.max(np.abs(as_float_array(acceleration_cm_s2))))


def integrate_to_velocity(
    acceleration_cm_s2: npt.ArrayLike, sample_rate_hz: float
) -> FloatArray:
    """Trapezoidal integration of acceleration to velocity in cm/s.

    Baseline correction is applied on both sides and is part of the measure
    definition, not an optional convenience:

    * the **mean** is removed from the acceleration, because integration turns
      a constant offset into a velocity ramp. Only the mean is removed here: a
      linear trend in acceleration integrates to a quadratic drift in velocity,
      which the linear velocity detrend below cannot undo, so removing one
      would corrupt the peak rather than clean it;
    * the resulting velocity is linearly detrended, because integrating from a
      zero initial condition leaves a constant offset that would otherwise
      inflate the peak. For a pure sinusoid that offset equals the true
      amplitude, so omitting this step reports double the correct PGV.
    """
    if sample_rate_hz <= 0.0:
        message = "sample rate must be positive"
        raise ValueError(message)
    array = remove_mean(acceleration_cm_s2)
    dt = 1.0 / sample_rate_hz
    velocity = np.zeros_like(array)
    if array.size > 1:
        increments = 0.5 * dt * (array[1:] + array[:-1])
        velocity[1:] = np.cumsum(increments)
    return detrend_linear(velocity)


def peak_ground_velocity(
    acceleration_cm_s2: npt.ArrayLike, sample_rate_hz: float
) -> float:
    """Peak absolute velocity in cm/s, integrated from acceleration."""
    return float(
        np.max(np.abs(integrate_to_velocity(acceleration_cm_s2, sample_rate_hz)))
    )


def cumulative_absolute_velocity(
    acceleration_cm_s2: npt.ArrayLike, sample_rate_hz: float
) -> float:
    """Cumulative absolute velocity in cm/s."""
    if sample_rate_hz <= 0.0:
        message = "sample rate must be positive"
        raise ValueError(message)
    array = np.abs(as_float_array(acceleration_cm_s2))
    dt = 1.0 / sample_rate_hz
    if array.size < 2:
        return 0.0
    return float(np.sum(0.5 * dt * (array[1:] + array[:-1])))


def arias_intensity(acceleration_cm_s2: npt.ArrayLike, sample_rate_hz: float) -> float:
    """Arias intensity in cm/s.

    Defined as ``(pi / (2 g)) * integral of a(t)^2 dt``.
    """
    if sample_rate_hz <= 0.0:
        message = "sample rate must be positive"
        raise ValueError(message)
    array = as_float_array(acceleration_cm_s2)
    squared = array * array
    dt = 1.0 / sample_rate_hz
    if array.size < 2:
        return 0.0
    integral = float(np.sum(0.5 * dt * (squared[1:] + squared[:-1])))
    return math.pi * integral / (2.0 * STANDARD_GRAVITY_CM_S2)


def _sdof_discretization(
    period_s: float, damping_ratio: float, dt: float
) -> tuple[FloatArray, FloatArray, FloatArray]:
    """Exact first-order-hold discretization of a damped oscillator.

    The oscillator obeys ``x'' + 2 z w x' + w^2 x = -a(t)``. Linear
    interpolation of ``a`` across each step is exact for a sampled series, so
    the discretization is built with the augmented-matrix (van Loan) method
    rather than an approximate integrator.
    """
    omega = 2.0 * math.pi / period_s
    state = np.zeros((4, 4), dtype=np.float64)
    state[0, 1] = 1.0
    state[1, 0] = -omega * omega
    state[1, 1] = -2.0 * damping_ratio * omega
    state[1, 2] = -1.0
    state[2, 3] = 1.0
    exponential = matrix_exponential(state * dt)
    discrete_a = exponential[0:2, 0:2]
    block12 = exponential[0:2, 2:3]
    block13 = exponential[0:2, 3:4]
    gamma1 = block13 / dt
    gamma0 = block12 - gamma1
    return discrete_a, gamma0, gamma1


def pseudo_spectral_acceleration(
    acceleration_cm_s2: npt.ArrayLike,
    sample_rate_hz: float,
    period_s: float,
    damping_ratio: float = 0.05,
) -> float:
    """5%-damped pseudo-spectral acceleration in cm/s^2 by default.

    Returns ``omega^2 * max|relative displacement|``.
    """
    if sample_rate_hz <= 0.0:
        message = "sample rate must be positive"
        raise ValueError(message)
    if period_s <= 0.0:
        message = "oscillator period must be positive"
        raise ValueError(message)
    if not 0.0 <= damping_ratio < 1.0:
        message = "damping ratio must lie in [0, 1)"
        raise ValueError(message)

    array = as_float_array(acceleration_cm_s2)
    dt = 1.0 / sample_rate_hz
    discrete_a, gamma0, gamma1 = _sdof_discretization(period_s, damping_ratio, dt)

    state = np.zeros((2, 1), dtype=np.float64)
    peak_displacement = 0.0
    for index in range(array.size - 1):
        state = (
            discrete_a @ state
            + gamma0 * float(array[index])
            + gamma1 * float(array[index + 1])
        )
        peak_displacement = max(peak_displacement, abs(float(state[0, 0])))

    omega = 2.0 * math.pi / period_s
    return omega * omega * peak_displacement


def response_spectrum(
    acceleration_cm_s2: npt.ArrayLike,
    sample_rate_hz: float,
    periods_s: list[float],
    damping_ratio: float = 0.05,
) -> list[float]:
    """Pseudo-spectral acceleration at each requested period."""
    return [
        pseudo_spectral_acceleration(
            acceleration_cm_s2, sample_rate_hz, period, damping_ratio
        )
        for period in periods_s
    ]
