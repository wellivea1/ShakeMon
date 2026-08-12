"""Regenerate the non-canonical consolidated planning document deterministically."""

from __future__ import annotations

from pathlib import Path

INCLUDED_FILES: tuple[tuple[str, str], ...] = (
    ("README.md", "docs/README.md"),
    ("AGENTS.md", "AGENTS.md"),
    ("GOAL_PROMPT.md", "GOAL_PROMPT.md"),
    ("docs/01-direction-and-architecture.md", "docs/01-direction-and-architecture.md"),
    ("docs/02-evaluation-goals.md", "docs/02-evaluation-goals.md"),
    ("docs/03-iterative-build-plan.md", "docs/03-iterative-build-plan.md"),
    ("docs/04-technical-references.md", "docs/04-technical-references.md"),
    ("docs/05-licensing-and-governance.md", "docs/05-licensing-and-governance.md"),
    ("docs/06-risks-and-open-questions.md", "docs/06-risks-and-open-questions.md"),
    ("docs/07-experimental-ideas.md", "docs/07-experimental-ideas.md"),
    ("REVIEW_NOTES.md", "docs/REVIEW_NOTES.md"),
    ("templates/STATUS_TEMPLATE.md", "docs/templates/STATUS_TEMPLATE.md"),
    ("templates/ADR_TEMPLATE.md", "docs/templates/ADR_TEMPLATE.md"),
    ("templates/EXPERIMENT_RECORD_TEMPLATE.md", "docs/templates/EXPERIMENT_RECORD_TEMPLATE.md"),
    ("templates/BENCHMARK_REPORT_TEMPLATE.md", "docs/templates/BENCHMARK_REPORT_TEMPLATE.md"),
    ("templates/INCIDENT_REPORT_TEMPLATE.md", "docs/templates/INCIDENT_REPORT_TEMPLATE.md"),
)


def repository_root() -> Path:
    """Return the repository root containing this tool."""
    return Path(__file__).resolve().parents[1]


def render_full_plan(root: Path) -> str:
    """Render canonical planning inputs with stable logical marker names."""
    lines = [
        "# Consolidated EEW Project Plan",
        "",
        "> **Generated file. Do not edit directly.**",
        "> Regenerate with `python tools/build_full_plan.py` after changing canonical documents.",
        "",
        "## Included files",
        "",
    ]
    lines.extend(f"- `{logical}`" for logical, _actual in INCLUDED_FILES)
    lines.extend(["", "---", ""])
    for logical, actual in INCLUDED_FILES:
        source = root / actual
        if not source.is_file():
            raise FileNotFoundError(f"canonical planning input is missing: {source}")
        text = source.read_text(encoding="utf-8").strip()
        lines.extend(
            [
                f"<!-- BEGIN {logical} -->",
                "",
                text,
                "",
                f"<!-- END {logical} -->",
                "",
                "---",
                "",
            ]
        )
    return "\n".join(lines).rstrip() + "\n"


def main() -> int:
    """Write `FULL_PLAN.md` only through the canonical generator."""
    root = repository_root()
    (root / "FULL_PLAN.md").write_text(render_full_plan(root), encoding="utf-8", newline="\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
