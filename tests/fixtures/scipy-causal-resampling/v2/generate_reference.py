#!/usr/bin/env python3
"""Generate or verify the phase-preserving integer-decimation fixture.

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
INPUT_SAMPLE_RATE_HZ = 100
TARGET_SAMPLE_RATE_HZ = 50
DECIMATION_FACTOR = INPUT_SAMPLE_RATE_HZ // TARGET_SAMPLE_RATE_HZ
FILTER_HALF_LENGTH_TARGET_SAMPLES = 16
FILTER_TAP_COUNT = 2 * FILTER_HALF_LENGTH_TARGET_SAMPLES * DECIMATION_FACTOR + 1
CUTOFF_FRACTION_OF_TARGET_NYQUIST = 0.8
CUTOFF_HZ = CUTOFF_FRACTION_OF_TARGET_NYQUIST * TARGET_SAMPLE_RATE_HZ / 2.0
PHASE_ZERO_INPUT_START_UNIX_NANOS = 1_786_669_323_000_000_000
REGISTERED_PHASES_NANOS = (0, 8_300_000, 8_391_000, 8_393_000, 8_394_000)
INPUT_PERIOD_NANOS = 1_000_000_000 // INPUT_SAMPLE_RATE_HZ
TARGET_PERIOD_NANOS = 1_000_000_000 // TARGET_SAMPLE_RATE_HZ
SPLIT_INDEX = 103
VALID_INPUT_FROM_INDEX = 23
FREQUENCIES_HZ = (0.0, 5.0, 10.0, 18.0, 20.0, 22.5, 25.0, 40.0, 49.0)
REFERENCE_PATH = Path(__file__).with_name("reference.json")


def require_versions() -> None:
    if np.__version__ != EXPECTED_NUMPY or scipy.__version__ != EXPECTED_SCIPY:
        raise SystemExit(
            "reference generation requires "
            f"numpy=={EXPECTED_NUMPY} and scipy=={EXPECTED_SCIPY}; observed "
            f"numpy=={np.__version__} and scipy=={scipy.__version__}"
        )


def synthetic_input() -> np.ndarray:
    """Project-authored passband/alias tones plus impulse and step edges."""

    time_seconds = np.arange(257, dtype=np.float64) / INPUT_SAMPLE_RATE_HZ
    values = (
        0.6 * np.sin(2.0 * np.pi * 4.0 * time_seconds)
        + 0.25 * np.sin(2.0 * np.pi * 18.0 * time_seconds)
        + 0.35 * np.sin(2.0 * np.pi * 32.0 * time_seconds)
    )
    values[19] += 1.25
    values[151:] -= 0.3
    return values


def output_indices(sample_count: int) -> list[int]:
    """Select the semantic sample-zero phase for an exact integer ratio."""

    return list(range(0, sample_count, DECIMATION_FACTOR))


def phase_case(phase_nanos: int, selected_indices: list[int]) -> dict[str, object]:
    input_start = PHASE_ZERO_INPUT_START_UNIX_NANOS + phase_nanos
    return {
        "phase_nanos": phase_nanos,
        "input_start_unix_nanos": input_start,
        "output_timestamps_unix_nanos": [
            input_start + index * INPUT_PERIOD_NANOS for index in selected_indices
        ],
    }


def build_reference() -> dict[str, object]:
    taps = signal.firwin(
        FILTER_TAP_COUNT,
        CUTOFF_HZ,
        window="hamming",
        pass_zero="lowpass",
        scale=True,
        fs=INPUT_SAMPLE_RATE_HZ,
    )
    values = synthetic_input()
    filtered = signal.lfilter(taps, [1.0], values)
    initial_state = np.zeros(FILTER_TAP_COUNT - 1, dtype=np.float64)
    first_filtered, first_state = signal.lfilter(
        taps, [1.0], values[:SPLIT_INDEX], zi=initial_state
    )
    second_filtered, second_state = signal.lfilter(
        taps, [1.0], values[SPLIT_INDEX:], zi=first_state
    )
    split_filtered = np.concatenate((first_filtered, second_filtered))
    split_maximum_absolute_error = float(np.max(np.abs(split_filtered - filtered)))
    if split_maximum_absolute_error > 2.0e-14:
        raise SystemExit(
            "split filtering exceeded the registered 2e-14 tolerance: "
            f"{split_maximum_absolute_error:.17e}"
        )

    selected_indices = output_indices(len(values))
    resampled = filtered[selected_indices]
    required_valid_inputs = FILTER_TAP_COUNT
    valid_input_run = 0
    valid_from_output_index: int | None = None
    selected_index = 0
    for input_index in range(len(values)):
        if input_index >= VALID_INPUT_FROM_INDEX:
            valid_input_run += 1
        else:
            valid_input_run = 0
        if selected_index < len(selected_indices) and selected_indices[selected_index] == input_index:
            if valid_input_run >= required_valid_inputs and valid_from_output_index is None:
                valid_from_output_index = selected_index
            selected_index += 1

    angular = 2.0 * np.pi * np.asarray(FREQUENCIES_HZ) / INPUT_SAMPLE_RATE_HZ
    _, response = signal.freqz(taps, [1.0], worN=angular)
    return {
        "schema": "eew.scipy-causal-resampling-reference/2",
        "reference": {
            "implementation": "scipy.signal.firwin+lfilter+freqz",
            "scipy_version": scipy.__version__,
            "numpy_version": np.__version__,
            "generator": "generate_reference.py/2",
            "input_definition": "three_tones+impulse+step/1",
            "initial_state": "zeros",
            "window": "hamming",
            "scaling": "unity_dc",
        },
        "configuration": {
            "input_sample_rate_hz": INPUT_SAMPLE_RATE_HZ,
            "target_sample_rate_hz": TARGET_SAMPLE_RATE_HZ,
            "decimation_factor": DECIMATION_FACTOR,
            "filter_half_length_target_samples": FILTER_HALF_LENGTH_TARGET_SAMPLES,
            "filter_tap_count": FILTER_TAP_COUNT,
            "cutoff_fraction_of_target_nyquist": CUTOFF_FRACTION_OF_TARGET_NYQUIST,
            "cutoff_hz": CUTOFF_HZ,
            "input_start_unix_nanos": PHASE_ZERO_INPUT_START_UNIX_NANOS,
            "input_period_nanos": INPUT_PERIOD_NANOS,
            "target_period_nanos": TARGET_PERIOD_NANOS,
            "signal_group_delay_input_samples": (FILTER_TAP_COUNT - 1) // 2,
            "signal_group_delay_target_samples": FILTER_HALF_LENGTH_TARGET_SAMPLES,
            "signal_group_delay_nanos": FILTER_HALF_LENGTH_TARGET_SAMPLES
            * TARGET_PERIOD_NANOS,
            "lookahead_samples": 0,
            "grid_anchor": "selected_component_window_timing_basis_phase",
            "decimation_phase_semantics": "semantic_window_sample_zero_then_exact_integer_factor",
        },
        "registered_phases_nanos": list(REGISTERED_PHASES_NANOS),
        "phase_cases": [
            phase_case(phase_nanos, selected_indices)
            for phase_nanos in REGISTERED_PHASES_NANOS
        ],
        "taps": taps.tolist(),
        "input": values.tolist(),
        "filtered_at_input_rate": filtered.tolist(),
        "resampled_output": resampled.tolist(),
        "output_input_indices": selected_indices,
        "output_timestamps_unix_nanos": phase_case(0, selected_indices)[
            "output_timestamps_unix_nanos"
        ],
        "split": {
            "index": SPLIT_INDEX,
            "maximum_absolute_error": split_maximum_absolute_error,
            "first_final_state": first_state.tolist(),
            "second_final_state": second_state.tolist(),
        },
        "validity": {
            "input_valid_from_index": VALID_INPUT_FROM_INDEX,
            "required_consecutive_valid_input_samples": required_valid_inputs,
            "valid_from_output_index": valid_from_output_index,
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
