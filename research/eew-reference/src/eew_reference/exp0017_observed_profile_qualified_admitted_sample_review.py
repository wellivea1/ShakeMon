"""Fresh EXP-0017 blinded review-aid identities."""

from __future__ import annotations

from typing import Final

SCHEMA_VERSION: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-review-aid/1"
)
IDENTITY: Final = (
    "eew-reference/exp0017-observed-profile-qualified-admitted-sample-review-aid/1"
)


def identity_fields() -> dict[str, str]:
    """Return the exact fresh review-aid identity fields."""
    return {"artifact_schema_version": SCHEMA_VERSION, "review_aid_identity": IDENTITY}
