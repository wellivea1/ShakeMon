"""Bounded offline reader for the exact physical development export generations."""

from __future__ import annotations

import copy
import hashlib
import json
import math
import re
from collections.abc import Iterator
from pathlib import Path
from typing import Any, NoReturn, cast

MAX_BYTES = 128 * 1_048_576
MAX_FRAMES = 16_384
MAX_BASES = MAX_FRAMES * 3
SCHEMAS = {
    f"eew.physical-detector-input-development-production/{generation}"
    for generation in (1, 2, 3, 4, 5, 6)
}
COMPACT_SCHEMA = "eew.physical-detector-input-development-production/3"
COMPACT_SCHEMAS = {
    COMPACT_SCHEMA,
    "eew.physical-detector-input-development-production/4",
    "eew.physical-detector-input-development-production/5",
    "eew.physical-detector-input-development-production/6",
}


class PhysicalDevelopmentError(ValueError):
    """An unsupported, incomplete or inconsistent development artifact."""


def _object(value: object, name: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise PhysicalDevelopmentError(f"{name} must be an object")
    return cast(dict[str, Any], value)


def _array(value: object, name: str) -> list[Any]:
    if not isinstance(value, list):
        raise PhysicalDevelopmentError(f"{name} must be an array")
    return value


def _hash(value: object) -> str:
    if not isinstance(value, str) or re.fullmatch(r"[0-9a-f]{64}", value) is None:
        raise PhysicalDevelopmentError("a canonical SHA-256 reference is required")
    return value


def _finite_float(value: str) -> float:
    result = float(value)
    if not math.isfinite(result):
        raise PhysicalDevelopmentError("nonfinite JSON number")
    return result


def _reject_constant(value: str) -> NoReturn:
    raise PhysicalDevelopmentError(f"nonfinite JSON constant {value}")


def load(path: Path, expected_sha256: str) -> dict[str, Any]:
    """Read only the caller's pinned artifact; never acquire or write data."""
    expected = _hash(expected_sha256)
    with path.open("rb") as stream:
        data = stream.read(MAX_BYTES + 1)
    if len(data) > MAX_BYTES:
        raise PhysicalDevelopmentError("physical artifact exceeds byte bound")
    if hashlib.sha256(data).hexdigest() != expected:
        raise PhysicalDevelopmentError("physical artifact hash disagrees")
    result = _object(
        json.loads(
            data.decode("utf-8"),
            parse_float=_finite_float,
            parse_constant=_reject_constant,
        ),
        "physical artifact",
    )
    _validate(result)
    return result


def _validate(document: dict[str, Any]) -> None:
    schema = document.get("schema_version")
    if not isinstance(schema, str) or schema not in SCHEMAS:
        raise PhysicalDevelopmentError("unsupported physical export generation")
    if len(_array(document.get("frames"), "frames")) > MAX_FRAMES:
        raise PhysicalDevelopmentError("physical frame count exceeds bound")
    if document["schema_version"] in COMPACT_SCHEMAS:
        for name in ("corrected_bases", "resampled_bases"):
            if len(_object(document.get(name), name)) > MAX_BASES:
                raise PhysicalDevelopmentError("physical basis count exceeds bound")


def _basis(cache: dict[str, Any], reference: object) -> dict[str, Any]:
    key = _hash(reference)
    if key not in cache:
        raise PhysicalDevelopmentError("physical basis reference is absent")
    return copy.deepcopy(_object(cache[key], "shared basis"))


def expanded_frames(document: dict[str, Any]) -> Iterator[dict[str, Any]]:
    """Yield the /1-/2 frame structure, retaining exact data and unavailable states.

    The pinned whole-file hash protects cache contents. Basis keys are stage
    domain hashes made by Rust; this reader resolves them without reformatting
    floating-point JSON to invent a different cross-language content identity.
    """
    _validate(document)
    compact = document["schema_version"] in COMPACT_SCHEMAS
    corrected = _object(document.get("corrected_bases", {}), "corrected bases")
    resampled = _object(document.get("resampled_bases", {}), "resampled bases")

    def resampled_basis(reference: object) -> dict[str, Any]:
        basis = _basis(resampled, reference)
        basis["input_basis"] = _basis(
            corrected, basis.pop("input_basis_reference_sha256", None)
        )
        return basis

    for value in _array(document["frames"], "frames"):
        frame = copy.deepcopy(_object(value, "frame"))
        if not compact:
            yield frame
            continue
        processing = _object(frame.get("processing"), "processing")
        coherence = _object(processing.get("component_coherence"), "coherence")
        orientation = _object(coherence.get("orientation_window"), "orientation")
        sampling = _object(orientation.get("resampling_window"), "resampling")
        correction = _object(sampling.get("correction_window"), "correction")
        health = _object(correction.get("health_assessed_window"), "health")
        frame["component_window"] = copy.deepcopy(
            _object(health.get("component_window"), "component window")
        )
        frame["response_correction"] = copy.deepcopy(correction)
        frame["resampling"] = copy.deepcopy(sampling)
        frame["orientation"] = copy.deepcopy(orientation)
        for name, owner in (
            ("corrected_channels", correction),
            ("resampled_channels", sampling),
        ):
            summaries = _array(owner.get("channels"), "stage channel summaries")
            for item in _array(frame.get(name), name):
                channel = _object(item, "channel")
                source = channel.pop("canonical_source", None)
                matches = [
                    row
                    for row in summaries
                    if _object(row, "channel summary").get("canonical_source") == source
                ]
                if not isinstance(source, str) or len(matches) != 1:
                    raise PhysicalDevelopmentError(
                        "physical channel owner is ambiguous"
                    )
                channel["summary"] = copy.deepcopy(matches[0])
                if channel.get("samples") is not None:
                    samples = _object(channel["samples"], "samples")
                    reference = samples.pop("basis_reference_sha256", None)
                    samples["basis"] = (
                        _basis(corrected, reference)
                        if name == "corrected_channels"
                        else resampled_basis(reference)
                    )
        if frame.get("canonical") is not None:
            canonical = _object(frame["canonical"], "canonical")
            basis = _object(canonical.get("basis"), "canonical basis")
            for value in _array(basis.get("inputs"), "canonical inputs"):
                row = _object(value, "canonical input")
                row["resampling_basis"] = resampled_basis(
                    row.pop("resampling_basis_reference_sha256", None)
                )
        yield frame
