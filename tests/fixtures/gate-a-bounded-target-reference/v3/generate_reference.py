"""Regenerate the exact-frequency public EXP-0011 bounded-target fixture."""

from __future__ import annotations

from pathlib import Path

from eew_reference.gate_a_target_reference_audit import serialized_audit


def main() -> None:
    output = Path(__file__).with_name("reference.json")
    output.write_bytes(serialized_audit())


if __name__ == "__main__":
    main()
