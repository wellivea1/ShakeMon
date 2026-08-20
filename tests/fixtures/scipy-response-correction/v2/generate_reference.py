#!/usr/bin/env python3
"""Generate or verify the independent bounded full-response fixture.

This offline implementation deliberately uses SciPy's ZPK, SOS, frequency-
response, and streaming filters rather than Rust production code. It contains
only a project-authored synthetic response and cannot act as a runtime fallback.
Run it in the pinned environment from requirements.txt, then use --check in CI.
"""

from __future__ import annotations

import argparse
import json
from dataclasses import dataclass
from pathlib import Path

import numpy as np
import scipy
from scipy import signal


EXPECTED_NUMPY = "2.5.2"
EXPECTED_SCIPY = "1.18.0"
SAMPLE_RATE_HZ = 100.0
HIGH_PASS_HZ = 0.5
LOW_PASS_HZ = 20.0
SENSITIVITY_FREQUENCY_HZ = 1.0
NORMALIZATION_FREQUENCY_HZ = 1.0
NORMALIZATION_FACTOR = 1.0
DECLARED_CORRECTION_SECONDS = 0.02
TARGET_DELAY_SAMPLES = 7
DESIGN_POINTS = 4_097
VALIDATION_POINTS = 16_385
MAX_TAPS = 65
TRANSIENT_SAMPLES = 262_144
TRANSIENT_GUARD_SAMPLES = 4_096
STARTUP_SAMPLES = 3_000
TAP_COUNTS = (9, 17, 33, 65)
RIDGE_EXPONENTS = (14, 16, 18, 20, 22, 24, 26)
MAX_MAGNITUDE_ERROR = 0.01
RMS_MAGNITUDE_ERROR = 0.005
MAX_DELAY_ERROR_SECONDS = 0.0005
MAX_DELAY_SPREAD_SECONDS = 0.00025
MAX_RESOLUTION_MAGNITUDE_DELTA = 1.0e-6
MAX_RESOLUTION_DELAY_DELTA_SECONDS = 1.0e-6
MAX_FIR_GAIN = 4.0
MAX_FIR_L1 = 8.0
SPLIT_INDEX = 211
FREQUENCIES_HZ = (0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 30.0, 49.0)
SENSOR_ZEROS = (0.0j, 0.0j, -0.02 + 0.0j, -0.02 + 0.0j)
SENSOR_POLES = (
    -0.015 - 0.015j,
    -0.015 + 0.015j,
    -0.02 + 0.0j,
    -0.03 + 0.0j,
    -35.0 - 70.0j,
    -35.0 + 70.0j,
)
DIGITAL_FIR = np.asarray(
    [0.02, -0.03, 0.05, 0.78, 0.25, -0.10, 0.04, -0.02, 0.01],
    dtype=np.float64,
)
REFERENCE_PATH = Path(__file__).with_name("reference.json")


@dataclass(frozen=True)
class Sweep:
    maximum_magnitude_error: float
    rms_magnitude_error: float
    mean_delay_seconds: float
    delay_spread_seconds: float
    residual_fir_maximum_gain: float


def require_versions() -> None:
    if np.__version__ != EXPECTED_NUMPY or scipy.__version__ != EXPECTED_SCIPY:
        raise SystemExit(
            "reference generation requires "
            f"numpy=={EXPECTED_NUMPY} and scipy=={EXPECTED_SCIPY}; observed "
            f"numpy=={np.__version__} and scipy=={scipy.__version__}"
        )


def analog_response(frequencies_hz: np.ndarray) -> np.ndarray:
    s = 2.0j * np.pi * frequencies_hz
    response = np.full(frequencies_hz.shape, NORMALIZATION_FACTOR, np.complex128)
    for root in SENSOR_ZEROS:
        response *= s - root
    for root in SENSOR_POLES:
        response /= s - root
    return response


def digital_response(frequencies_hz: np.ndarray) -> np.ndarray:
    omega = 2.0 * np.pi * frequencies_hz / SAMPLE_RATE_HZ
    _, response = signal.freqz(DIGITAL_FIR, worN=omega)
    return response


def target_sections() -> np.ndarray:
    high = signal.butter(
        4, HIGH_PASS_HZ, btype="highpass", fs=SAMPLE_RATE_HZ, output="sos"
    )
    low = signal.butter(
        4, LOW_PASS_HZ, btype="lowpass", fs=SAMPLE_RATE_HZ, output="sos"
    )
    return np.concatenate((high, low), axis=0)


def bilinear_roots(roots: list[complex]) -> list[complex]:
    scale = 2.0 * SAMPLE_RATE_HZ
    return [(scale + root) / (scale - root) for root in roots]


def build_base_sections(target_sos: np.ndarray) -> np.ndarray:
    high_zeros, high_poles, _ = signal.butter(
        4, HIGH_PASS_HZ, btype="highpass", fs=SAMPLE_RATE_HZ, output="zpk"
    )
    low_zeros, low_poles, _ = signal.butter(
        4, LOW_PASS_HZ, btype="lowpass", fs=SAMPLE_RATE_HZ, output="zpk"
    )
    remaining_high = list(high_zeros)
    remaining_low = list(low_zeros)
    inverse_poles: list[complex] = []
    for left, right in zip(SENSOR_ZEROS[::2], SENSOR_ZEROS[1::2], strict=True):
        if left == 0.0j and right == 0.0j:
            del remaining_high[:2]
        else:
            inverse_poles.extend(bilinear_roots([left, right]))
    del remaining_low[: len(SENSOR_POLES) - len(SENSOR_ZEROS)]
    correction_zeros = (
        bilinear_roots(list(SENSOR_POLES)) + remaining_high + remaining_low
    )
    correction_poles = list(high_poles) + list(low_poles) + inverse_poles
    base = signal.zpk2sos(correction_zeros, correction_poles, 1.0)
    omega = np.asarray([2.0 * np.pi * SENSITIVITY_FREQUENCY_HZ / SAMPLE_RATE_HZ])
    _, raw_anchor = signal.sosfreqz(base, worN=omega)
    _, target_anchor = signal.sosfreqz(target_sos, worN=omega)
    base[0, :3] *= abs(target_anchor[0]) / abs(raw_anchor[0])
    return base


def response_context(
    frequencies_hz: np.ndarray,
    base_sos: np.ndarray,
    target_sos: np.ndarray,
) -> tuple[np.ndarray, np.ndarray]:
    omega = 2.0 * np.pi * frequencies_hz / SAMPLE_RATE_HZ
    _, base = signal.sosfreqz(base_sos, worN=omega)
    _, target = signal.sosfreqz(target_sos, worN=omega)
    anchor = np.asarray([SENSITIVITY_FREQUENCY_HZ], dtype=np.float64)
    anchor_magnitude = abs((analog_response(anchor) * digital_response(anchor))[0])
    actual = analog_response(frequencies_hz) * digital_response(frequencies_hz)
    actual /= anchor_magnitude
    return actual * base, target


def build_normal_system(
    base_sos: np.ndarray, target_sos: np.ndarray
) -> tuple[np.ndarray, np.ndarray]:
    frequencies = np.linspace(HIGH_PASS_HZ, LOW_PASS_HZ, DESIGN_POINTS)
    omega = 2.0 * np.pi * frequencies / SAMPLE_RATE_HZ
    actual, target = response_context(frequencies, base_sos, target_sos)
    delayed_target = target * np.exp(-1.0j * omega * TARGET_DELAY_SAMPLES)
    basis = np.exp(-1.0j * np.outer(omega, np.arange(MAX_TAPS)))
    matrix = actual[:, np.newaxis] * basis
    divisor = 2.0 * DESIGN_POINTS
    gram = np.real(matrix.conj().T @ matrix) / divisor
    vector = np.real(matrix.conj().T @ delayed_target) / divisor
    return gram, vector


def solve_candidate(
    gram: np.ndarray, vector: np.ndarray, tap_count: int, ridge: float
) -> np.ndarray:
    matrix = gram[:tap_count, :tap_count].copy()
    maximum_diagonal = float(np.max(np.diag(matrix)))
    matrix += np.eye(tap_count) * ridge * maximum_diagonal
    lower = np.linalg.cholesky(matrix)
    intermediate = np.linalg.solve(lower, vector[:tap_count])
    return np.linalg.solve(lower.T, intermediate)


def sweep(
    base_sos: np.ndarray,
    target_sos: np.ndarray,
    taps: np.ndarray,
    points: int,
) -> Sweep:
    frequencies = np.linspace(HIGH_PASS_HZ, LOW_PASS_HZ, points)
    omega = 2.0 * np.pi * frequencies / SAMPLE_RATE_HZ
    actual, target = response_context(frequencies, base_sos, target_sos)
    _, fir = signal.freqz(taps, worN=omega)
    ratio = actual * fir / target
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
    return Sweep(
        maximum_magnitude_error=float(np.max(np.abs(errors))),
        rms_magnitude_error=float(np.sqrt(np.sum(errors * errors * weights) / divisor)),
        mean_delay_seconds=float(np.sum(delays * weights) / divisor),
        delay_spread_seconds=float(np.max(delays) - np.min(delays)),
        residual_fir_maximum_gain=float(np.max(np.abs(fir))),
    )


def select_candidate(
    base_sos: np.ndarray, target_sos: np.ndarray
) -> tuple[np.ndarray, int, int, Sweep, Sweep]:
    gram, vector = build_normal_system(base_sos, target_sos)
    for tap_count in TAP_COUNTS:
        for ridge_exponent in RIDGE_EXPONENTS:
            ridge = 2.0**-ridge_exponent
            try:
                taps = solve_candidate(gram, vector, tap_count, ridge)
            except np.linalg.LinAlgError:
                continue
            check = sweep(base_sos, target_sos, taps, DESIGN_POINTS)
            fine = sweep(base_sos, target_sos, taps, VALIDATION_POINTS)
            deltas = (
                abs(fine.maximum_magnitude_error - check.maximum_magnitude_error),
                abs(fine.rms_magnitude_error - check.rms_magnitude_error),
                abs(fine.mean_delay_seconds - check.mean_delay_seconds),
                abs(fine.delay_spread_seconds - check.delay_spread_seconds),
            )
            if deltas[0] > MAX_RESOLUTION_MAGNITUDE_DELTA:
                continue
            if deltas[1] > MAX_RESOLUTION_MAGNITUDE_DELTA:
                continue
            if deltas[2] > MAX_RESOLUTION_DELAY_DELTA_SECONDS:
                continue
            if deltas[3] > MAX_RESOLUTION_DELAY_DELTA_SECONDS:
                continue
            l1_norm = float(np.sum(np.abs(taps)))
            target_delay_seconds = TARGET_DELAY_SAMPLES / SAMPLE_RATE_HZ
            if (
                fine.maximum_magnitude_error + deltas[0] <= MAX_MAGNITUDE_ERROR
                and fine.rms_magnitude_error + deltas[1] <= RMS_MAGNITUDE_ERROR
                and abs(fine.mean_delay_seconds - target_delay_seconds) + deltas[2]
                <= MAX_DELAY_ERROR_SECONDS
                and fine.delay_spread_seconds + deltas[3] <= MAX_DELAY_SPREAD_SECONDS
                and fine.residual_fir_maximum_gain <= MAX_FIR_GAIN
                and l1_norm <= MAX_FIR_L1
            ):
                return taps, tap_count, ridge_exponent, check, fine
    raise SystemExit("the project-authored response has no registered candidate")


def synthetic_input() -> np.ndarray:
    time_seconds = np.arange(512, dtype=np.float64) / SAMPLE_RATE_HZ
    values = (
        0.4 * np.sin(2.0 * np.pi * 0.2 * time_seconds)
        + 0.7 * np.sin(2.0 * np.pi * 4.0 * time_seconds)
        + 0.2 * np.sin(2.0 * np.pi * 28.0 * time_seconds)
    )
    values[17] += 1.1
    values[273:] -= 0.35
    return values


def stream_filter(
    base_sos: np.ndarray, taps: np.ndarray, values: np.ndarray
) -> tuple[np.ndarray, np.ndarray, np.ndarray]:
    sos_state = np.zeros((len(base_sos), 2), dtype=np.float64)
    fir_state = np.zeros(len(taps) - 1, dtype=np.float64)
    first_sos, sos_state = signal.sosfilt(base_sos, values[:SPLIT_INDEX], zi=sos_state)
    first, fir_state = signal.lfilter(taps, [1.0], first_sos, zi=fir_state)
    second_sos, sos_state = signal.sosfilt(base_sos, values[SPLIT_INDEX:], zi=sos_state)
    second, fir_state = signal.lfilter(taps, [1.0], second_sos, zi=fir_state)
    del sos_state, fir_state
    return np.concatenate((first, second)), first, second


def complex_rows(
    frequencies: tuple[float, ...], response: np.ndarray
) -> list[dict[str, float]]:
    return [
        {
            "frequency_hz": frequency,
            "real": float(value.real),
            "imaginary": float(value.imag),
            "magnitude": float(abs(value)),
            "phase_radians": float(np.angle(value)),
        }
        for frequency, value in zip(frequencies, response, strict=True)
    ]


def build_reference() -> dict[str, object]:
    target_sos = target_sections()
    base_sos = build_base_sections(target_sos)
    taps, tap_count, ridge_exponent, check, fine = select_candidate(
        base_sos, target_sos
    )
    values = synthetic_input()
    output, first_output, second_output = stream_filter(base_sos, taps, values)
    one_shot = signal.lfilter(taps, [1.0], signal.sosfilt(base_sos, values))
    split_maximum_absolute_delta = float(np.max(np.abs(output - one_shot)))
    if split_maximum_absolute_delta > 2.0e-14:
        raise SystemExit(
            "split filtering exceeded the registered roundoff bound: "
            f"{split_maximum_absolute_delta}"
        )

    impulse = np.zeros(TRANSIENT_SAMPLES, dtype=np.float64)
    impulse[0] = 1.0
    impulse_response = signal.lfilter(taps, [1.0], signal.sosfilt(base_sos, impulse))
    absolute = np.abs(impulse_response)
    total = float(np.sum(absolute))
    tail_fraction = float(np.sum(absolute[STARTUP_SAMPLES:]) / total)
    guard_fraction = float(np.sum(absolute[-TRANSIENT_GUARD_SAMPLES:]) / total)

    frequencies = np.asarray(FREQUENCIES_HZ, dtype=np.float64)
    omega = 2.0 * np.pi * frequencies / SAMPLE_RATE_HZ
    _, base_response = signal.sosfreqz(base_sos, worN=omega)
    _, fir_response = signal.freqz(taps, worN=omega)
    correction_response = base_response * fir_response
    actual, target = response_context(frequencies, base_sos, target_sos)
    ratio = actual * fir_response / target

    return {
        "schema": "eew.scipy-bounded-full-response-reference/2",
        "reference": {
            "implementation": "scipy.signal.butter+bilinear_zpk+zpk2sos+sosfreqz+freqz+sosfilt+lfilter",
            "scipy_version": scipy.__version__,
            "numpy_version": np.__version__,
            "generator": "generate_reference.py/2",
            "input_definition": "three_tones+impulse+step/2",
            "initial_state": "zeros",
            "evidence_class": "registered_synthetic_fault_injection",
        },
        "configuration": {
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "high_pass_hz": HIGH_PASS_HZ,
            "low_pass_hz": LOW_PASS_HZ,
            "sensitivity_frequency_hz": SENSITIVITY_FREQUENCY_HZ,
            "normalization_frequency_hz": NORMALIZATION_FREQUENCY_HZ,
            "normalization_factor": NORMALIZATION_FACTOR,
            "declared_correction_seconds": DECLARED_CORRECTION_SECONDS,
            "target_delay_samples": TARGET_DELAY_SAMPLES,
            "sensor_zeros": [[root.real, root.imag] for root in SENSOR_ZEROS],
            "sensor_poles": [[root.real, root.imag] for root in SENSOR_POLES],
            "digital_fir": DIGITAL_FIR.tolist(),
        },
        "selection": {
            "tap_count": tap_count,
            "ridge_exponent": ridge_exponent,
            "ridge": 2.0**-ridge_exponent,
            "residual_fir_taps": taps.tolist(),
        },
        "base_sos": base_sos.tolist(),
        "correction_frequency_response": complex_rows(
            FREQUENCIES_HZ, correction_response
        ),
        "corrected_target_ratio": complex_rows(FREQUENCIES_HZ, ratio),
        "validation": {
            "design": check.__dict__,
            "fine": fine.__dict__,
            "resolution": {
                "maximum_magnitude_error_delta": abs(
                    fine.maximum_magnitude_error - check.maximum_magnitude_error
                ),
                "rms_magnitude_error_delta": abs(
                    fine.rms_magnitude_error - check.rms_magnitude_error
                ),
                "mean_delay_seconds_delta": abs(
                    fine.mean_delay_seconds - check.mean_delay_seconds
                ),
                "delay_spread_seconds_delta": abs(
                    fine.delay_spread_seconds - check.delay_spread_seconds
                ),
            },
            "residual_fir_l1_norm": float(np.sum(np.abs(taps))),
            "transient_tail_mass_fraction": tail_fraction,
            "transient_guard_mass_fraction": guard_fraction,
        },
        "input": values.tolist(),
        "output": output.tolist(),
        "split": {
            "index": SPLIT_INDEX,
            "one_shot_maximum_absolute_delta": split_maximum_absolute_delta,
            "first_output": first_output.tolist(),
            "second_output": second_output.tolist(),
        },
    }


def serialized_reference() -> bytes:
    return (json.dumps(build_reference(), indent=2) + "\n").encode()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--check",
        action="store_true",
        help="fail unless reference.json is byte-identical to regenerated output",
    )
    arguments = parser.parse_args()
    require_versions()
    generated = serialized_reference()
    if arguments.check:
        if not REFERENCE_PATH.is_file() or REFERENCE_PATH.read_bytes() != generated:
            raise SystemExit(f"{REFERENCE_PATH} is stale; regenerate without --check")
        return
    REFERENCE_PATH.write_bytes(generated)


if __name__ == "__main__":
    main()
