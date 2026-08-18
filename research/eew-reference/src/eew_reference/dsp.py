"""Transparent DSP primitives used by the offline reference measures.

The filters and the oscillator discretization are implemented directly rather
than taken from a signal-processing library so that the Rust implementation has
a readable, checkable reference. Every routine here is offline: none of it is
intended for the production real-time path.
"""

from __future__ import annotations

import math

import numpy as np
import numpy.typing as npt

FloatArray = npt.NDArray[np.float64]


def as_float_array(samples: npt.ArrayLike) -> FloatArray:
    """Return ``samples`` as a finite 1-D float64 array."""
    array = np.asarray(samples, dtype=np.float64)
    if array.ndim != 1:
        message = f"expected a one-dimensional series, got shape {array.shape}"
        raise ValueError(message)
    if array.size == 0:
        message = "series must contain at least one sample"
        raise ValueError(message)
    if not bool(np.all(np.isfinite(array))):
        message = "series contains non-finite samples"
        raise ValueError(message)
    return array


def remove_mean(samples: npt.ArrayLike) -> FloatArray:
    """Subtract the arithmetic mean."""
    array = as_float_array(samples)
    return array - float(np.mean(array))


def detrend_linear(samples: npt.ArrayLike) -> FloatArray:
    """Subtract the least-squares linear trend."""
    array = as_float_array(samples)
    if array.size < 2:
        return array - float(array[0])
    index = np.arange(array.size, dtype=np.float64)
    mean_index = float(np.mean(index))
    mean_value = float(np.mean(array))
    centered_index = index - mean_index
    denominator = float(np.dot(centered_index, centered_index))
    if denominator == 0.0:
        return array - mean_value
    slope = float(np.dot(centered_index, array - mean_value)) / denominator
    return array - (mean_value + slope * centered_index)


def _check_cutoff(cutoff_hz: float, nyquist: float) -> None:
    if not 0.0 < cutoff_hz < nyquist:
        message = f"cutoff {cutoff_hz} Hz must lie strictly inside (0, {nyquist}) Hz"
        raise ValueError(message)


def _prototype_poles(order: int) -> list[complex]:
    """Left-half-plane poles of a unit-cutoff analog Butterworth filter."""
    return [
        complex(
            -math.sin(math.pi * (2.0 * k + 1.0) / (2.0 * order)),
            math.cos(math.pi * (2.0 * k + 1.0) / (2.0 * order)),
        )
        for k in range(order)
    ]


def _polynomial_from_roots(roots: list[complex]) -> list[float]:
    """Expand ``prod(x - root)`` into descending-power real coefficients.

    The result is left unpadded, because gain evaluation needs the true
    polynomial: appending a zero would silently introduce an extra root at the
    origin and corrupt the normalization.
    """
    coefficients: list[complex] = [complex(1.0, 0.0)]
    for root in roots:
        updated = [complex(0.0, 0.0)] * (len(coefficients) + 1)
        for index, value in enumerate(coefficients):
            updated[index] += value
            updated[index + 1] -= value * root
        coefficients = updated
    return [c.real for c in coefficients]


def _pair_conjugates(
    poles: list[complex],
) -> tuple[list[list[complex]], list[complex]]:
    """Group poles into conjugate pairs plus any lone real poles.

    Butterworth prototype poles are generated in order of increasing angle, so
    adjacent entries are not conjugates for orders above two. Pairing them
    positionally would produce sections with complex coefficients whose
    imaginary parts are then silently discarded.
    """
    remaining = list(poles)
    pairs: list[list[complex]] = []
    reals: list[complex] = []
    while remaining:
        pole = remaining.pop(0)
        if abs(pole.imag) < 1e-12:
            reals.append(complex(pole.real, 0.0))
            continue
        target = pole.conjugate()
        best = min(
            range(len(remaining)), key=lambda index: abs(remaining[index] - target)
        )
        partner = remaining.pop(best)
        if abs(partner - target) > 1e-9 * max(1.0, abs(target)):
            message = f"pole {pole!r} has no conjugate partner"
            raise ValueError(message)
        pairs.append([pole, partner])
    return pairs, reals


def _polynomial_value(coefficients: list[float], point: complex) -> complex:
    total = complex(0.0, 0.0)
    for coefficient in coefficients:
        total = total * point + coefficient
    return total


def _bilinear_biquad(
    zeros: list[complex],
    poles: list[complex],
    gain_at: complex,
    sample_rate_hz: float,
) -> list[float]:
    """Bilinear-transform one analog section into normalized biquad coefficients."""
    two_fs = 2.0 * sample_rate_hz
    digital_zeros = [(two_fs + z) / (two_fs - z) for z in zeros]
    digital_poles = [(two_fs + p) / (two_fs - p) for p in poles]
    while len(digital_zeros) < len(digital_poles):
        digital_zeros.append(complex(-1.0, 0.0))

    numerator = _polynomial_from_roots(digital_zeros)
    denominator = _polynomial_from_roots(digital_poles)

    # Normalize gain using the true (unpadded) polynomials.
    scale = abs(
        _polynomial_value(denominator, gain_at) / _polynomial_value(numerator, gain_at)
    )
    leading = denominator[0]
    numerator = [value * scale / leading for value in numerator]
    denominator = [value / leading for value in denominator]

    # A biquad is expressed in powers of z^-1, so a first-order section pads its
    # z^-2 term at the END: [b0, b1, 0, 1, a1, 0].
    while len(numerator) < 3:
        numerator.append(0.0)
    while len(denominator) < 3:
        denominator.append(0.0)
    return numerator + denominator


def _single_band_sos(
    poles: list[complex], cutoff_hz: float, sample_rate_hz: float, kind: str
) -> FloatArray:
    warped = 2.0 * sample_rate_hz * math.tan(math.pi * cutoff_hz / sample_rate_hz)
    unit_gain_point = complex(1.0, 0.0) if kind == "lowpass" else complex(-1.0, 0.0)

    if kind == "lowpass":
        analog = [pole * warped for pole in poles]
    else:
        analog = [warped / pole for pole in poles]

    pairs, reals = _pair_conjugates(analog)
    sections: list[list[float]] = []
    for group in (*pairs, *([pole] for pole in reals)):
        zeros = [] if kind == "lowpass" else [complex(0.0, 0.0) for _ in group]
        sections.append(
            _bilinear_biquad(zeros, list(group), unit_gain_point, sample_rate_hz)
        )
    return np.asarray(sections, dtype=np.float64)


def _bandpass_sos(
    poles: list[complex], low_hz: float, high_hz: float, sample_rate_hz: float
) -> FloatArray:
    warped_low = 2.0 * sample_rate_hz * math.tan(math.pi * low_hz / sample_rate_hz)
    warped_high = 2.0 * sample_rate_hz * math.tan(math.pi * high_hz / sample_rate_hz)
    bandwidth = warped_high - warped_low
    center_squared = warped_low * warped_high

    # Normalize at the analog geometric centre mapped back through the bilinear
    # transform. The digital centre is not sqrt(low * high) because the warping
    # is nonlinear, and normalizing at the wrong frequency tilts the passband.
    analog_center = math.sqrt(center_squared)
    digital_center_rad = 2.0 * math.atan(analog_center / (2.0 * sample_rate_hz))
    gain_point = complex(math.cos(digital_center_rad), math.sin(digital_center_rad))

    analog_poles: list[complex] = []
    for pole in poles:
        scaled = pole * bandwidth / 2.0
        discriminant = complex(np.emath.sqrt(scaled * scaled - center_squared))
        analog_poles.append(scaled + discriminant)
        analog_poles.append(scaled - discriminant)

    pairs, reals = _pair_conjugates(analog_poles)
    sections: list[list[float]] = []
    for group in (*pairs, *([pole] for pole in reals)):
        sections.append(
            _bilinear_biquad(
                [complex(0.0, 0.0)], list(group), gain_point, sample_rate_hz
            )
        )
    return np.asarray(sections, dtype=np.float64)


def butterworth_sos(
    order: int,
    cutoff_hz: float | tuple[float, float],
    sample_rate_hz: float,
    kind: str,
) -> FloatArray:
    """Design a Butterworth filter as second-order sections.

    The analog prototype poles are mapped with the bilinear transform after
    frequency pre-warping, so the digital cutoff matches the requested cutoff.
    """
    if order < 1:
        message = "filter order must be positive"
        raise ValueError(message)
    if sample_rate_hz <= 0.0:
        message = "sample rate must be positive"
        raise ValueError(message)
    if kind not in {"lowpass", "highpass", "bandpass"}:
        message = f"unsupported filter kind: {kind}"
        raise ValueError(message)

    nyquist = sample_rate_hz / 2.0
    poles = _prototype_poles(order)

    if kind == "bandpass":
        if not isinstance(cutoff_hz, tuple):
            message = "bandpass requires a (low, high) cutoff pair"
            raise TypeError(message)
        low, high = cutoff_hz
        _check_cutoff(low, nyquist)
        _check_cutoff(high, nyquist)
        if low >= high:
            message = "bandpass low cutoff must be below the high cutoff"
            raise ValueError(message)
        return _bandpass_sos(poles, low, high, sample_rate_hz)

    if isinstance(cutoff_hz, tuple):
        message = f"{kind} requires a single cutoff frequency"
        raise TypeError(message)
    _check_cutoff(cutoff_hz, nyquist)
    return _single_band_sos(poles, cutoff_hz, sample_rate_hz, kind)


def sos_filter(sections: FloatArray, samples: npt.ArrayLike) -> FloatArray:
    """Apply second-order sections causally in a single forward pass."""
    signal = as_float_array(samples).copy()
    for section in sections:
        b0, b1, b2, _a0, a1, a2 = (float(v) for v in section)
        state1 = 0.0
        state2 = 0.0
        output = np.empty_like(signal)
        for index in range(signal.size):
            value = float(signal[index])
            result = b0 * value + state1
            state1 = b1 * value - a1 * result + state2
            state2 = b2 * value - a2 * result
            output[index] = result
        signal = output
    return signal


def sos_filter_zero_phase(sections: FloatArray, samples: npt.ArrayLike) -> FloatArray:
    """Apply sections forward then backward, giving a zero-phase response.

    This is an acausal, finalized-only path. It must never be used where a
    causal processing contract is declared, because it moves energy backward in
    time.
    """
    forward = sos_filter(sections, samples)
    backward = sos_filter(sections, forward[::-1])
    return np.ascontiguousarray(backward[::-1])


def matrix_exponential(matrix: FloatArray) -> FloatArray:
    """Matrix exponential by scaling, Taylor series, and repeated squaring."""
    norm = float(np.max(np.sum(np.abs(matrix), axis=1))) if matrix.size else 0.0
    squarings = 0
    scaled = matrix
    if norm > 0.5:
        squarings = max(0, math.ceil(math.log2(norm / 0.5)))
        scaled = matrix / float(2**squarings)
    size = matrix.shape[0]
    result = np.eye(size, dtype=np.float64)
    term = np.eye(size, dtype=np.float64)
    for order in range(1, 25):
        term = term @ scaled / float(order)
        result = result + term
    for _ in range(squarings):
        result = result @ result
    return result
