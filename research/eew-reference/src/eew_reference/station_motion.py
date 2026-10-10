"""Offline references for the fixed development motion conversion at 50 Hz.

This is a numerical design/reference, not broadband ground-motion qualification.
The integration continuation below 0.5 Hz is explicit and has zero DC response.
No accumulated integration constant or assumed prehistory is used.
"""

import hashlib
import json
import struct
from typing import Any

import numpy as np
from numpy.typing import NDArray
from scipy.signal import lfilter  # type: ignore[import-untyped]

from .intensity import mmi_from_pga, mmi_from_pgv


def coefficients(integrate: bool) -> NDArray[np.float64]:
    """Return the entire causal, odd antisymmetric FIR, including its delay."""
    taps = 513 if integrate else 33
    half = (taps - 1) // 2
    offsets = np.arange(1, half + 1)
    if integrate:
        frequencies = np.linspace(0.0, 25.0, 16385)
        target = np.zeros_like(frequencies)
        band = (frequencies >= 0.5) & (frequencies <= 20.0)
        target[band] = 1.0 / (2.0 * np.pi * frequencies[band])
        edge = 0.5
        boundary = np.array(
            [
                [edge**3, edge**4, edge**5],
                [3 * edge**2, 4 * edge**3, 5 * edge**4],
                [6 * edge, 12 * edge**2, 20 * edge**3],
            ]
        )
        low_polynomial = np.linalg.solve(
            boundary,
            np.array(
                [
                    1 / (2 * np.pi * edge),
                    -1 / (2 * np.pi * edge**2),
                    2 / (2 * np.pi * edge**3),
                ]
            ),
        )
        low = frequencies < edge
        target[low] = sum(
            low_polynomial[i] * frequencies[low] ** (i + 3) for i in range(3)
        )
        high = frequencies > 20.0
        x = (frequencies[high] - 20.0) / 5.0
        target[high] = (1 - 10 * x**3 + 15 * x**4 - 6 * x**5) / (
            2 * np.pi * frequencies[high]
        )
        basis = 2 * np.sin((2 * np.pi * frequencies / 50.0)[:, None] * offsets)
        half_coefficients = np.linalg.lstsq(basis, target, rcond=None)[0]
        # H = -j/omega, delayed by half samples.
        half_coefficients = -half_coefficients
    else:
        frequencies = np.linspace(0.5, 20.0, 4097)
        target = 2 * np.pi * frequencies
        basis = 2 * np.sin((2 * np.pi * frequencies / 50.0)[:, None] * offsets)
        half_coefficients = np.linalg.lstsq(
            basis / target[:, None], np.ones_like(target), rcond=None
        )[0]
    result = np.zeros(taps, dtype=np.float64)
    result[half - offsets] = half_coefficients
    result[half + offsets] = -half_coefficients
    return result


def bit_strings(values: NDArray[np.float64]) -> list[str]:
    """Exact binary64 fixture identities without decimal JSON round trips."""
    return [struct.pack(">d", float(value)).hex() for value in values.flat]


def reference() -> dict[str, Any]:
    """Return a frozen lfilter reference and declared-band frequency checks."""
    samples = np.arange(1200, dtype=np.float64)
    values = np.column_stack(
        [
            sum(
                amplitude * np.sin(2 * np.pi * frequency * samples / 50.0 + phase)
                for frequency, amplitude in [(0.5, 0.7), (2.5, 0.2), (19.0, 0.03)]
            )
            for phase in [0.0, 0.7, 1.3]
        ]
    )
    positions = [32, 33, 100, 511, 512, 513, 700, 1199]
    kernels: dict[str, Any] = {}
    for name, integrate in [("differentiate", False), ("integrate", True)]:
        kernel = coefficients(integrate)
        transformed = lfilter(kernel, [1.0], values, axis=0)
        frequencies = np.linspace(0.5, 20.0, 4097)
        response = (
            np.exp(-2j * np.pi * frequencies[:, None] * np.arange(len(kernel)) / 50)
            @ kernel
        )
        desired = (
            1 / (2 * np.pi * frequencies) if integrate else 2 * np.pi * frequencies
        )
        kernels[name] = {
            "coefficient_bits": bit_strings(kernel),
            "coefficient_bits_le_sha256": hashlib.sha256(
                kernel.astype("<f8").tobytes()
            ).hexdigest(),
            "delay_samples": (len(kernel) - 1) // 2,
            "valid_history_samples": len(kernel),
            "maximum_relative_amplitude_error_4097_band_points": float(
                np.max(np.abs(np.abs(response) / desired - 1))
            ),
            "sample_positions": positions,
            "expected_vector_bits": [
                bit_strings(transformed[index]) for index in positions
            ],
        }
    return {
        "reference": (
            "NumPy least-squares design; SciPy lfilter, float64, "
            "one zero-state causal convolution"
        ),
        "rate_hz": 50,
        "declared_band_hz": [0.5, 20.0],
        "claim_limit": (
            "engineering transfer/convolution only; no calibrated "
            "uncertainty, broadband peaks or latency qualification"
        ),
        "input_vector_bits": [bit_strings(row) for row in values],
        "kernels": kernels,
    }


def compare_consumed_frames(
    captured: dict[str, Any], frozen: dict[str, Any]
) -> dict[str, Any]:
    """Check actual publication against independent convolution of consumed input.

    Reset decisions use the input's masks, clocks, metadata and upstream reset
    facts, rather than trusting the observer's reset declaration. Only fixed
    coefficient bits are shared. No source/pick outcome enters this reference.
    """
    kernels = {
        name: np.array(
            [
                struct.unpack(">d", bytes.fromhex(bits))[0]
                for bits in data["coefficient_bits"]
            ]
        )
        for name, data in frozen["kernels"].items()
    }
    streams: dict[str, tuple[str, int, NDArray[np.float64]]] = {}
    checked = 0
    largest_error = 0.0
    available = {"pga": 0, "pgv": 0}
    frames = captured["frames"]
    products = captured["products"]
    if len(frames) != len(products):
        raise ValueError("one product per consumed frame is required")
    for frame, product in zip(frames, products, strict=True):
        group = json.dumps(frame["group"], sort_keys=True, separators=(",", ":"))
        if (
            frame["vectors"] is None
            or frame["valid_from"] is None
            or frame["amplitude_excluded"]
        ):
            streams.pop(group, None)
            for name in ["pga", "pgv"]:
                if product[name]["peaks"] is not None:
                    raise ValueError("unavailable input published a measurement")
            continue
        vectors = np.array(
            [
                [struct.unpack(">d", bytes.fromhex(bits))[0] for bits in row]
                for row in frame["vectors"]
            ],
            dtype=np.float64,
        )
        first = frame["valid_from"]
        values = vectors[first:]
        if frame["rate"] != 50 or frame["unit"] not in ["M/S", "M/S**2"]:
            raise ValueError("reference is scoped to declared physical 50 Hz inputs")
        identity = json.dumps(
            [
                frame["input_basis"],
                frame["unit"],
                frame["rate"],
                frame["core_delay_ns"],
                frame["instrument_delay_ns"],
                frame["input_grid_phase"],
                frame["output_grid_phase"],
                frame["timing_basis"],
                frame["timing_quantum_ns"],
            ],
            sort_keys=True,
        )
        old = streams.get(group)
        history = np.empty((0, 3), dtype=np.float64)
        if (
            old is not None
            and old[0] == identity
            and old[1] == frame["grid_start"]
            and first == 0
            and frame["upstream_reset"] == 0
        ):
            history = old[2]
        integrate = frame["unit"] == "M/S**2"
        operator = "integrate" if integrate else "differentiate"
        kernel = kernels[operator]
        combined = np.concatenate([history, values])
        filtered = lfilter(kernel, [1.0], combined, axis=0)
        warmup = max(0, len(kernel) - 1 - len(history))
        converted = filtered[len(history) + warmup :]
        streams[group] = (
            identity,
            frame["grid_end"],
            combined[-(len(kernel) - 1) :].copy(),
        )
        native_name, converted_name = ("pga", "pgv") if integrate else ("pgv", "pga")
        for name, series, offset, is_converted in [
            (native_name, values, first, False),
            (converted_name, converted, first + warmup, True),
        ]:
            published = product[name]
            if len(series) == 0:
                if (
                    published["peaks"] is not None
                    or published["unavailable_reason"] != "conversion_warmup"
                ):
                    raise ValueError("missing conversion history was concealed")
                continue
            peaks = {
                "z_up": float(np.max(np.abs(series[:, 0]))),
                "north": float(np.max(np.abs(series[:, 1]))),
                "east": float(np.max(np.abs(series[:, 2]))),
                "horizontal_vector": float(
                    np.max(np.hypot(series[:, 1], series[:, 2]))
                ),
                "three_component_vector": float(
                    np.max(np.hypot(series[:, 0], np.hypot(series[:, 1], series[:, 2])))
                ),
            }
            if published["peaks"] is None:
                raise ValueError("valid measurement was withheld")
            scale = float(np.max(np.abs(combined)))
            error_bound = (
                128
                * np.finfo(np.float64).eps
                * scale
                * (float(np.sum(np.abs(kernel))) if is_converted else 1)
            )
            for component, expected in peaks.items():
                error = abs(published["peaks"][component] - expected)
                largest_error = max(largest_error, error)
                if error > error_bound + 1e-11 * abs(expected):
                    raise ValueError(
                        f"{captured['context']} {name}/{component}: "
                        f"{error} exceeds numerical bound"
                    )
                checked += 1
            if (
                published["valid_grid_start_utc"]
                != frame["grid_start"] + offset * 20_000_000
            ):
                raise ValueError("measurement start grid differs")
            if published["valid_grid_end_exclusive_utc"] != frame[
                "grid_end"
            ] or published["valid_sample_count"] != len(series):
                raise ValueError("measurement window/denominator differs")
            expected_delay = (len(kernel) - 1) // 2 * 20_000_000 if is_converted else 0
            if (
                published["conversion_delay_nanos"] != expected_delay
                or published["sigma_ln"] is not None
            ):
                raise ValueError("conversion delay or unknown uncertainty differs")
            if (
                is_converted
                and published["coefficient_bits_sha256"]
                != frozen["kernels"][operator]["coefficient_bits_le_sha256"]
            ):
                raise ValueError("actual coefficient bit identity differs")
            available[name] += 1
    return {
        "context": captured["context"],
        "frames": len(frames),
        "scalar_peaks_checked": checked,
        "available": available,
        "maximum_absolute_difference": largest_error,
        "reference": (
            "SciPy lfilter of exact consumed binary64 vectors; "
            "masks/reset/times independently derived"
        ),
        "claim_limit": (
            "historical numerical conformance only; no calibrated "
            "uncertainty, broadband accuracy or measured latency"
        ),
    }


def check_station_mmi(captured: dict[str, Any]) -> dict[str, Any]:
    """Compare emitted finite-window conversions with the offline scalar owner."""
    checked = 0
    unavailable = 0
    maximum_error = 0.0
    for product in captured["products"]:
        envelope = product["envelope"]
        if envelope["payload_schema_version"] != "eew.product.station-mmi/1":
            continue
        value = envelope["payload"]
        motion = value["input_motion"]
        if (
            value["scale"] != "MMI"
            or value["processing_status"] != "causal_finite_window_development"
        ):
            raise ValueError("MMI scale or causal scope differs")
        for name, convert in [("pga", mmi_from_pga), ("pgv", mmi_from_pgv)]:
            input_measure = motion[name]
            output = value[name]
            peaks = input_measure["peaks"]
            amplitude = None if peaks is None else max(peaks["north"], peaks["east"])
            if (
                amplitude != output["input_horizontal_amplitude_si"]
                or output["total_sigma_mmi"] is not None
            ):
                raise ValueError(
                    "horizontal input or unknown total uncertainty differs"
                )
            estimate = output["estimate"]
            if amplitude is None or amplitude <= 0.0 or motion["clipped"] is True:
                if estimate is not None or not output["unavailable_reason"]:
                    raise ValueError("unsupported conversion became an intensity")
                unavailable += 1
                continue
            if estimate is None or output["unavailable_reason"] is not None:
                raise ValueError("positive eligible input lost its conversion")
            expected = convert(amplitude * 100.0)
            error = abs(expected.value - estimate["value"])
            if (
                error > 1e-12
                or estimate["clipped"] != expected.clipped
                or estimate["sigma"] != expected.sigma
                or estimate["basis"] != name
            ):
                raise ValueError(
                    "SI scaling, scalar relation or separate conversion scatter differs"
                )
            maximum_error = max(maximum_error, error)
            checked += 1
    if checked == 0:
        raise ValueError("no emitted positive MMI conversions checked")
    return {
        "context": captured["context"],
        "conversions_checked": checked,
        "unavailable_checked": unavailable,
        "maximum_absolute_difference": maximum_error,
        "claim_limit": (
            "development scalar arithmetic conformance only; no calibrated MMI, "
            "regional applicability, source fusion, JMA or latency claim"
        ),
    }
