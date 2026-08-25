"""Public-only ADR-0050 audit of the causal and finalized DSP contracts.

This module uses only project-authored response families and signals. It binds
the independently implemented SciPy production oracle to Rust through a
committed cross-language fixture, then varies the finalized-reference
preprocessing one factor at a time. It is diagnostic evidence, not a Gate-A
result or a runtime fallback.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import sys
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any, Final

import numpy as np
import numpy.typing as npt
import obspy  # type: ignore[import-untyped]
import scipy  # type: ignore[import-untyped]
from obspy.signal.invsim import (  # type: ignore[import-untyped]
    cosine_sac_taper,
    cosine_taper,
)
from obspy.signal.util import _npts2nfft  # type: ignore[import-untyped]
from scipy import signal

from eew_reference.canonical import canonical_sha256
from eew_reference.gate_a_stage_two import fractional_delay_fft

JsonObject = dict[str, Any]
FloatArray = npt.NDArray[np.float64]
ComplexArray = npt.NDArray[np.complex128]

SCHEMA_VERSION: Final = "eew.adr0050-natural-signal-contract-audit/1"
AUDIT_IDENTITY: Final = "eew-reference/adr0050-public-stage-contract-audit/1"
EVIDENCE_CLASS: Final = "registered_project_authored_synthetic_fault_injection"
HASH_DOMAIN: Final = b"eew-adr0050-public-stage-contract-audit-v1\0"
SAMPLE_RATE_HZ: Final = 100.0
TARGET_RATE_HZ: Final = 50
HIGH_PASS_HZ: Final = 0.5
LOW_PASS_HZ: Final = 20.0
DECLARED_CORRECTION_SECONDS: Final = 0.02
TARGET_DELAY_SAMPLES: Final = 7
RESIDUAL_DELAY_SECONDS: Final = 0.05
DESIGN_POINTS: Final = 4_097
VALIDATION_POINTS: Final = 16_385
MAX_TAPS: Final = 65
TAP_COUNTS: Final = (9, 17, 33, 65)
RIDGE_EXPONENTS: Final = (14, 16, 18, 20, 22, 24, 26)
AUDIT_NATIVE_SAMPLES: Final = 120_000
CROSS_LANGUAGE_SAMPLES: Final = 257
STREAM_SPLIT_NATIVE_INDEX: Final = 112
RESPONSE_WARMUP_NATIVE_SAMPLES: Final = 3_000
STREAMING_MAXIMUM_ABSOLUTE_DELTA: Final = 5.0e-14
NATURAL_NRMSE_MAXIMUM: Final = 0.02
NATURAL_RMS_RATIO: Final = (0.98, 1.02)
NATURAL_PEAK_RATIO: Final = (0.95, 1.05)
NATURAL_PEARSON_MINIMUM: Final = 0.995
DIGITAL_FIR: Final[FloatArray] = np.asarray(
    [0.02, -0.03, 0.05, 0.78, 0.25, -0.10, 0.04, -0.02, 0.01],
    dtype=np.float64,
)


@dataclass(frozen=True)
class _Family:
    identity: str
    zeros: tuple[complex, ...]
    poles: tuple[complex, ...]


@dataclass(frozen=True)
class _Sweep:
    maximum_magnitude_error: float
    rms_magnitude_error: float
    mean_delay_seconds: float
    delay_spread_seconds: float
    residual_fir_maximum_gain: float


@dataclass(frozen=True)
class _Metric:
    samples: int
    normalized_rmse: float
    rms_ratio: float
    absolute_peak_ratio: float
    zero_lag_pearson: float
    best_lag: int
    failures: tuple[str, ...]
    verdict: str


FAMILIES: Final = (
    _Family(
        "0/4",
        (),
        (-0.015 - 0.015j, -0.015 + 0.015j, -35.0 - 70.0j, -35.0 + 70.0j),
    ),
    _Family(
        "2/4",
        (0.0j, 0.0j),
        (-0.015 - 0.015j, -0.015 + 0.015j, -35.0 - 70.0j, -35.0 + 70.0j),
    ),
    _Family(
        "4/6",
        (0.0j, 0.0j, -0.02 + 0.0j, -0.02 + 0.0j),
        (
            -0.015 - 0.015j,
            -0.015 + 0.015j,
            -0.02 + 0.0j,
            -0.03 + 0.0j,
            -35.0 - 70.0j,
            -35.0 + 70.0j,
        ),
    ),
)


def _require_versions() -> None:
    expected = {
        "python": "3.14",
        "numpy": "2.5.2",
        "scipy": "1.18.0",
        "obspy": "1.5.0",
    }
    observed = {
        "python": f"{sys.version_info.major}.{sys.version_info.minor}",
        "numpy": np.__version__,
        "scipy": scipy.__version__,
        "obspy": obspy.__version__,
    }
    if observed != expected:
        raise RuntimeError(f"ADR-0050 audit requires {expected}, observed {observed}")


def _target_sections() -> FloatArray:
    high = signal.butter(
        4,
        HIGH_PASS_HZ,
        btype="highpass",
        fs=SAMPLE_RATE_HZ,
        output="sos",
    )
    low = signal.butter(
        4,
        LOW_PASS_HZ,
        btype="lowpass",
        fs=SAMPLE_RATE_HZ,
        output="sos",
    )
    return np.asarray(np.concatenate((high, low), axis=0), dtype=np.float64)


def _bilinear_roots(roots: list[complex]) -> list[complex]:
    scale = 2.0 * SAMPLE_RATE_HZ
    return [(scale + root) / (scale - root) for root in roots]


def _build_base_sections(family: _Family, target: FloatArray) -> FloatArray:
    high_zeros, high_poles, _ = signal.butter(
        4,
        HIGH_PASS_HZ,
        btype="highpass",
        fs=SAMPLE_RATE_HZ,
        output="zpk",
    )
    low_zeros, low_poles, _ = signal.butter(
        4,
        LOW_PASS_HZ,
        btype="lowpass",
        fs=SAMPLE_RATE_HZ,
        output="zpk",
    )
    remaining_high = list(high_zeros)
    remaining_low = list(low_zeros)
    inverse_poles: list[complex] = []
    for left, right in zip(family.zeros[::2], family.zeros[1::2], strict=True):
        if left == 0.0j and right == 0.0j:
            del remaining_high[:2]
        else:
            inverse_poles.extend(_bilinear_roots([left, right]))
    del remaining_low[: len(family.poles) - len(family.zeros)]
    correction_zeros = (
        _bilinear_roots(list(family.poles)) + remaining_high + remaining_low
    )
    correction_poles = list(high_poles) + list(low_poles) + inverse_poles
    base = np.asarray(
        signal.zpk2sos(correction_zeros, correction_poles, 1.0),
        dtype=np.float64,
    )
    omega = np.asarray([2.0 * np.pi * 1.0 / SAMPLE_RATE_HZ], dtype=np.float64)
    _, raw_anchor = signal.sosfreqz(base, worN=omega)
    _, target_anchor = signal.sosfreqz(target, worN=omega)
    base[0, :3] *= abs(target_anchor[0]) / abs(raw_anchor[0])
    return base


def _analog_response(family: _Family, frequencies: FloatArray) -> ComplexArray:
    s = 2.0j * np.pi * frequencies
    response = np.ones(frequencies.shape, dtype=np.complex128)
    for root in family.zeros:
        response *= s - root
    for root in family.poles:
        response /= s - root
    return response


def _digital_response(frequencies: FloatArray) -> ComplexArray:
    omega = 2.0 * np.pi * frequencies / SAMPLE_RATE_HZ
    _, response = signal.freqz(DIGITAL_FIR, worN=omega)
    return np.asarray(response, dtype=np.complex128)


def _normalized_instrument_response(
    family: _Family, frequencies: FloatArray
) -> ComplexArray:
    anchor = np.asarray([1.0], dtype=np.float64)
    anchor_response = _analog_response(family, anchor) * _digital_response(anchor)
    magnitude = abs(anchor_response[0])
    if not math.isfinite(magnitude) or magnitude <= np.finfo(np.float64).tiny:
        raise RuntimeError(f"invalid response anchor for {family.identity}")
    return np.asarray(
        _analog_response(family, frequencies)
        * _digital_response(frequencies)
        / magnitude,
        dtype=np.complex128,
    )


def _response_context(
    family: _Family,
    frequencies: FloatArray,
    base: FloatArray,
    target: FloatArray,
) -> tuple[ComplexArray, ComplexArray]:
    omega = 2.0 * np.pi * frequencies / SAMPLE_RATE_HZ
    _, base_response = signal.sosfreqz(base, worN=omega)
    _, target_response = signal.sosfreqz(target, worN=omega)
    actual = _normalized_instrument_response(family, frequencies)
    return (
        np.asarray(actual * base_response, dtype=np.complex128),
        np.asarray(target_response, dtype=np.complex128),
    )


def _normal_system(
    family: _Family, base: FloatArray, target: FloatArray
) -> tuple[FloatArray, FloatArray]:
    frequencies = np.linspace(HIGH_PASS_HZ, LOW_PASS_HZ, DESIGN_POINTS)
    omega = 2.0 * np.pi * frequencies / SAMPLE_RATE_HZ
    actual, target_response = _response_context(family, frequencies, base, target)
    delayed_target = target_response * np.exp(-1.0j * omega * TARGET_DELAY_SAMPLES)
    basis = np.exp(-1.0j * np.outer(omega, np.arange(MAX_TAPS)))
    matrix = actual[:, np.newaxis] * basis
    divisor = 2.0 * DESIGN_POINTS
    gram = np.asarray(np.real(matrix.conj().T @ matrix) / divisor, dtype=np.float64)
    vector = np.asarray(
        np.real(matrix.conj().T @ delayed_target) / divisor, dtype=np.float64
    )
    return gram, vector


def _solve_candidate(
    gram: FloatArray, vector: FloatArray, tap_count: int, ridge: float
) -> FloatArray:
    matrix = gram[:tap_count, :tap_count].copy()
    maximum_diagonal = float(np.max(np.diag(matrix)))
    matrix += np.eye(tap_count) * ridge * maximum_diagonal
    lower = np.linalg.cholesky(matrix)
    intermediate = np.linalg.solve(lower, vector[:tap_count])
    return np.asarray(np.linalg.solve(lower.T, intermediate), dtype=np.float64)


def _sweep(
    family: _Family,
    base: FloatArray,
    target: FloatArray,
    taps: FloatArray,
    points: int,
) -> _Sweep:
    frequencies = np.linspace(HIGH_PASS_HZ, LOW_PASS_HZ, points)
    omega = 2.0 * np.pi * frequencies / SAMPLE_RATE_HZ
    actual, target_response = _response_context(family, frequencies, base, target)
    _, fir = signal.freqz(taps, worN=omega)
    ratio = actual * fir / target_response
    phases = np.unwrap(np.angle(ratio))
    omega_step = (
        2.0 * np.pi * (LOW_PASS_HZ - HIGH_PASS_HZ) / ((points - 1) * SAMPLE_RATE_HZ)
    )
    delays = np.empty(points, dtype=np.float64)
    delays[0] = -(phases[1] - phases[0]) / omega_step / SAMPLE_RATE_HZ
    delays[-1] = -(phases[-1] - phases[-2]) / omega_step / SAMPLE_RATE_HZ
    delays[1:-1] = -(phases[2:] - phases[:-2]) / (2.0 * omega_step) / SAMPLE_RATE_HZ
    weights = np.ones(points, dtype=np.float64)
    weights[[0, -1]] = 0.5
    errors = np.abs(ratio) - 1.0
    divisor = points - 1
    return _Sweep(
        maximum_magnitude_error=float(np.max(np.abs(errors))),
        rms_magnitude_error=float(np.sqrt(np.sum(errors * errors * weights) / divisor)),
        mean_delay_seconds=float(np.sum(delays * weights) / divisor),
        delay_spread_seconds=float(np.max(delays) - np.min(delays)),
        residual_fir_maximum_gain=float(np.max(np.abs(fir))),
    )


def _select_candidate(
    family: _Family, base: FloatArray, target: FloatArray
) -> tuple[FloatArray, int, int, _Sweep]:
    gram, vector = _normal_system(family, base, target)
    for tap_count in TAP_COUNTS:
        for ridge_exponent in RIDGE_EXPONENTS:
            ridge = 2.0**-ridge_exponent
            try:
                taps = _solve_candidate(gram, vector, tap_count, ridge)
            except np.linalg.LinAlgError:
                continue
            coarse = _sweep(family, base, target, taps, DESIGN_POINTS)
            fine = _sweep(family, base, target, taps, VALIDATION_POINTS)
            deltas = (
                abs(fine.maximum_magnitude_error - coarse.maximum_magnitude_error),
                abs(fine.rms_magnitude_error - coarse.rms_magnitude_error),
                abs(fine.mean_delay_seconds - coarse.mean_delay_seconds),
                abs(fine.delay_spread_seconds - coarse.delay_spread_seconds),
            )
            if any(delta > 1.0e-6 for delta in deltas):
                continue
            target_delay_seconds = TARGET_DELAY_SAMPLES / SAMPLE_RATE_HZ
            if (
                fine.maximum_magnitude_error + deltas[0] <= 0.01
                and fine.rms_magnitude_error + deltas[1] <= 0.005
                and abs(fine.mean_delay_seconds - target_delay_seconds) + deltas[2]
                <= 0.0005
                and fine.delay_spread_seconds + deltas[3] <= 0.00025
                and fine.residual_fir_maximum_gain <= 4.0
                and float(np.sum(np.abs(taps))) <= 8.0
            ):
                return taps, tap_count, ridge_exponent, fine
    raise RuntimeError(f"no bounded correction candidate for {family.identity}")


def _anti_alias_taps() -> FloatArray:
    return np.asarray(
        signal.firwin(
            65,
            LOW_PASS_HZ,
            window="hamming",
            pass_zero="lowpass",
            fs=SAMPLE_RATE_HZ,
            scale=True,
        ),
        dtype=np.float64,
    )


def _production(
    raw: FloatArray, base: FloatArray, taps: FloatArray, anti_alias: FloatArray
) -> tuple[FloatArray, FloatArray]:
    corrected = np.asarray(
        signal.lfilter(taps, [1.0], signal.sosfilt(base, raw)),
        dtype=np.float64,
    )
    resampled = np.asarray(
        signal.lfilter(anti_alias, [1.0], corrected)[::2], dtype=np.float64
    )
    return corrected, resampled


def _streaming_production(
    raw: FloatArray,
    base: FloatArray,
    taps: FloatArray,
    anti_alias: FloatArray,
    split_index: int,
) -> tuple[FloatArray, FloatArray]:
    sos_state = np.zeros((len(base), 2), dtype=np.float64)
    residual_state = np.zeros(len(taps) - 1, dtype=np.float64)
    anti_alias_state = np.zeros(len(anti_alias) - 1, dtype=np.float64)
    corrected_chunks: list[FloatArray] = []
    anti_aliased_chunks: list[FloatArray] = []
    for chunk in (raw[:split_index], raw[split_index:]):
        base_output, sos_state = signal.sosfilt(base, chunk, zi=sos_state)
        corrected, residual_state = signal.lfilter(
            taps, [1.0], base_output, zi=residual_state
        )
        anti_aliased, anti_alias_state = signal.lfilter(
            anti_alias, [1.0], corrected, zi=anti_alias_state
        )
        corrected_chunks.append(np.asarray(corrected, dtype=np.float64))
        anti_aliased_chunks.append(np.asarray(anti_aliased, dtype=np.float64))
    corrected = np.concatenate(corrected_chunks)
    resampled = np.concatenate(anti_aliased_chunks)[::2]
    return (
        np.asarray(corrected, dtype=np.float64),
        np.asarray(resampled, dtype=np.float64),
    )


def _observed_response(family: _Family, frequencies: FloatArray) -> ComplexArray:
    response = _normalized_instrument_response(family, frequencies)
    return np.asarray(
        response * np.exp(2.0j * np.pi * frequencies * DECLARED_CORRECTION_SECONDS),
        dtype=np.complex128,
    )


def _forward_instrument(family: _Family, physical: FloatArray) -> FloatArray:
    nfft = int(_npts2nfft(len(physical)))
    frequencies = np.fft.rfftfreq(nfft, 1.0 / SAMPLE_RATE_HZ)
    spectrum = np.fft.rfft(physical, nfft)
    observed = spectrum * _observed_response(family, frequencies)
    return np.asarray(np.fft.irfft(observed, nfft)[: len(physical)], dtype=np.float64)


def _finalized_reference(
    family: _Family,
    raw: FloatArray,
    anti_alias: FloatArray,
    *,
    spectral_prefilter: bool,
    time_preprocess: bool,
) -> FloatArray:
    values = raw.astype(np.float64).copy()
    if time_preprocess:
        values -= values.mean()
        values *= cosine_taper(len(values), 0.05, sactaper=True, halfcosine=False)
    nfft = int(_npts2nfft(len(values)))
    frequencies = np.fft.rfftfreq(nfft, 1.0 / SAMPLE_RATE_HZ)
    spectrum = np.fft.rfft(values, nfft)
    if spectral_prefilter:
        spectrum *= cosine_sac_taper(frequencies, flimit=(0.25, 0.4, 22.0, 25.0))
    response = _observed_response(family, frequencies)
    inverse = np.zeros(response.shape, dtype=np.complex128)
    inverse[1:] = 1.0 / response[1:]
    spectrum *= inverse
    spectrum[-1] = abs(spectrum[-1]) + 0.0j
    values = np.asarray(np.fft.irfft(spectrum, nfft)[: len(values)], dtype=np.float64)
    high = signal.butter(
        4,
        HIGH_PASS_HZ,
        btype="highpass",
        fs=SAMPLE_RATE_HZ,
        output="sos",
    )
    low = signal.butter(
        4,
        LOW_PASS_HZ,
        btype="lowpass",
        fs=SAMPLE_RATE_HZ,
        output="sos",
    )
    values = np.asarray(signal.sosfilt(high, values), dtype=np.float64)
    values = np.asarray(signal.sosfilt(low, values), dtype=np.float64)
    values = fractional_delay_fft(values, RESIDUAL_DELAY_SECONDS, SAMPLE_RATE_HZ)
    return np.asarray(signal.lfilter(anti_alias, [1.0], values)[::2], dtype=np.float64)


def _metric(first: FloatArray, second: FloatArray, native_count: int) -> _Metric:
    guard_seconds = math.ceil(native_count / SAMPLE_RATE_HZ * 0.05) + 60
    guard = guard_seconds * TARGET_RATE_HZ
    if first.shape != second.shape or len(first) <= 2 * guard:
        raise RuntimeError("audit comparison has no guarded interior")
    candidate = first[guard:-guard]
    reference = second[guard:-guard]
    difference = candidate - reference
    reference_energy = float(np.mean(reference * reference))
    if reference_energy <= np.finfo(np.float64).tiny:
        raise RuntimeError("audit reference energy is zero")
    normalized_rmse = math.sqrt(
        float(np.mean(difference * difference)) / reference_energy
    )
    rms_ratio = math.sqrt(float(np.mean(candidate * candidate)) / reference_energy)
    absolute_peak_ratio = float(np.max(np.abs(candidate)) / np.max(np.abs(reference)))
    zero_lag_pearson = float(np.corrcoef(candidate, reference)[0, 1])
    correlations = {
        lag: float(
            np.corrcoef(
                candidate[max(0, lag) : len(candidate) + min(0, lag)],
                reference[max(0, -lag) : len(reference) - max(0, lag)],
            )[0, 1]
        )
        for lag in (-2, -1, 0, 1, 2)
    }
    best_lag = max(correlations, key=lambda lag: (correlations[lag], -abs(lag), -lag))
    failures: list[str] = []
    if normalized_rmse > NATURAL_NRMSE_MAXIMUM:
        failures.append("normalized_rmse")
    if not NATURAL_RMS_RATIO[0] <= rms_ratio <= NATURAL_RMS_RATIO[1]:
        failures.append("rms_ratio")
    if not NATURAL_PEAK_RATIO[0] <= absolute_peak_ratio <= NATURAL_PEAK_RATIO[1]:
        failures.append("absolute_peak_ratio")
    if zero_lag_pearson < NATURAL_PEARSON_MINIMUM:
        failures.append("zero_lag_pearson")
    if best_lag != 0:
        failures.append("best_lag")
    return _Metric(
        samples=len(candidate),
        normalized_rmse=normalized_rmse,
        rms_ratio=rms_ratio,
        absolute_peak_ratio=absolute_peak_ratio,
        zero_lag_pearson=zero_lag_pearson,
        best_lag=best_lag,
        failures=tuple(failures),
        verdict="pass" if not failures else "fail",
    )


def _audit_signals() -> dict[str, FloatArray]:
    times = np.arange(AUDIT_NATIVE_SAMPLES, dtype=np.float64) / SAMPLE_RATE_HZ
    random = np.random.default_rng(20_260_825)
    return {
        "passband": np.asarray(
            0.7 * np.sin(2.0 * np.pi * 1.0 * times)
            + 0.5 * np.sin(2.0 * np.pi * 4.0 * times)
            + 0.25 * np.sin(2.0 * np.pi * 10.0 * times)
            + 0.1 * np.sin(2.0 * np.pi * 18.0 * times),
            dtype=np.float64,
        ),
        "low_transition": np.asarray(
            0.7 * np.sin(2.0 * np.pi * 0.3 * times)
            + 0.5 * np.sin(2.0 * np.pi * 4.0 * times),
            dtype=np.float64,
        ),
        "high_transition": np.asarray(
            0.7 * np.sin(2.0 * np.pi * 4.0 * times)
            + 0.35 * np.sin(2.0 * np.pi * 23.0 * times)
            + 0.2 * np.sin(2.0 * np.pi * 28.0 * times),
            dtype=np.float64,
        ),
        "both_transitions": np.asarray(
            0.4 * np.sin(2.0 * np.pi * 0.3 * times)
            + 0.7 * np.sin(2.0 * np.pi * 4.0 * times)
            + 0.35 * np.sin(2.0 * np.pi * 23.0 * times)
            + 0.2 * np.sin(2.0 * np.pi * 28.0 * times),
            dtype=np.float64,
        ),
        "broadband": np.asarray(
            random.normal(0.0, 1.0, AUDIT_NATIVE_SAMPLES), dtype=np.float64
        ),
    }


def _cross_language_input() -> FloatArray:
    times = np.arange(CROSS_LANGUAGE_SAMPLES, dtype=np.float64) / SAMPLE_RATE_HZ
    values = np.asarray(
        0.4 * np.sin(2.0 * np.pi * 0.2 * times)
        + 0.7 * np.sin(2.0 * np.pi * 4.0 * times)
        + 0.2 * np.sin(2.0 * np.pi * 28.0 * times),
        dtype=np.float64,
    )
    values[17] += 1.1
    values[151:] -= 0.35
    return values


def _complex_rows(values: tuple[complex, ...]) -> list[list[float]]:
    return [[value.real, value.imag] for value in values]


def _family_result(
    family: _Family,
    signals: dict[str, FloatArray],
    cross_input: FloatArray,
) -> JsonObject:
    target = _target_sections()
    base = _build_base_sections(family, target)
    taps, tap_count, ridge_exponent, validation = _select_candidate(
        family, base, target
    )
    anti_alias = _anti_alias_taps()
    correction, resampled = _production(cross_input, base, taps, anti_alias)
    streamed_correction, streamed_resampled = _streaming_production(
        cross_input,
        base,
        taps,
        anti_alias,
        STREAM_SPLIT_NATIVE_INDEX,
    )
    correction_streaming_delta = float(np.max(np.abs(streamed_correction - correction)))
    resampling_streaming_delta = float(np.max(np.abs(streamed_resampled - resampled)))
    if (
        correction_streaming_delta > STREAMING_MAXIMUM_ABSOLUTE_DELTA
        or resampling_streaming_delta > STREAMING_MAXIMUM_ABSOLUTE_DELTA
    ):
        raise RuntimeError(
            f"streaming state changed one-shot output for {family.identity}"
        )
    reset_input = cross_input[STREAM_SPLIT_NATIVE_INDEX:]
    reset_correction, reset_resampled = _production(reset_input, base, taps, anti_alias)
    cases: JsonObject = {}
    for name, physical in signals.items():
        raw = _forward_instrument(family, physical)
        _, production = _production(raw, base, taps, anti_alias)
        references = {
            "registered": _finalized_reference(
                family,
                raw,
                anti_alias,
                spectral_prefilter=True,
                time_preprocess=True,
            ),
            "prefilter_only": _finalized_reference(
                family,
                raw,
                anti_alias,
                spectral_prefilter=True,
                time_preprocess=False,
            ),
            "time_preprocess_only": _finalized_reference(
                family,
                raw,
                anti_alias,
                spectral_prefilter=False,
                time_preprocess=True,
            ),
            "no_extra_preprocess": _finalized_reference(
                family,
                raw,
                anti_alias,
                spectral_prefilter=False,
                time_preprocess=False,
            ),
        }
        cases[name] = {
            "physical_signal_sha256": canonical_sha256(physical.tolist()),
            "production_output_sha256": canonical_sha256(production.tolist()),
            "comparisons": {
                variant: asdict(_metric(production, reference, len(raw)))
                for variant, reference in references.items()
            },
            "reference_variant_deltas": {
                "time_preprocess_only_vs_no_extra": asdict(
                    _metric(
                        references["time_preprocess_only"],
                        references["no_extra_preprocess"],
                        len(raw),
                    )
                ),
                "prefilter_only_vs_no_extra": asdict(
                    _metric(
                        references["prefilter_only"],
                        references["no_extra_preprocess"],
                        len(raw),
                    )
                ),
            },
        }
    return {
        "family": family.identity,
        "analog_zeros": _complex_rows(family.zeros),
        "analog_poles": _complex_rows(family.poles),
        "selected_tap_count": tap_count,
        "selected_ridge_exponent": ridge_exponent,
        "fine_validation": asdict(validation),
        "base_sos": base.tolist(),
        "residual_fir_taps": taps.tolist(),
        "cross_language_vector": {
            "input": cross_input.tolist(),
            "correction_output": correction.tolist(),
            "resampled_output": resampled.tolist(),
        },
        "segment_state_contract": {
            "split_native_index": STREAM_SPLIT_NATIVE_INDEX,
            "transport_record_boundary": {
                "state_action": "preserve",
                "correction_maximum_absolute_delta_from_one_shot": (
                    correction_streaming_delta
                ),
                "resampling_maximum_absolute_delta_from_one_shot": (
                    resampling_streaming_delta
                ),
                "correction_output_sha256": canonical_sha256(
                    streamed_correction.tolist()
                ),
                "resampled_output_sha256": canonical_sha256(
                    streamed_resampled.tolist()
                ),
            },
            "discontinuities": [
                {"cause": "gap", "state_action": "reset_to_zero"},
                {"cause": "overlap", "state_action": "reset_to_zero"},
            ],
            "reset_suffix_vector": {
                "input": reset_input.tolist(),
                "correction_output": reset_correction.tolist(),
                "resampled_output": reset_resampled.tolist(),
            },
            "validity_edges": {
                "response_required_native_samples_after_reset": (
                    RESPONSE_WARMUP_NATIVE_SAMPLES
                ),
                "response_first_valid_native_index_after_reset": (
                    RESPONSE_WARMUP_NATIVE_SAMPLES
                ),
                "resampling_required_consecutive_valid_native_samples": len(anti_alias),
                "combined_first_valid_target_output_index_after_reset": 1_532,
            },
        },
        "cases": cases,
    }


def _orientation_result(families: list[JsonObject]) -> JsonObject:
    orientations = np.asarray(
        [
            [45.0, -35.264_389_682_754_654],
            [0.0, 45.0],
            [116.565_051_177_077_99, 24.094_842_552_110_702],
        ],
        dtype=np.float64,
    )
    azimuth = np.radians(orientations[:, 0])
    dip = np.radians(orientations[:, 1])
    rows = np.column_stack(
        (-np.sin(dip), np.cos(dip) * np.cos(azimuth), np.cos(dip) * np.sin(azimuth))
    )
    inverse = np.linalg.inv(rows)
    canonical = np.column_stack(
        [
            np.asarray(
                family["cross_language_vector"]["resampled_output"],
                dtype=np.float64,
            )
            for family in families
        ]
    )
    sensor = canonical @ rows.T
    recovered = sensor @ inverse.T
    maximum_delta = float(np.max(np.abs(recovered - canonical)))
    if maximum_delta > 2.0e-13:
        raise RuntimeError("orientation oracle failed its reconstruction bound")
    return {
        "identity": "adr0050-oblique-zne-stage-oracle/1",
        "source_response_families_by_canonical_axis": [
            {"axis": "z_up", "family": "0/4"},
            {"axis": "north", "family": "2/4"},
            {"axis": "east", "family": "4/6"},
        ],
        "stationxml_azimuth_dip_degrees": orientations.tolist(),
        "direction_cosine_rows_zne": rows.tolist(),
        "inverse_zne_from_sensor_rows": inverse.tolist(),
        "sensor_vectors": sensor.tolist(),
        "canonical_zne_output": canonical.tolist(),
        "maximum_absolute_reconstruction_delta": maximum_delta,
    }


def build_audit() -> JsonObject:
    """Build the complete deterministic public-only contract audit."""
    _require_versions()
    signals = _audit_signals()
    cross_input = _cross_language_input()
    families = [_family_result(family, signals, cross_input) for family in FAMILIES]
    orientation = _orientation_result(families)
    for family_result in families:
        cases = family_result["cases"]
        assert isinstance(cases, dict)
        passband = cases["passband"]["comparisons"]
        low = cases["low_transition"]["comparisons"]
        if (
            passband["registered"]["verdict"] != "pass"
            or low["registered"]["verdict"] != "fail"
            or low["no_extra_preprocess"]["verdict"] != "pass"
        ):
            raise RuntimeError("ADR-0050 audit did not isolate the frozen divergence")
    result: JsonObject = {
        "schema_version": SCHEMA_VERSION,
        "audit_identity": AUDIT_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "qualification": (
            "project-authored public stage-contract diagnosis only; not a natural-"
            "record, detector, latency, warning, or operational result"
        ),
        "runtime": {
            "python": "3.14",
            "numpy": np.__version__,
            "scipy": scipy.__version__,
            "obspy": obspy.__version__,
            "network_access_used": False,
        },
        "frozen_natural_limits": {
            "normalized_rmse_maximum": NATURAL_NRMSE_MAXIMUM,
            "rms_ratio": list(NATURAL_RMS_RATIO),
            "absolute_peak_ratio": list(NATURAL_PEAK_RATIO),
            "zero_lag_pearson_minimum": NATURAL_PEARSON_MINIMUM,
            "best_lag": 0,
        },
        "contract": {
            "production": (
                "causal bounded full-response equalizer targeting fourth-order "
                "0.5-20 Hz Butterworth plus declared residual delay and causal "
                "65-tap anti-alias decimation"
            ),
            "registered_finalized_reference": (
                "segment-wide zero-mean/time taper plus permanent 0.25/0.4/22/25 "
                "Hz spectral taper during response removal, then the same target "
                "filters, residual delay, and anti-alias decimation"
            ),
            "isolated_difference": (
                "the finalized reference spectral taper removes low-transition "
                "energy that the causal production high-pass attenuates but retains"
            ),
        },
        "scope": {
            "covered": [
                (
                    "project-authored impulse, sinusoid, and deterministic "
                    "broadband signals"
                ),
                "all registered bounded-full 0/4, 2/4, and 4/6 root families",
                "response initializer, target passband, and residual FIR",
                "permanent finalized-reference spectral prefilter",
                "causal 100-to-50 Hz anti-alias resampling",
                "transport-boundary state preservation and gap/overlap reset",
                "post-reset response and resampling validity edges",
                "oblique StationXML orientation using all three family outputs",
            ],
            "not_used": [
                "provider payloads",
                "sealed Stage-2 artifacts",
                "private plots or protected slices",
                "network access",
            ],
            "unresolved": [
                "whether production or finalized reference is physically authoritative",
                "whether the public counterexample explains any private EXP-0010 value",
            ],
        },
        "configuration": {
            "native_sample_rate_hz": SAMPLE_RATE_HZ,
            "target_sample_rate_hz": TARGET_RATE_HZ,
            "high_pass_hz": HIGH_PASS_HZ,
            "low_pass_hz": LOW_PASS_HZ,
            "response_removal_prefilter_hz": [0.25, 0.4, 22.0, 25.0],
            "declared_correction_seconds": DECLARED_CORRECTION_SECONDS,
            "target_delay_samples": TARGET_DELAY_SAMPLES,
            "residual_delay_seconds": RESIDUAL_DELAY_SECONDS,
            "native_samples_per_signal": AUDIT_NATIVE_SAMPLES,
            "guard_rule": "ceil(0.05 * duration) + 60 seconds from both ends",
            "cross_language_samples": CROSS_LANGUAGE_SAMPLES,
            "streaming_maximum_absolute_delta": (STREAMING_MAXIMUM_ABSOLUTE_DELTA),
        },
        "families": families,
        "orientation_contract": orientation,
        "aggregate": {
            "family_count": len(families),
            "all_registered_root_families_covered": True,
            "all_passband_registered_comparisons_pass": True,
            "all_low_transition_registered_comparisons_fail": True,
            "all_low_transition_no_extra_prefilter_controls_pass": True,
            "prefilter_contract_divergence_is_value_independent": True,
            "time_preprocess_isolated_as_primary_divergence": False,
            "transport_boundary_state_preserved": True,
            "gap_overlap_state_reset_explicit": True,
            "warmup_and_resampling_validity_edges_explicit": True,
            "oblique_orientation_oracle_available": True,
            "all_registered_public_stage_boundaries_exercised": True,
            "private_exp0010_values_used": False,
            "private_exp0010_failure_causally_attributed": False,
            "scientific_gate_result": False,
        },
        "claim_limits": {
            "production_defect_proven": False,
            "reference_authority_proven": False,
            "detector_threshold_tuning": False,
            "detector_or_picker_selection": False,
            "protected_comparison": False,
            "captured_or_modeled_latency": False,
            "warning_time": False,
            "warning_capability": False,
            "operational_qualification": False,
        },
        "deterministic_summary_sha256": "0" * 64,
    }
    result["deterministic_summary_sha256"] = hashlib.sha256(
        HASH_DOMAIN + canonical_sha256(result).encode("ascii")
    ).hexdigest()
    return result


def serialized_audit() -> bytes:
    """Return the pretty, deterministic fixture bytes."""
    return (json.dumps(build_audit(), indent=2, sort_keys=True) + "\n").encode()


def build_parser() -> argparse.ArgumentParser:
    """Build the no-network audit generator/checker command line."""
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--output", type=Path)
    mode.add_argument("--check", type=Path)
    return parser


def main() -> int:
    """Generate or verify the public ADR-0050 machine audit."""
    try:
        arguments = build_parser().parse_args()
        encoded = serialized_audit()
        if arguments.check is not None:
            observed = arguments.check.read_bytes()
            if observed != encoded:
                raise RuntimeError("ADR-0050 audit fixture is stale")
        else:
            output: Path = arguments.output
            if output.exists():
                raise RuntimeError("ADR-0050 audit output must be new and no-clobber")
            output.parent.mkdir(parents=True, exist_ok=True)
            with output.open("xb") as stream:
                stream.write(encoded)
    except (OSError, RuntimeError, ValueError) as error:
        print(f"ADR-0050 audit failed: {error}", file=sys.stderr)
        return 1
    result = json.loads(encoded)
    print(
        json.dumps(
            {
                "schema_version": result["schema_version"],
                "audit_identity": result["audit_identity"],
                "deterministic_summary_sha256": result["deterministic_summary_sha256"],
                "prefilter_contract_divergence_is_value_independent": result[
                    "aggregate"
                ]["prefilter_contract_divergence_is_value_independent"],
                "scientific_gate_result": False,
            },
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
