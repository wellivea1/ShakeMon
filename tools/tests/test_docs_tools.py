"""Tests for deterministic documentation tooling."""

from pathlib import Path

from tools.build_full_plan import render_full_plan, repository_root
from tools.check_docs import local_link_targets, validate_full_plan, validate_links


def test_local_link_extraction_excludes_remote_and_anchors() -> None:
    markdown = "[local](docs/file.md) [web](https://example.test) [same](#heading)"
    assert local_link_targets(markdown) == ["docs/file.md"]


def test_current_repository_links_resolve() -> None:
    assert validate_links(repository_root()) == []


def test_generated_plan_is_fresh() -> None:
    assert validate_full_plan(repository_root()) == []


def test_render_has_stable_generated_warning() -> None:
    rendered = render_full_plan(repository_root())
    assert rendered.startswith("# Consolidated EEW Project Plan\n")
    assert "Generated file. Do not edit directly." in rendered
    assert Path(repository_root() / "FULL_PLAN.md").is_file()
