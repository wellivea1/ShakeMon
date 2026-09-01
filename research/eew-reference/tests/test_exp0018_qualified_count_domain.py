"""Public contract tests for the EXP-0018 qualified count-domain path."""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import numpy as np
import pytest
from scipy import signal  # type: ignore[import-untyped]

from eew_reference import exp0018_qualified_count_domain_diagnostic as diagnostic
from eew_reference import exp0018_qualified_count_domain_public_fixture as public
from eew_reference import exp0018_qualified_count_domain_review as review

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]


def _fixture_command(output: Path) -> list[str]:
    executable = os.environ.get("EEW_XTASK_EXECUTABLE")
    if executable is None:
        return [
            "cargo",
            "xtask",
            "exp0018-qualified-count-domain-public-fixture",
            "--output",
            str(output),
        ]
    executable_path = Path(executable)
    if not executable_path.is_absolute() or not executable_path.is_file():
        raise RuntimeError("EEW_XTASK_EXECUTABLE must name an existing absolute file")
    return [
        str(executable_path),
        "exp0018-qualified-count-domain-public-fixture",
        "--output",
        str(output),
    ]


def _generate_fixture(output: Path) -> None:
    subprocess.run(
        _fixture_command(output),
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )


@pytest.fixture(scope="session")
def exp0018_public_fixture(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """Generate the deterministic split Rust fixture once."""
    output = tmp_path_factory.mktemp("exp0018-public") / "bundle"
    _generate_fixture(output)
    return output


def test_public_fixture_passes_independent_scipy_comparison(
    exp0018_public_fixture: Path,
) -> None:
    result = public.evaluate_fixture(exp0018_public_fixture)
    assert result["verdict"] == "pass"
    assert result["reference_frozen_before_candidate_open"] is True
    assert result["qualified_profile_ids"] == sorted(public.REQUIRED_PROFILES)
    assert result["registered_streams"] == sorted(public.REQUIRED_STREAMS)
    comparison = result["comparison"]
    assert comparison["compared_samples"] == result["reference_samples"]
    assert comparison["valid_samples"] > 0
    assert comparison["station_candidates"] > 0
    assert comparison["rust_scale_and_sign_exact"] is True
    assert set(comparison["analytical_vectors"]) == {
        "constant",
        "impulse",
        "step",
        "multitone",
        "scale_two",
        "sign_inverse",
        "split_frame_state",
        "post_reset_zero_state",
    }
    assert comparison["samplewise_tolerance_violations"] == 0
    assert (
        comparison["maximum_coefficient_absolute_error"] <= public.COEFFICIENT_TOLERANCE
    )


def test_candidate_artifact_is_opened_only_after_reference_freeze(
    exp0018_public_fixture: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    opened: list[str] = []
    original = public._read_json_file

    def observed(
        root: Path, descriptor: public.JsonObject, label: str
    ) -> public.JsonObject:
        opened.append(label)
        return original(root, descriptor, label)

    monkeypatch.setattr(public, "_read_json_file", observed)
    public.evaluate_fixture(exp0018_public_fixture)
    assert opened == ["admitted integers", "candidate values"]


def test_fixture_is_byte_deterministic(
    exp0018_public_fixture: Path, tmp_path: Path
) -> None:
    second = tmp_path / "second"
    _generate_fixture(second)
    first_files = sorted(
        path.relative_to(exp0018_public_fixture)
        for path in exp0018_public_fixture.rglob("*")
        if path.is_file()
    )
    second_files = sorted(
        path.relative_to(second) for path in second.rglob("*") if path.is_file()
    )
    assert first_files == second_files
    for relative in first_files:
        assert (exp0018_public_fixture / relative).read_bytes() == (
            second / relative
        ).read_bytes()


def test_fixture_command_uses_current_xtask_without_nested_cargo(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    executable = tmp_path / ("xtask.exe" if os.name == "nt" else "xtask")
    executable.touch()
    monkeypatch.setenv("EEW_XTASK_EXECUTABLE", str(executable.resolve()))
    output = tmp_path / "output"
    assert _fixture_command(output) == [
        str(executable.resolve()),
        "exp0018-qualified-count-domain-public-fixture",
        "--output",
        str(output),
    ]


def test_manifest_binding_rejects_candidate_mutation(
    exp0018_public_fixture: Path, tmp_path: Path
) -> None:
    changed = tmp_path / "changed"
    shutil.copytree(exp0018_public_fixture, changed)
    candidate = changed / "candidate-values.json"
    value = candidate.read_bytes()
    candidate.write_bytes(value[:-2] + b" \n")
    with pytest.raises(public.PublicFixtureError, match="hash disagrees"):
        public.evaluate_fixture(changed)


def test_independent_count_filter_is_linear_under_scale_and_sign() -> None:
    values = np.asarray(
        [(index % 17) - 8 + (500 if 70 <= index < 95 else 0) for index in range(240)],
        dtype=np.float64,
    )
    sos = public._sos()
    baseline = signal.sosfilt(sos, values)
    assert np.allclose(signal.sosfilt(sos, values * 2.0), baseline * 2.0)
    assert np.allclose(signal.sosfilt(sos, values * -1.0), baseline * -1.0)


def test_worst_case_diagnostic_contract_is_bounded_and_no_clobber(
    tmp_path: Path,
) -> None:
    output = tmp_path / "diagnostics"
    summary = diagnostic.write_high_entropy_cap_probe(output)
    assert summary["artifact_count"] == diagnostic.MAXIMUM_ARTIFACTS
    assert summary["total_bytes"] <= diagnostic.MAXIMUM_TOTAL_BYTES
    assert all(
        int(item["bytes"]) <= diagnostic.MAXIMUM_BYTES_PER_ARTIFACT
        for item in summary["artifacts"]
    )
    assert len(list(output.glob("*.png"))) == diagnostic.MAXIMUM_ARTIFACTS
    with pytest.raises(diagnostic.DiagnosticContractError, match="new absolute"):
        diagnostic.write_high_entropy_cap_probe(output)


def test_registered_result_and_total_artifact_arithmetic_has_fixed_margin() -> None:
    proof = diagnostic.artifact_budget_proof()
    assert proof == {
        "preflight_and_plan_bytes": 8_388_608,
        "production_bytes": 83_886_080,
        "diagnostic_bytes": 33_554_432,
        "result_bytes": 1_048_576,
        "sum_of_individual_maxima_bytes": 126_877_696,
        "maximum_all_private_outputs_bytes": 134_217_728,
        "unallocated_margin_bytes": 7_340_032,
        "within_total_cap": True,
    }


def test_fresh_diagnostic_and_review_identities_are_exact() -> None:
    assert diagnostic.identity_fields() == {
        "diagnostic_schema_version": "eew.exp0018-qualified-count-domain-diagnostic/1",
        "diagnostic_identity": (
            "eew-reference/exp0018-qualified-count-domain-diagnostic/1"
        ),
    }
    assert review.identity_fields() == {
        "artifact_schema_version": "eew.exp0018-qualified-count-domain-review-aid/1",
        "review_aid_identity": (
            "eew-reference/exp0018-qualified-count-domain-review-aid/1"
        ),
    }
