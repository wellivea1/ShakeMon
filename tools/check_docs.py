"""Validate local Markdown links and generated-plan freshness."""

from __future__ import annotations

import re
import sys
from pathlib import Path
from urllib.parse import unquote

REPOSITORY_IMPORT_ROOT = Path(__file__).resolve().parents[1]
if str(REPOSITORY_IMPORT_ROOT) not in sys.path:
    sys.path.insert(0, str(REPOSITORY_IMPORT_ROOT))

from tools.build_full_plan import render_full_plan, repository_root  # noqa: E402
from tools.check_provider_audit import validate_provider_audits  # noqa: E402
from tools.check_provider_inventory import validate_provider_inventory_registrations  # noqa: E402

LINK_PATTERN = re.compile(r"!?\[[^\]]*\]\(([^)]+)\)")
SKIPPED_DIRECTORIES = {".git", ".mypy_cache", ".pytest_cache", ".ruff_cache", ".venv", "target"}


def markdown_files(root: Path) -> list[Path]:
    """Return repository Markdown inputs in deterministic order."""
    files = []
    for path in root.rglob("*.md"):
        relative_parts = path.relative_to(root).parts
        if path.name == "FULL_PLAN.md" or any(
            part in SKIPPED_DIRECTORIES for part in relative_parts
        ):
            continue
        files.append(path)
    return sorted(files)


def local_link_targets(markdown: str) -> list[str]:
    """Extract local path targets while excluding web URLs and same-page anchors."""
    targets = []
    for match in LINK_PATTERN.finditer(markdown):
        raw = match.group(1).strip()
        if raw.startswith("<") and raw.endswith(">"):
            raw = raw[1:-1]
        raw = raw.split(maxsplit=1)[0]
        if raw.startswith(("#", "http://", "https://", "mailto:")):
            continue
        targets.append(unquote(raw.split("#", maxsplit=1)[0]))
    return targets


def validate_links(root: Path) -> list[str]:
    """Return every missing local Markdown link as a stable diagnostic."""
    failures = []
    for document in markdown_files(root):
        text = document.read_text(encoding="utf-8")
        for target in local_link_targets(text):
            if not target:
                continue
            candidate = (document.parent / target).resolve()
            if not candidate.exists():
                relative_document = document.relative_to(root)
                failures.append(f"{relative_document}: missing local link target `{target}`")
    return failures


def validate_full_plan(root: Path) -> list[str]:
    """Return a diagnostic when the generated plan differs from canonical inputs."""
    full_plan = root / "FULL_PLAN.md"
    if not full_plan.is_file():
        return ["FULL_PLAN.md: generated plan is missing"]
    observed = full_plan.read_text(encoding="utf-8")
    expected = render_full_plan(root)
    if observed.replace("\r\n", "\n") != expected:
        return [
            "FULL_PLAN.md: generated plan is stale; run `python tools/build_full_plan.py` "
            "only after confirming a canonical planning input changed"
        ]
    return []


def main() -> int:
    """Run documentation checks and return a conventional process exit code."""
    root = repository_root()
    failures = [
        *validate_links(root),
        *validate_full_plan(root),
        *validate_provider_audits(root),
        *validate_provider_inventory_registrations(root),
    ]
    if failures:
        for failure in failures:
            print(failure, file=sys.stderr)
        return 1
    print(f"documentation checks passed for {len(markdown_files(root))} Markdown files")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
