#!/usr/bin/env python3
"""Generate the project-authored EXP-0013 dual-unit passband contract.

The fixture contains no provider data. It fixes one acceleration and one
velocity StationXML sensitivity class, deterministic integer samples, native
100 Hz timing, contiguous filter state, warmup, and a visible post-gap reset.
SciPy supplies only the independent causal Butterworth calculation.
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
WINDOW_SAMPLES = 100
CONTIGUOUS_WINDOWS = 2
SKIPPED_WINDOWS_BEFORE_RESET_SEGMENT = 1
WARMUP_SAMPLES = 150
REFERENCE_PATH = Path(__file__).with_name("end_to_end_reference.json")


@dataclass(frozen=True)
class StationClass:
    """One exact project-authored instrument and unit class."""

    station_id: str
    fdsn: str
    instrument_role: str
    stationxml_input_unit: str
    scalar_physical_unit: str
    sensitivity_counts_per_unit: float
    sample_pattern_offset: int


STATIONS = (
    StationClass(
        station_id="AAA",
        fdsn="CI.AAA.--.HNZ",
        instrument_role="strong_motion_vertical",
        stationxml_input_unit="M/S**2",
        scalar_physical_unit="metres_per_second_squared",
        sensitivity_counts_per_unit=2000.0,
        sample_pattern_offset=0,
    ),
    StationClass(
        station_id="BBB",
        fdsn="CI.BBB.00.HHZ",
        instrument_role="broadband_vertical",
        stationxml_input_unit="M/S",
        scalar_physical_unit="metres_per_second",
        sensitivity_counts_per_unit=4000.0,
        sample_pattern_offset=37,
    ),
)


def require_versions() -> None:
    """Refuse fixture generation outside the registered NumPy/SciPy runtime."""
    if np.__version__ != EXPECTED_NUMPY or scipy.__version__ != EXPECTED_SCIPY:
        raise SystemExit(
            "reference generation requires "
            f"numpy=={EXPECTED_NUMPY} and scipy=={EXPECTED_SCIPY}; observed "
            f"numpy=={np.__version__} and scipy=={scipy.__version__}"
        )


def project_authored_counts(start: int, count: int, offset: int) -> np.ndarray:
    """Return deterministic bounded int32 samples with mixed bands and edges."""
    indices = np.arange(start + offset, start + offset + count, dtype=np.float64)
    time_seconds = indices / SAMPLE_RATE_HZ
    values = np.rint(
        5800.0 * np.sin(2.0 * np.pi * 0.2 * time_seconds)
        + 2400.0 * np.sin(2.0 * np.pi * 5.0 * time_seconds)
        + 850.0 * np.sin(2.0 * np.pi * 30.0 * time_seconds)
    ).astype(np.int32)
    if start == 0:
        values[13] += 5000 + offset
        values[132:] += 1200
    else:
        values[17] -= 4300 + offset
        values[61:] -= 750
    return values


def station_reference(station: StationClass, sections: np.ndarray) -> dict[str, object]:
    """Build one independently filtered typed station contract."""
    continuous_counts = project_authored_counts(
        0, WINDOW_SAMPLES * CONTIGUOUS_WINDOWS, station.sample_pattern_offset
    )
    continuous_scalar = (
        continuous_counts.astype(np.float64) / station.sensitivity_counts_per_unit
    )
    initial_state = np.zeros((2, 2), dtype=np.float64)
    first_output, first_state = signal.sosfilt(
        sections,
        continuous_scalar[:WINDOW_SAMPLES],
        zi=initial_state,
    )
    second_output, second_state = signal.sosfilt(
        sections,
        continuous_scalar[WINDOW_SAMPLES:],
        zi=first_state,
    )
    continuous_output = signal.sosfilt(sections, continuous_scalar)
    if not np.array_equal(
        np.concatenate((first_output, second_output)), continuous_output
    ):
        raise SystemExit(f"split filtering changed state for {station.station_id}")

    reset_start = WINDOW_SAMPLES * (
        CONTIGUOUS_WINDOWS + SKIPPED_WINDOWS_BEFORE_RESET_SEGMENT
    )
    reset_counts = project_authored_counts(
        reset_start, WINDOW_SAMPLES, station.sample_pattern_offset
    )
    reset_scalar = reset_counts.astype(np.float64) / station.sensitivity_counts_per_unit
    reset_output, reset_state = signal.sosfilt(
        sections,
        reset_scalar,
        zi=initial_state,
    )
    return {
        "station_id": station.station_id,
        "fdsn": station.fdsn,
        "instrument_role": station.instrument_role,
        "representation": {
            "raw_encoding": "int32",
            "stationxml_input_unit": station.stationxml_input_unit,
            "stationxml_output_unit": "COUNTS",
            "instrument_sensitivity_value": station.sensitivity_counts_per_unit,
            "sensitivity_frequency_hz": 1.0,
            "scalar_physical_unit": station.scalar_physical_unit,
            "response_removed": False,
            "resampled": False,
            "orientation_applied": False,
            "causal": True,
            "lookahead_samples": 0,
        },
        "continuous": {
            "raw_counts": continuous_counts.tolist(),
            "scalar_values": continuous_scalar.tolist(),
            "output": continuous_output.tolist(),
            "first_final_state": first_state.tolist(),
            "second_final_state": second_state.tolist(),
            "first_valid_sample_index_in_second_window": WARMUP_SAMPLES
            - WINDOW_SAMPLES,
        },
        "after_gap": {
            "raw_counts": reset_counts.tolist(),
            "scalar_values": reset_scalar.tolist(),
            "output_from_zero_state": reset_output.tolist(),
            "final_state": reset_state.tolist(),
            "valid_sample_index": None,
        },
    }


def build_reference() -> dict[str, object]:
    """Build the complete dual-unit fixture payload."""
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
    return {
        "schema": "eew.scipy-typed-native-passband-contract/1",
        "reference": {
            "implementation": (
                "numpy-int32-to-typed-float64-division+scipy.signal.butter+sosfilt"
            ),
            "numpy_version": np.__version__,
            "scipy_version": scipy.__version__,
            "generator": "generate_end_to_end_reference.py/1",
            "input_definition": (
                "two-station-project-authored-int32-mixed-band-impulse-step/1"
            ),
            "initial_state": "zeros_after_first_observation_or_visible-reset",
            "section_order": ["highpass", "lowpass"],
        },
        "configuration": {
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "high_pass_hz": HIGH_PASS_HZ,
            "low_pass_hz": LOW_PASS_HZ,
            "order_per_section": 2,
            "warmup_samples": WARMUP_SAMPLES,
            "window_samples": WINDOW_SAMPLES,
            "contiguous_windows": CONTIGUOUS_WINDOWS,
            "skipped_windows_before_reset_segment": (
                SKIPPED_WINDOWS_BEFORE_RESET_SEGMENT
            ),
        },
        "sos": sections.tolist(),
        "stations": [station_reference(station, sections) for station in STATIONS],
        "unit_contract": {
            "GSC_like": "M/S**2_to_COUNTS_acceleration",
            "PASC_like": "M/S_to_COUNTS_velocity",
            "implicit_integration_or_differentiation": False,
            "cross_unit_amplitude_pooling": False,
            "shared_cross_unit_state": False,
        },
        "claim_boundary": {
            "natural_waveform_suitability": False,
            "acceleration_velocity_equivalence": False,
            "cross_unit_amplitude_comparison": False,
            "response_removal": False,
            "detector_accuracy": False,
            "phase_pick_accuracy": False,
            "latency": False,
            "warning_capability": False,
        },
    }


def serialized_reference() -> bytes:
    """Return canonical pretty JSON with one trailing newline."""
    return (json.dumps(build_reference(), indent=2) + "\n").encode("utf-8")


def main() -> None:
    """Generate the fixture or verify byte identity."""
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--check",
        action="store_true",
        help="fail unless end_to_end_reference.json is byte-identical",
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
