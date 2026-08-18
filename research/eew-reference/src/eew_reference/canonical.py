"""Deterministic serialization and hashing for reference artifacts.

Reference vectors are compared across languages and across machines, so their
byte representation must not depend on floating-point formatting incidentals.
Every float is rounded to a declared decimal precision before encoding, and
object keys are emitted in sorted order.
"""

from __future__ import annotations

import hashlib
import json
import math
from collections.abc import Mapping, Sequence
from typing import Any, Final

#: Decimal places retained when a float is canonicalized. Chosen so that
#: micro-degree geographic positions (~0.1 m) and microsecond times survive
#: intact while IEEE-754 arithmetic noise in the last bits does not.
CANONICAL_DECIMALS: Final[int] = 9


def canonical_float(value: float) -> float:
    """Round ``value`` to the canonical precision.

    Non-finite values are rejected: an unavailable quantity must be represented
    as an explicit absent value, never as ``NaN`` or an infinity that would
    silently propagate through a comparison.
    """
    if not math.isfinite(value):
        message = f"non-finite value cannot be canonicalized: {value!r}"
        raise ValueError(message)
    rounded = round(value, CANONICAL_DECIMALS)
    # Normalize the two zero representations so a sign bit cannot alter a hash.
    return 0.0 if rounded == 0.0 else rounded


def canonicalize(value: Any) -> Any:
    """Recursively canonicalize floats inside mappings and sequences."""
    if isinstance(value, bool) or value is None or isinstance(value, int | str):
        return value
    if isinstance(value, float):
        return canonical_float(value)
    if isinstance(value, Mapping):
        return {str(key): canonicalize(item) for key, item in sorted(value.items())}
    if isinstance(value, Sequence):
        return [canonicalize(item) for item in value]
    message = f"unsupported type for canonical encoding: {type(value)!r}"
    raise TypeError(message)


def canonical_json(value: Any) -> str:
    """Encode ``value`` as canonical JSON text."""
    return json.dumps(
        canonicalize(value),
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
        allow_nan=False,
    )


def canonical_sha256(value: Any) -> str:
    """Return the lowercase SHA-256 of the canonical JSON encoding."""
    return hashlib.sha256(canonical_json(value).encode("utf-8")).hexdigest()
