"""Fresh EXP-0018 blinded review-aid identities."""

from __future__ import annotations

from typing import Final

SCHEMA_VERSION: Final = "eew.exp0018-qualified-count-domain-review-aid/1"
IDENTITY: Final = "eew-reference/exp0018-qualified-count-domain-review-aid/1"


def identity_fields() -> dict[str, str]:
    """Return the exact registered review-aid identity."""
    return {"artifact_schema_version": SCHEMA_VERSION, "review_aid_identity": IDENTITY}
