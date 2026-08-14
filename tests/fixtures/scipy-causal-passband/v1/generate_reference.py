#!/usr/bin/env python3
"""Generate or verify the SciPy causal-passband differential fixture.

This is an offline, non-authoritative evaluation tool. It is not imported by
the Rust workspace or available as a runtime fallback. Use exactly:

    python -m pip install numpy==2.5.2 scipy==1.18.0
    python generate_reference.py --check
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
SPLIT_INDEX = 37
FREQUENCIES_HZ = (0.1, 0.5, 1.0, 5.0, 10.0, 20.0, 30.0, 49.0)
REFERENCE_PATH = Path(__file__).with_name("reference.json")


def require_versions() -> None:
    if np.__version__ != EXPECTED_NUMPY or scipy.__version__ != EXPECTED_SCIPY:
        raise SystemExit(
            "reference generation requires "
            f"numpy=={EXPECTED_NUMPY} and scipy=={EXPECTED_SCIPY}; observed "
            f"numpy=={np.__version__} and scipy=={scipy.__version__}"
        )


def synthetic_input() -> np.ndarray:
    """Return a deterministic project-authored mixed-band fault fixture."""

    time_seconds = np.arange(64, dtype=np.float64) / SAMPLE_RATE_HZ
    values = (
        np.sin(2.0 * np.pi * 0.2 * time_seconds)
        + 0.5 * np.sin(2.0 * np.pi * 5.0 * time_seconds)
        + 0.25 * np.sin(2.0 * np.pi * 30.0 * time_seconds)
    )
    values[13] += 1.25
    values[32:] += 0.4
    return values


def build_reference() -> dict[str, object]:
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
    sections = np.concatenate((high_pass, low_pass), axis=0)
    values = synthetic_input()
    output = signal.sosfilt(sections, values)
    initial_state = np.zeros((2, 2), dtype=np.float64)
    first_output, first_state = signal.sosfilt(
        sections,
        values[:SPLIT_INDEX],
        zi=initial_state,
    )
    second_output, second_state = signal.sosfilt(
        sections,
        values[SPLIT_INDEX:],
        zi=first_state,
    )
    if not np.array_equal(np.concatenate((first_output, second_output)), output):
        raise SystemExit("split SciPy filtering did not exactly match one-shot filtering")
    angular_frequencies = (
        2.0 * np.pi * np.asarray(FREQUENCIES_HZ, dtype=np.float64) / SAMPLE_RATE_HZ
    )
    observed_frequencies, response = signal.sosfreqz(
        sections,
        worN=angular_frequencies,
    )
    if not np.array_equal(observed_frequencies, angular_frequencies):
        raise SystemExit("SciPy returned unexpected response frequencies")

    return {
        "schema": "eew.scipy-causal-passband-reference/1",
        "reference": {
            "implementation": "scipy.signal.butter+sosfilt+sosfreqz",
            "scipy_version": scipy.__version__,
            "numpy_version": np.__version__,
            "generator": "generate_reference.py/1",
            "input_definition": "three_tones+impulse+step/1",
            "initial_state": "zeros",
            "section_order": ["highpass", "lowpass"],
        },
        "configuration": {
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "high_pass_hz": HIGH_PASS_HZ,
            "low_pass_hz": LOW_PASS_HZ,
            "order_per_section": 2,
            "q": float(np.sqrt(0.5)),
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
