#!/usr/bin/env python3
"""Generate or verify the project-authored ADR-0050 contract audit."""

from __future__ import annotations

import argparse
from pathlib import Path

from eew_reference.gate_a_contract_audit import serialized_audit

REFERENCE_PATH = Path(__file__).with_name("reference.json")


def main() -> None:
    """Write or verify the deterministic public fixture."""
    parser = argparse.ArgumentParser()
    parser.add_argument("--check", action="store_true")
    arguments = parser.parse_args()
    generated = serialized_audit()
    if arguments.check:
        if not REFERENCE_PATH.is_file() or REFERENCE_PATH.read_bytes() != generated:
            raise SystemExit(f"{REFERENCE_PATH} is stale; regenerate without --check")
        return
    REFERENCE_PATH.write_bytes(generated)


if __name__ == "__main__":
    main()
