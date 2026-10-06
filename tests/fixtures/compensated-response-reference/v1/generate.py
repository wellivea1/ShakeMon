"""Independent augmented QR/SVD reference for existing authored root fixtures."""

import json
import sys
from pathlib import Path

import numpy as np
from scipy import linalg

ROOT = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(ROOT / "research/eew-reference/src"))
from eew_reference import gate_a_contract_audit as audit  # noqa: E402

audit._require_versions()
prior = json.loads(
    (ROOT / "tests/fixtures/gate-a-contract-audit/v1/reference.json").read_bytes()
)
target = audit._target_sections()
frequency = np.linspace(audit.HIGH_PASS_HZ, audit.LOW_PASS_HZ, audit.DESIGN_POINTS)
omega = 2 * np.pi * frequency / audit.SAMPLE_RATE_HZ
rows = []
for family in audit.FAMILIES:
    selected = next(row for row in prior["families"] if row["family"] == family.identity)
    count = selected["selected_tap_count"]
    exponent = selected["selected_ridge_exponent"]
    actual, desired = audit._response_context(
        family, frequency, audit._build_base_sections(family, target), target
    )
    desired *= np.exp(-1j * omega * audit.TARGET_DELAY_SAMPLES)
    matrix = actual[:, None] * np.exp(-1j * np.outer(omega, np.arange(count)))
    real = np.concatenate((matrix.real, matrix.imag)) / np.sqrt(2 * len(frequency))
    rhs = np.concatenate((desired.real, desired.imag)) / np.sqrt(2 * len(frequency))
    alpha = 2.0**-exponent * np.max(np.sum(real * real, axis=0))
    augmented = np.concatenate((real, np.sqrt(alpha) * np.eye(count)))
    augmented_rhs = np.concatenate((rhs, np.zeros(count)))
    qr = linalg.lstsq(augmented, augmented_rhs, lapack_driver="gelsy")[0]
    svd = linalg.lstsq(augmented, augmented_rhs, lapack_driver="gelsd")[0]
    disagreement = float(np.max(np.abs(qr - svd)))
    assert disagreement <= 1e-8
    rows.append(
        {
            "family": family.identity,
            "selected_tap_count": count,
            "selected_ridge_exponent": exponent,
            "qr_svd_maximum_difference": disagreement,
            "qr_coefficients": qr.tolist(),
        }
    )
result = {
    "schema_version": "eew.compensated-response-reference/1",
    "reference": "SciPy 1.18.0 augmented ridge least squares gelsy/gelsd",
    "absolute_coefficient_tolerance": 1e-8,
    "scope": "Existing authored metadata only; prior candidate registry and selection unchanged.",
    "families": rows,
}
print(json.dumps(result, indent=2, allow_nan=False))
