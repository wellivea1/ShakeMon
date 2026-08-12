"""Tests for deterministic documentation tooling."""

from pathlib import Path

from tools.build_full_plan import render_full_plan, repository_root
from tools.check_docs import (
    local_link_targets,
    markdown_files,
    validate_full_plan,
    validate_links,
)
from tools.check_provider_audit import validate_observation, validate_provider_audits
from tools.check_provider_inventory import (
    validate_provider_inventory_registrations,
    validate_registration,
)


def test_local_link_extraction_excludes_remote_and_anchors() -> None:
    markdown = "[local](docs/file.md) [web](https://example.test) [same](#heading)"
    assert local_link_targets(markdown) == ["docs/file.md"]


def test_markdown_exclusions_are_relative_to_repository_root(tmp_path: Path) -> None:
    root = tmp_path / "target" / "clean-checkout"
    included = root / "docs" / "included.md"
    excluded = root / "target" / "generated.md"
    included.parent.mkdir(parents=True)
    excluded.parent.mkdir(parents=True)
    included.write_text("# Included\n", encoding="utf-8")
    excluded.write_text("# Excluded\n", encoding="utf-8")

    assert markdown_files(root) == [included]


def test_current_repository_links_resolve() -> None:
    assert validate_links(repository_root()) == []


def test_generated_plan_is_fresh() -> None:
    assert validate_full_plan(repository_root()) == []


def test_render_has_stable_generated_warning() -> None:
    rendered = render_full_plan(repository_root())
    assert rendered.startswith("# Consolidated EEW Project Plan\n")
    assert "Generated file. Do not edit directly." in rendered
    assert Path(repository_root() / "FULL_PLAN.md").is_file()


def test_provider_audit_validator_rejects_non_object() -> None:
    assert validate_observation([]) == ["$: expected object"]


def test_committed_provider_audits_validate() -> None:
    assert validate_provider_audits(repository_root()) == []


def test_provider_inventory_registration_rejects_non_object() -> None:
    failures = validate_registration([])
    assert failures == ["$: expected dict, observed list"]


def test_committed_provider_inventory_registration_validates() -> None:
    assert validate_provider_inventory_registrations(repository_root()) == []
