"""Exercise the consumed-input reference's corruption and reset detection."""

import copy
import json
import struct
from pathlib import Path
from typing import Any

import numpy as np
import pytest
from scipy.signal import lfilter  # type: ignore[import-untyped]

from eew_reference.station_motion import check_station_mmi, compare_consumed_frames


def captured() -> tuple[dict[str, Any], dict[str, Any]]:
    """Build authored publication windows from the frozen independent input."""
    path = (
        Path(__file__).resolve().parents[3]
        / "crates/eew-core/tests/fixtures/station-motion-conversion-reference.json"
    )
    frozen = json.loads(path.read_text(encoding="utf-8"))
    vectors = np.array(
        [
            [struct.unpack(">d", bytes.fromhex(bits))[0] for bits in row]
            for row in frozen["input_vector_bits"]
        ]
    )
    kernel = np.array(
        [
            struct.unpack(">d", bytes.fromhex(bits))[0]
            for bits in frozen["kernels"]["integrate"]["coefficient_bits"]
        ]
    )
    filtered = lfilter(kernel, [1.0], vectors, axis=0)
    frames = []
    products = []
    for start in range(0, len(vectors), 50):
        end = start + 50
        frames.append(
            {
                "group": {"station": "authored"},
                "vectors": frozen["input_vector_bits"][start:end],
                "valid_from": 0,
                "amplitude_excluded": False,
                "unit": "M/S**2",
                "rate": 50,
                "upstream_reset": 0,
                "grid_start": start * 20_000_000,
                "grid_end": end * 20_000_000,
                "input_basis": [],
                "core_delay_ns": 0,
                "instrument_delay_ns": None,
                "input_grid_phase": 0,
                "output_grid_phase": 0,
                "timing_basis": "authored",
                "timing_quantum_ns": 1,
            }
        )
        product: dict[str, Any] = {}
        for name, values, first in [
            ("pga", vectors[start:end], start),
            ("pgv", filtered[max(start, 512) : end], max(start, 512)),
        ]:
            is_converted = name == "pgv"
            peaks = None
            if len(values):
                peaks = {
                    "z_up": float(np.max(abs(values[:, 0]))),
                    "north": float(np.max(abs(values[:, 1]))),
                    "east": float(np.max(abs(values[:, 2]))),
                    "horizontal_vector": float(
                        np.max(np.hypot(values[:, 1], values[:, 2]))
                    ),
                    "three_component_vector": float(
                        np.max(
                            np.hypot(values[:, 0], np.hypot(values[:, 1], values[:, 2]))
                        )
                    ),
                }
            product[name] = {
                "peaks": peaks,
                "unavailable_reason": None if len(values) else "conversion_warmup",
                "valid_grid_start_utc": first * 20_000_000 if len(values) else None,
                "valid_grid_end_exclusive_utc": end * 20_000_000
                if len(values)
                else None,
                "valid_sample_count": len(values),
                "conversion_delay_nanos": 5_120_000_000 if is_converted else 0,
                "coefficient_bits_sha256": (
                    frozen["kernels"]["integrate"]["coefficient_bits_le_sha256"]
                    if is_converted
                    else None
                ),
                "sigma_ln": None,
            }
        products.append(product)
    return {"context": "authored", "frames": frames, "products": products}, frozen


def test_reference_accepts_frozen_continuous_windows_and_rejects_wrong_peak() -> None:
    """Reject a corrupted published value after accepting independent windows."""
    value, frozen = captured()
    result = compare_consumed_frames(value, frozen)
    assert result["available"] == {"pga": 24, "pgv": 14}
    assert result["scalar_peaks_checked"] == 190
    value["products"][-1]["pgv"]["peaks"]["z_up"] += 0.01
    with pytest.raises(ValueError, match="numerical bound"):
        compare_consumed_frames(value, frozen)


def test_reference_rejects_bridging_gap_and_fabricated_uncertainty() -> None:
    """Do not accept continued values through changed input or fake precision."""
    value, frozen = captured()
    bad = copy.deepcopy(value)
    bad["frames"][-1]["grid_start"] += 2_000
    with pytest.raises(ValueError):
        compare_consumed_frames(bad, frozen)
    value["products"][-1]["pga"]["sigma_ln"] = 0.0
    with pytest.raises(ValueError, match="unknown uncertainty"):
        compare_consumed_frames(value, frozen)


def mmi_capture() -> dict[str, Any]:
    return {
        "context": "authored_mmi",
        "products": [
            {
                "envelope": {
                    "payload_schema_version": "eew.product.station-mmi/1",
                    "payload": {
                        "scale": "MMI",
                        "processing_status": "causal_finite_window_development",
                        "input_motion": {
                            "clipped": None,
                            "pga": {
                                "peaks": {
                                    "north": 0.05,
                                    "east": 0.1,
                                    "horizontal_vector": 0.1118,
                                }
                            },
                            "pgv": {"peaks": None},
                        },
                        "pga": {
                            "input_horizontal_amplitude_si": 0.1,
                            "total_sigma_mmi": None,
                            "unavailable_reason": None,
                            "estimate": {
                                "value": 3.33,
                                "sigma": 0.66,
                                "clipped": False,
                                "basis": "pga",
                            },
                        },
                        "pgv": {
                            "input_horizontal_amplitude_si": None,
                            "total_sigma_mmi": None,
                            "unavailable_reason": "conversion_warmup",
                            "estimate": None,
                        },
                    },
                }
            }
        ],
    }


def test_mmi_reference_rejects_wrong_si_conversion_and_vector_substitution() -> None:
    value = mmi_capture()
    assert check_station_mmi(value)["conversions_checked"] == 1
    value["products"][0]["envelope"]["payload"]["pga"]["estimate"]["value"] = 1.0
    with pytest.raises(ValueError, match="SI scaling"):
        check_station_mmi(value)
    value = mmi_capture()
    value["products"][0]["envelope"]["payload"]["pga"][
        "input_horizontal_amplitude_si"
    ] = 0.1118
    with pytest.raises(ValueError, match="horizontal input"):
        check_station_mmi(value)


def test_mmi_reference_keeps_unknown_total_and_refuses_clipped_intensity() -> None:
    value = mmi_capture()
    value["products"][0]["envelope"]["payload"]["pga"]["total_sigma_mmi"] = 0.66
    with pytest.raises(ValueError, match="unknown total"):
        check_station_mmi(value)
    value = mmi_capture()
    value["products"][0]["envelope"]["payload"]["input_motion"]["clipped"] = True
    with pytest.raises(ValueError, match="unsupported conversion"):
        check_station_mmi(value)
