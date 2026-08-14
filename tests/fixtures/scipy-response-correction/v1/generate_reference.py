#!/usr/bin/env python3
"""Generate or verify the independent causal response-correction fixture.

This offline script is not imported by the Rust workspace and cannot act as a
runtime fallback. Use an environment containing exactly the pinned versions in
requirements.txt, then run this file with --check.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path

import numpy as np
import scipy
from scipy import signal


EXPECTED_NUMPY = "2.5.2"
EXPECTED_SCIPY = "1.18.0"
SAMPLE_RATE_HZ = 100.0
HIGH_PASS_HZ = 0.5
LOW_PASS_HZ = 20.0
SENSITIVITY_FREQUENCY_HZ = 10.0
NORMALIZATION_FREQUENCY_HZ = 10.0
SENSOR_POLES = (-8.884 - 8.887j, -8.884 + 8.887j)
SENSOR_ZEROS = (0.0j, 0.0j)
SPLIT_INDEX = 61
FREQUENCIES_HZ = (0.1, 0.5, 1.0, 5.0, 10.0, 20.0, 30.0, 49.0)
REFERENCE_PATH = Path(__file__).with_name("reference.json")


def require_versions() -> None:
    if np.__version__ != EXPECTED_NUMPY or scipy.__version__ != EXPECTED_SCIPY:
        raise SystemExit(
            "reference generation requires "
            f"numpy=={EXPECTED_NUMPY} and scipy=={EXPECTED_SCIPY}; observed "
            f"numpy=={np.__version__} and scipy=={scipy.__version__}"
        )


def sensor_response(frequency_hz: float, normalization_factor: float) -> complex:
    s = 2.0j * np.pi * frequency_hz
    numerator = normalization_factor * np.prod(
        np.asarray([s - root for root in SENSOR_ZEROS], dtype=np.complex128)
    )
    denominator = np.prod(
        np.asarray([s - root for root in SENSOR_POLES], dtype=np.complex128)
    )
    return complex(numerator / denominator)


def synthetic_input() -> np.ndarray:
    """Project-authored tones plus impulse and step edge cases."""

    time_seconds = np.arange(128, dtype=np.float64) / SAMPLE_RATE_HZ
    values = (
        0.4 * np.sin(2.0 * np.pi * 0.2 * time_seconds)
        + 0.7 * np.sin(2.0 * np.pi * 4.0 * time_seconds)
        + 0.2 * np.sin(2.0 * np.pi * 28.0 * time_seconds)
    )
    values[17] += 1.1
    values[73:] -= 0.35
    return values


def build_sections() -> tuple[np.ndarray, np.ndarray, float]:
    high_pass = signal.butter(
        2,
        HIGH_PASS_HZ,
        btype="highpass",
        fs=SAMPLE_RATE_HZ,
        output="sos",
    )
    low_pass = signal.butter(
        2,
        LOW_PASS_HZ,
        btype="lowpass",
        fs=SAMPLE_RATE_HZ,
        output="sos",
    )

    prewarped_high_pass = 2.0 * SAMPLE_RATE_HZ * np.tan(
        np.pi * HIGH_PASS_HZ / SAMPLE_RATE_HZ
    )
    _, high_pass_poles, _ = signal.butter(
        2,
        prewarped_high_pass,
        btype="highpass",
        analog=True,
        output="zpk",
    )
    digital_zeros, digital_poles, digital_gain = signal.bilinear_zpk(
        np.asarray(SENSOR_POLES, dtype=np.complex128),
        high_pass_poles,
        1.0,
        SAMPLE_RATE_HZ,
    )
    correction_high_pass = signal.zpk2sos(
        digital_zeros,
        digital_poles,
        digital_gain,
    )
    anchor_omega = np.asarray(
        [2.0 * np.pi * SENSITIVITY_FREQUENCY_HZ / SAMPLE_RATE_HZ],
        dtype=np.float64,
    )
    _, raw_anchor = signal.sosfreqz(correction_high_pass, worN=anchor_omega)
    _, target_anchor = signal.sosfreqz(high_pass, worN=anchor_omega)
    correction_high_pass[0, :3] *= abs(target_anchor[0]) / abs(raw_anchor[0])
    sections = np.concatenate((correction_high_pass, low_pass), axis=0)

    unnormalized = abs(sensor_response(NORMALIZATION_FREQUENCY_HZ, 1.0))
    normalization_factor = 1.0 / unnormalized
    return sections, high_pass, float(normalization_factor)


def build_reference() -> dict[str, object]:
    sections, high_pass, normalization_factor = build_sections()
    values = synthetic_input()
    output = signal.sosfilt(sections, values)
    initial_state = np.zeros((2, 2), dtype=np.float64)
    first_output, first_state = signal.sosfilt(
        sections, values[:SPLIT_INDEX], zi=initial_state
    )
    second_output, second_state = signal.sosfilt(
        sections, values[SPLIT_INDEX:], zi=first_state
    )
    if not np.array_equal(np.concatenate((first_output, second_output)), output):
        raise SystemExit("split filtering did not exactly match one-shot filtering")

    angular_frequencies = (
        2.0 * np.pi * np.asarray(FREQUENCIES_HZ, dtype=np.float64) / SAMPLE_RATE_HZ
    )
    _, response = signal.sosfreqz(sections, worN=angular_frequencies)
    _, anchor_high_pass = signal.sosfreqz(
        high_pass,
        worN=np.asarray(
            [2.0 * np.pi * SENSITIVITY_FREQUENCY_HZ / SAMPLE_RATE_HZ]
        ),
    )

    return {
        "schema": "eew.scipy-response-correction-reference/1",
        "reference": {
            "implementation": "scipy.signal.butter+bilinear_zpk+zpk2sos+sosfilt+sosfreqz",
            "scipy_version": scipy.__version__,
            "numpy_version": np.__version__,
            "generator": "generate_reference.py/1",
            "input_definition": "three_tones+impulse+step/1",
            "initial_state": "zeros",
            "section_order": ["response_correction_high_pass", "low_pass"],
        },
        "configuration": {
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "high_pass_hz": HIGH_PASS_HZ,
            "low_pass_hz": LOW_PASS_HZ,
            "sensitivity_frequency_hz": SENSITIVITY_FREQUENCY_HZ,
            "normalization_frequency_hz": NORMALIZATION_FREQUENCY_HZ,
            "normalization_factor": normalization_factor,
            "sensor_zeros": [[root.real, root.imag] for root in SENSOR_ZEROS],
            "sensor_poles": [[root.real, root.imag] for root in SENSOR_POLES],
            "anchor_high_pass_magnitude": float(abs(anchor_high_pass[0])),
        },
        "sos": sections.tolist(),
        "input": values.tolist(),
        "output": output.tolist(),
        "split": {
            "index": SPLIT_INDEX,
            "first_final_state": first_state.tolist(),
            "second_final_state": second_state.tolist(),
        },
        "frequency_response": [
            {
                "frequency_hz": frequency_hz,
                "magnitude": float(abs(value)),
                "phase_radians": float(np.angle(value)),
            }
            for frequency_hz, value in zip(FREQUENCIES_HZ, response, strict=True)
        ],
    }


def serialized_reference() -> bytes:
    return (json.dumps(build_reference(), indent=2) + "\n").encode("utf-8")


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
