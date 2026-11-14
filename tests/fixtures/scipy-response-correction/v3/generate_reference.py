#!/usr/bin/env python3
"""Check the authored degree-five initializer with the existing pinned reference.

No provider roots or coefficients are included. The v2 target, candidate order,
guards, waveform, streaming and transient conventions are reused unchanged.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import sys
from pathlib import Path

# Pin only this offline generator's BLAS worker count for byte regeneration.
os.environ["OPENBLAS_NUM_THREADS"] = "2"
os.environ["OMP_NUM_THREADS"] = "2"

import numpy as np
from scipy import linalg, signal

REFERENCE_PATH = Path(__file__).with_name("reference.json")
PARENT = Path(__file__).parent.parent / "v2" / "generate_reference.py"


def build_reference() -> dict:
    """Compose the explicit averager initializer and independent QR/SVD checks."""
    spec = importlib.util.spec_from_file_location("bounded_response_v2", PARENT)
    assert spec is not None and spec.loader is not None
    ref = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = ref
    spec.loader.exec_module(ref)
    ref.require_versions()
    ref.SENSOR_ZEROS = (0j, 0j, -8 + 0j, -12 + 0j, -30 - 40j, -30 + 40j)
    ref.SENSOR_POLES = (
        -0.1 - 0.1j,
        -0.1 + 0.1j,
        -5 + 0j,
        -10 - 20j,
        -10 + 20j,
        -30 + 0j,
        -50 + 0j,
        -70 - 90j,
        -70 + 90j,
        -110 + 0j,
        -150 + 0j,
    )

    def base_sections(target: np.ndarray) -> np.ndarray:
        _, high_poles, _ = signal.butter(4, 0.5, btype="highpass", fs=100, output="zpk")
        _, low_poles, _ = signal.butter(4, 20, btype="lowpass", fs=100, output="zpk")
        numerator = ref.bilinear_roots(list(ref.SENSOR_POLES)) + [1.0, 1.0]
        denominator = (
            list(high_poles)
            + list(low_poles)
            + ref.bilinear_roots([z for z in ref.SENSOR_ZEROS if z != 0])
            + [0.0]
        )
        # keep_odd preserves the averager's real pole at zero; no advance.
        base = signal.zpk2sos(numerator, denominator, 1.0, pairing="keep_odd")
        omega = np.asarray([2 * np.pi / 100])
        base[0, :3] *= abs(signal.sosfreqz(target, worN=omega)[1][0]) / abs(
            signal.sosfreqz(base, worN=omega)[1][0]
        )
        return base

    ref.build_base_sections = base_sections
    target = ref.target_sections()
    base = base_sections(target)
    frequencies = np.linspace(0.5, 20, ref.DESIGN_POINTS)
    omega = 2 * np.pi * frequencies / 100
    actual, wanted = ref.response_context(frequencies, base, target)
    wanted *= np.exp(-1j * omega * 7)
    matrix = actual[:, None] * np.exp(-1j * np.outer(omega, np.arange(ref.MAX_TAPS)))
    divisor = np.sqrt(2 * ref.DESIGN_POINTS)
    design = np.concatenate((matrix.real / divisor, matrix.imag / divisor))
    target_vector = np.concatenate((wanted.real / divisor, wanted.imag / divisor))
    normal_solver = ref.solve_candidate

    def solve_candidate(
        gram: np.ndarray, vector: np.ndarray, count: int, ridge: float
    ) -> np.ndarray:
        del vector
        scale = np.max(np.diag(gram[:count, :count]))
        regularized = gram[:count, :count] + np.eye(count) * ridge * scale
        lower = np.linalg.cholesky(regularized)
        if np.min(np.diag(lower) ** 2) < scale * 2.0**-40:
            raise np.linalg.LinAlgError("relative pivot below the existing bound")
        augmented = np.concatenate(
            (design[:, :count], np.eye(count) * np.sqrt(ridge * scale))
        )
        rhs = np.r_[target_vector, np.zeros(count)]
        return linalg.lstsq(augmented, rhs, lapack_driver="gelsy")[0]

    # The oracle uses augmented QR, avoiding the condition-number squaring of
    # a second normal-equation solve. Production keeps compensated Cholesky;
    # tolerances and the first-passing candidate registry are unchanged.
    ref.solve_candidate = solve_candidate
    result = ref.build_reference()
    result["schema"] = "eew.scipy-bounded-full-response-reference/3"
    result["reference"]["generator"] = "generate_reference.py/3"
    result["reference"]["implementation"] += "+scipy.linalg.lstsq(gelsy+gelsd)"
    result["reference"]["evidence_class"] = (
        "project_authored_synthetic_component_reference"
    )
    result["initializer"] = (
        "target/Tustin(sensor)*(1+z^-1)/2; exact Nyquist cancellation, explicit pole at zero"
    )
    count = result["selection"]["tap_count"]
    gram, vector = ref.build_normal_system(base, target)
    scale = np.max(np.diag(gram[:count, :count]))
    ridge = result["selection"]["ridge"]
    augmented = np.concatenate(
        (design[:, :count], np.eye(count) * np.sqrt(ridge * scale))
    )
    rhs = np.r_[target_vector, np.zeros(count)]
    qr = np.asarray(result["selection"]["residual_fir_taps"])
    svd = linalg.lstsq(augmented, rhs, lapack_driver="gelsd")[0]
    normal = normal_solver(gram, vector, count, ridge)
    result["independent_solver_check"] = {
        "absolute_coefficient_tolerance": 1e-8,
        "augmented_qr_coefficients": qr.tolist(),
        "augmented_svd_coefficients": svd.tolist(),
        "normal_qr_maximum_absolute_delta": float(np.max(abs(normal - qr))),
        "qr_svd_maximum_absolute_delta": float(np.max(abs(qr - svd))),
    }
    assert np.max(abs(normal - qr)) <= 1e-8
    assert np.max(abs(qr - svd)) <= 1e-8
    return result


def main() -> None:
    """Regenerate only this new fixture, or check its exact committed bytes."""
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    arguments = parser.parse_args()
    generated = (
        json.dumps(build_reference(), indent=2, allow_nan=False) + "\n"
    ).encode()
    if arguments.check:
        if not REFERENCE_PATH.is_file() or REFERENCE_PATH.read_bytes() != generated:
            raise SystemExit("degree-five reference is stale")
    else:
        REFERENCE_PATH.write_bytes(generated)


if __name__ == "__main__":
    main()
