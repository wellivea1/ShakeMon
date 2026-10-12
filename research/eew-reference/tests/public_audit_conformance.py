"""Conformance for the four frozen public synthetic audit artifacts only."""

from __future__ import annotations

import hashlib
import json
import math
import re
from pathlib import Path

from eew_reference.canonical import canonical_sha256

LOCAL_VALUE_DIGESTS = {
    "physical_signal_sha256",
    "raw_signal_sha256",
    "production_output_sha256",
    "rust_bound_production_output_sha256",
    "bounded_target_reference_sha256",
    "correction_output_sha256",
    "resampled_output_sha256",
    "deterministic_summary_sha256",
}


def assert_audit_conformance(
    encoded: bytes, fixture: Path, frozen_sha256: str, hash_domain: bytes
) -> None:
    """Keep frozen bytes fixed, same-runtime hashes exact and numeric gates intact."""
    frozen = fixture.read_bytes()
    assert hashlib.sha256(frozen).hexdigest() == frozen_sha256
    if encoded == frozen:
        return
    actual = json.loads(encoded)
    expected = json.loads(frozen)
    summary = actual["deterministic_summary_sha256"]
    unhashed = dict(actual, deterministic_summary_sha256="0" * 64)
    assert (
        summary
        == hashlib.sha256(
            hash_domain + canonical_sha256(unhashed).encode("ascii")
        ).hexdigest()
    )
    _compare(actual, expected, ())


def _compare(
    actual: object,
    expected: object,
    path: tuple[str, ...],
    vector_allowance: float | None = None,
) -> None:
    assert type(actual) is type(expected), path
    if isinstance(expected, dict):
        assert isinstance(actual, dict)
        assert actual.keys() == expected.keys(), path
        for key in expected:
            _compare(actual[key], expected[key], (*path, key), vector_allowance)
    elif isinstance(expected, list):
        assert isinstance(actual, list)
        assert len(actual) == len(expected), path
        if path[-1] in {"correction_output", "resampled_output"}:
            # Rust uses the maximum of the whole retained reference vector,
            # not each sample's amplitude, for these registered boundaries.
            scale = max(1.0, max(abs(value) for value in expected))
            factor = 5.0e-8 if path[-1] == "correction_output" else 5.0e-11
            vector_allowance = factor * scale
        elif path[-1] == "canonical_zne_output":
            scale = max(1.0, max(abs(value) for row in expected for value in row))
            vector_allowance = 5.0e-11 * scale
        for index, (a, b) in enumerate(zip(actual, expected, strict=True)):
            _compare(a, b, (*path, str(index)), vector_allowance)
    elif path[-1] in LOCAL_VALUE_DIGESTS and "source_contracts" not in path:
        assert isinstance(actual, str)
        # These describe the actual platform-local calculated bits. The frozen
        # source identity and registration hashes still compare exactly.
        assert re.fullmatch(r"[0-9a-f]{64}", actual), path
    elif (
        isinstance(expected, float)
        and path[0]
        not in {
            "configuration",
            "processing_contract",
            "source_contracts",
        }
        and not any(
            key in path
            for key in {
                "limits",
                "criteria",
                "thresholds",
                "analog_poles",
                "analog_zeros",
            }
        )
    ):
        assert isinstance(actual, float)
        assert math.isfinite(actual) and math.isfinite(expected), path
        if path[-1] == "maximum_absolute_reconstruction_delta":
            assert actual <= 2.0e-13, path
            return
        if path[-1] in {
            "correction_maximum_absolute_delta_from_one_shot",
            "resampling_maximum_absolute_delta_from_one_shot",
        }:
            assert actual <= 5.0e-14, path
            return
        if vector_allowance is not None:
            allowance = vector_allowance
        elif "base_sos" in path or "residual_fir_taps" in path:
            # Existing Rust cross-language residual-coefficient boundary.
            allowance = 1.0e-8
        elif "direction_cosine_rows_zne" in path:
            allowance = 2.0e-15
        elif "inverse_zne_from_sensor_rows" in path:
            allowance = 5.0e-15
        else:
            # Existing self-contained fixture convention in VALIDATION.md;
            # registered pass/fail
            # limits and all categorical/configuration fields remain exact.
            allowance = 5.0e-9 + 5.0e-12 * abs(expected)
        assert abs(actual - expected) <= allowance, (path, actual, expected)
    else:
        assert actual == expected, (path, actual, expected)
