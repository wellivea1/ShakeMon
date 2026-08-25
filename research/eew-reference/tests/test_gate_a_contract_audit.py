from __future__ import annotations

import json
from pathlib import Path
from typing import Any, cast

from eew_reference.gate_a_contract_audit import (
    AUDIT_IDENTITY,
    SCHEMA_VERSION,
    build_audit,
    serialized_audit,
)

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
FIXTURE = (
    REPOSITORY_ROOT
    / "tests"
    / "fixtures"
    / "gate-a-contract-audit"
    / "v1"
    / "reference.json"
)


def _families() -> list[dict[str, Any]]:
    result = build_audit()
    return cast(list[dict[str, Any]], result["families"])


def test_audit_is_deterministic_and_matches_committed_fixture() -> None:
    first = serialized_audit()
    second = serialized_audit()
    assert first == second
    assert first == FIXTURE.read_bytes()
    parsed = json.loads(first)
    assert parsed["schema_version"] == SCHEMA_VERSION
    assert parsed["audit_identity"] == AUDIT_IDENTITY
    assert len(parsed["deterministic_summary_sha256"]) == 64


def test_prefilter_alone_reproduces_a_frozen_low_transition_failure() -> None:
    for family in _families():
        comparisons = family["cases"]["low_transition"]["comparisons"]
        registered = comparisons["registered"]
        prefilter_only = comparisons["prefilter_only"]
        no_extra = comparisons["no_extra_preprocess"]
        time_only = comparisons["time_preprocess_only"]
        assert registered["verdict"] == "fail"
        assert prefilter_only["verdict"] == "fail"
        assert registered["normalized_rmse"] > 0.13
        assert registered["zero_lag_pearson"] < 0.995
        assert registered["absolute_peak_ratio"] > 1.12
        assert no_extra["verdict"] == "pass"
        assert time_only["verdict"] == "pass"
        assert no_extra["normalized_rmse"] < 0.001
        assert time_only["normalized_rmse"] < 0.001


def test_passband_control_passes_for_every_registered_root_family() -> None:
    assert {family["family"] for family in _families()} == {"0/4", "2/4", "4/6"}
    for family in _families():
        comparisons = family["cases"]["passband"]["comparisons"]
        assert comparisons["registered"]["verdict"] == "pass"
        assert comparisons["registered"]["normalized_rmse"] < 0.001
        assert comparisons["no_extra_preprocess"]["verdict"] == "pass"


def test_audit_keeps_scientific_and_private_claims_closed() -> None:
    result = build_audit()
    assert result["evidence_class"] == (
        "registered_project_authored_synthetic_fault_injection"
    )
    assert result["aggregate"] == {
        "family_count": 3,
        "all_registered_root_families_covered": True,
        "all_passband_registered_comparisons_pass": True,
        "all_low_transition_registered_comparisons_fail": True,
        "all_low_transition_no_extra_prefilter_controls_pass": True,
        "prefilter_contract_divergence_is_value_independent": True,
        "time_preprocess_isolated_as_primary_divergence": False,
        "transport_boundary_state_preserved": True,
        "gap_overlap_state_reset_explicit": True,
        "warmup_and_resampling_validity_edges_explicit": True,
        "oblique_orientation_oracle_available": True,
        "all_registered_public_stage_boundaries_exercised": True,
        "private_exp0010_values_used": False,
        "private_exp0010_failure_causally_attributed": False,
        "scientific_gate_result": False,
    }
    assert not any(cast(dict[str, bool], result["claim_limits"]).values())


def test_state_validity_and_orientation_contracts_are_explicit() -> None:
    result = build_audit()
    for family in cast(list[dict[str, Any]], result["families"]):
        state = family["segment_state_contract"]
        assert state["split_native_index"] == 112
        assert state["transport_record_boundary"]["state_action"] == "preserve"
        assert (
            state["transport_record_boundary"][
                "correction_maximum_absolute_delta_from_one_shot"
            ]
            <= 5.0e-14
        )
        assert (
            state["transport_record_boundary"][
                "resampling_maximum_absolute_delta_from_one_shot"
            ]
            <= 5.0e-14
        )
        assert state["discontinuities"] == [
            {"cause": "gap", "state_action": "reset_to_zero"},
            {"cause": "overlap", "state_action": "reset_to_zero"},
        ]
        assert state["validity_edges"] == {
            "response_required_native_samples_after_reset": 3_000,
            "response_first_valid_native_index_after_reset": 3_000,
            "resampling_required_consecutive_valid_native_samples": 65,
            "combined_first_valid_target_output_index_after_reset": 1_532,
        }

    orientation = cast(dict[str, Any], result["orientation_contract"])
    assert orientation["source_response_families_by_canonical_axis"] == [
        {"axis": "z_up", "family": "0/4"},
        {"axis": "north", "family": "2/4"},
        {"axis": "east", "family": "4/6"},
    ]
    assert len(orientation["sensor_vectors"]) == 129
    assert len(orientation["canonical_zne_output"]) == 129
    assert orientation["maximum_absolute_reconstruction_delta"] <= 2.0e-13
