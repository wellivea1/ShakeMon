"""Fresh EXP-0017 diagnostic artifact identities.

The numerical evaluator owns generation so reference values are frozen before
candidate values are opened. This module deliberately contains identity and
claim-boundary helpers only; it never opens private waveform payloads.
"""

from __future__ import annotations

from typing import Final

SCHEMA_VERSION: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-diagnostic/1"
)
IDENTITY: Final = (
    "eew-reference/exp0017-observed-profile-qualified-admitted-sample-diagnostic/1"
)


def identity_fields() -> dict[str, str]:
    """Return the exact fresh diagnostic identity fields."""
    return {
        "diagnostic_schema_version": SCHEMA_VERSION,
        "diagnostic_identity": IDENTITY,
    }
