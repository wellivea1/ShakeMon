"""Command-line entry point for regenerating the deterministic scenario."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from .canonical import canonical_json
from .scenario import build_scenario
from .viewer import render_viewer_html


def main(argv: list[str] | None = None) -> int:
    """Write the scenario vector, or print only its canonical hash."""
    parser = argparse.ArgumentParser(
        prog="eew-reference-scenario",
        description="Regenerate the deterministic visualization scenario.",
    )
    parser.add_argument(
        "--output", type=Path, default=None, help="destination JSON file"
    )
    parser.add_argument(
        "--hash-only", action="store_true", help="print the canonical hash only"
    )
    parser.add_argument(
        "--viewer", type=Path, default=None,
        help="also write the self-contained HTML viewer to this path",
    )
    arguments = parser.parse_args(argv)

    scenario = build_scenario()
    if arguments.hash_only:
        sys.stdout.write(f"{scenario.canonical_hash}\n")
        return 0

    described = scenario.describe()
    if arguments.viewer is not None:
        arguments.viewer.parent.mkdir(parents=True, exist_ok=True)
        arguments.viewer.write_text(
            render_viewer_html(described), encoding="utf-8"
        )

    text = canonical_json(described)
    if arguments.output is None:
        sys.stdout.write(text + "\n")
        return 0

    arguments.output.parent.mkdir(parents=True, exist_ok=True)
    arguments.output.write_text(text + "\n", encoding="utf-8")
    summary = {
        "scenario_id": scenario.body["scenario_id"],
        "canonical_sha256": scenario.canonical_hash,
        "bytes": len(text) + 1,
        "output": str(arguments.output),
    }
    sys.stdout.write(json.dumps(summary, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
