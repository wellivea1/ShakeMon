from __future__ import annotations

import copy
import hashlib
import json
import sys
from pathlib import Path
from typing import Any

import pytest

from eew_reference import primary_development_join as reference
from eew_reference import primary_development_proximity as proximity

SECOND = 1_000_000_000


def _criteria() -> dict[str, Any]:
    return {
        "schema_version": proximity.CRITERIA_SCHEMA,
        "source_terms_id": reference.TERMS,
        "development_only": True,
        "protected_access": False,
        "reference_phase_codes": ["P"],
        "candidate_clock": "first_crossing_unix_nanos",
        "assignment": "chronological_reference_then_first_candidate",
        "reference_rule": "offered_with_recorded_characteristic",
        "unknown_uncertainty": "nominal_proximity_only",
        "early_nanos": SECOND,
        "late_nanos": 5 * SECOND,
        "confirmation_allowance_nanos": SECOND,
    }


def _candidate(ordinal: int, crossing: int, wait: int = 50_000_000) -> dict[str, Any]:
    return {
        "detector": "method-a",
        "candidate_ordinal": ordinal,
        "review_state": "unreviewed",
        "candidate": {
            "first_crossing_unix_nanos": crossing,
            "latest_sample_used_unix_nanos": crossing + wait,
            "raw_record_sha256": "a" * 64,
        },
    }


def _reference(identity: str, arrival: int) -> dict[str, Any]:
    return {
        "reference": {
            "reference_id": identity,
            "arrival_unix_nanos": arrival,
            "network": "CI",
            "station": "AAA",
            "location": "",
            "channel": "HHZ",
            "detailed_phase": "P",
            "provider_quality": "1.0",
        },
        "reference_version": {"timing_uncertainty_seconds": None},
        "exposure": {
            "state": "offered",
            "eligibility": "detect_only",
            "detectors": [
                {
                    "detector": "method-a",
                    "state": "offered",
                    "characteristic_available": True,
                }
            ],
        },
    }


def _join(
    candidates: list[dict[str, Any]], references: list[dict[str, Any]]
) -> dict[str, Any]:
    return {
        "schema_version": "eew.primary-development-reference-exposure-join/1",
        "source_terms_id": reference.TERMS,
        "development_only": True,
        "non_authoritative_tooling": True,
        "protected_access": False,
        "phase_picking": False,
        "scientific_detector_selection": False,
        "accuracy_or_false_pick_rate_assessed": False,
        "blocks": [
            {
                "canonical_source": "FDSN:CI_AAA__H_H_Z",
                "source_tuple": ["CI", "AAA", "", "HHZ"],
                "interval": {
                    "interval_id": "block",
                    "start_unix_nanos": 0,
                    "end_exclusive_unix_nanos": 30 * SECOND,
                },
                "candidate_review_inventory": candidates,
                "nominal_references_inside_requested_interval": references,
            }
        ],
    }


def _method(result: dict[str, Any]) -> dict[str, Any]:
    return result["blocks"][0]["methods"][0]  # type: ignore[no-any-return]


def test_first_crossing_controls_assignment_and_inputs_and_review_state_survive() -> (
    None
):
    joined = _join(
        [_candidate(2, 16 * SECOND), _candidate(1, 9 * SECOND, 2 * SECOND)],
        [_reference("r", 10 * SECOND)],
    )
    original = copy.deepcopy(joined)
    result = proximity.proximity(joined, _criteria())
    assert joined == original
    method = _method(result)
    assert method["pairs"] == [
        {
            "reference_id": "r",
            "candidate_ordinal": 1,
            "crossing_minus_nominal_reference_nanos": -SECOND,
            "emission_minus_nominal_reference_nanos": SECOND,
        }
    ]
    assert method["confirmation_allowance_exceeded_count"] == 1
    assert result["candidate_count"] == 2 and result["reviewed_count"] == 0
    assert result["evidence_class"] == reference.HISTORICAL_EVIDENCE_CLASS
    assert result["prospective_metrics_eligible"] is False
    assert all(row["review_state"] == "unreviewed" for row in method["candidates"])
    assert result["accuracy_or_false_pick_rate_assessed"] is False
    assert result["latency_qualified"] is False


def test_historical_summary_refuses_prospective_candidate_and_reference_rows() -> None:
    joined = _join([_candidate(0, 10 * SECOND)], [_reference("r", 10 * SECOND)])
    joined["evidence_class"] = reference.HISTORICAL_EVIDENCE_CLASS
    assert proximity.proximity(joined, _criteria())["candidate_count"] == 1
    block = joined["blocks"][0]
    for key in (
        "candidate_review_inventory",
        "nominal_references_inside_requested_interval",
    ):
        block[key][0]["evidence_class"] = "prospective"
        with pytest.raises(
            reference.ReferenceJoinError, match="historical evidence provenance"
        ):
            proximity.proximity(joined, _criteria())
        del block[key][0]["evidence_class"]


def test_overlapping_windows_are_one_to_one_and_permutations_are_deterministic() -> (
    None
):
    candidates = [
        _candidate(3, 11 * SECOND),
        _candidate(2, 10 * SECOND),
        _candidate(1, 9 * SECOND),
    ]
    references = [_reference("later", 11 * SECOND), _reference("earlier", 10 * SECOND)]
    result = proximity.proximity(_join(candidates, references), _criteria())
    assert result == proximity.proximity(
        _join(list(reversed(candidates)), list(reversed(references))), _criteria()
    )
    method = _method(result)
    assert [
        (row["reference_id"], row["candidate_ordinal"]) for row in method["pairs"]
    ] == [("earlier", 1), ("later", 2)]
    assert (
        method["candidates"][2]["proximity_state"]
        == "additional_temporally_compatible_candidate"
    )
    assert method["candidates"][2]["review_state"] == "unreviewed"


@pytest.mark.parametrize(
    "crossing, matched",
    [
        (9 * SECOND - 1, False),
        (9 * SECOND, True),
        (15 * SECOND, True),
        (15 * SECOND + 1, False),
    ],
)
def test_nominal_window_uses_exact_inclusive_nanosecond_edges(
    crossing: int, matched: bool
) -> None:
    method = _method(
        proximity.proximity(
            _join([_candidate(0, crossing)], [_reference("r", 10 * SECOND)]),
            _criteria(),
        )
    )
    assert bool(method["nominal_proximity_pair_count"]) == matched


def test_phase_source_and_observability_remain_distinct() -> None:
    phase = _reference("s", 10 * SECOND)
    phase["reference"]["detailed_phase"] = "S"
    warmup = _reference("warmup", 11 * SECOND)
    warmup["exposure"]["detectors"][0]["state"] = "detector_noise_warmup"
    method = _method(
        proximity.proximity(
            _join([_candidate(0, 10 * SECOND)], [phase, warmup]), _criteria()
        )
    )
    assert method["admitted_nominal_reference_count"] == 0
    assert [row["exclusion_reason"] for row in method["references"]] == [
        "unsupported_detailed_phase",
        "nominal_method_observation_unavailable",
    ]
    phase["reference"]["location"] = "01"
    with pytest.raises(reference.ReferenceJoinError, match="source differs"):
        proximity.proximity(_join([], [phase]), _criteria())


def test_requested_boundary_and_preblock_crossing_do_not_invent_complete_exposure() -> (
    None
):
    method = _method(
        proximity.proximity(
            _join([_candidate(0, -1, SECOND)], [_reference("edge", SECOND // 2)]),
            _criteria(),
        )
    )
    assert (
        method["references"][0]["exclusion_reason"]
        == "proximity_window_outside_requested_interval"
    )
    assert (
        method["candidates"][0]["proximity_state"]
        == "first_crossing_outside_requested_interval"
    )


@pytest.mark.parametrize(
    "fault",
    [
        "duplicate_candidate",
        "duplicate_reference",
        "clock",
        "overlap",
        "qualification",
        "population",
        "bool_allowance",
    ],
)
def test_consequential_contradictions_refuse(fault: str) -> None:
    joined = _join([_candidate(0, 10 * SECOND)], [_reference("r", 10 * SECOND)])
    criteria = _criteria()
    block = joined["blocks"][0]
    if fault == "duplicate_candidate":
        block["candidate_review_inventory"] *= 2
    elif fault == "duplicate_reference":
        block["nominal_references_inside_requested_interval"] *= 2
    elif fault == "clock":
        block["candidate_review_inventory"][0]["candidate"][
            "latest_sample_used_unix_nanos"
        ] = 9 * SECOND
    elif fault == "overlap":
        duplicate = copy.deepcopy(block)
        duplicate["interval"]["interval_id"] = "renamed"
        joined["blocks"].append(duplicate)
    elif fault == "qualification":
        joined["accuracy_or_false_pick_rate_assessed"] = True
    elif fault == "population":
        block["candidate_review_inventory"] *= proximity.MAX_CANDIDATES + 1
    else:
        criteria["early_nanos"] = True
    with pytest.raises(reference.ReferenceJoinError):
        proximity.proximity(joined, criteria)


@pytest.mark.parametrize("inventory", ["candidates", "exposure"])
def test_method_inventory_bound_prevents_reference_output_amplification(
    inventory: str,
) -> None:
    joined = _join([], [_reference("r", 10 * SECOND)])
    block = joined["blocks"][0]
    for index in range(proximity.MAX_METHODS + 1):
        detector = f"method-{index}"
        if inventory == "candidates":
            candidate = _candidate(index, 10 * SECOND)
            candidate["detector"] = detector
            block["candidate_review_inventory"].append(candidate)
        else:
            block["nominal_references_inside_requested_interval"][0]["exposure"][
                "detectors"
            ].append(
                {
                    "detector": detector,
                    "state": "offered",
                    "characteristic_available": True,
                }
            )
    with pytest.raises(reference.ReferenceJoinError, match="method inventory"):
        proximity.proximity(joined, _criteria())


def test_cli_binds_hashes_preserves_inputs_and_refuses_existing_output(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    joined = tmp_path / "join.json"
    criteria = tmp_path / "criteria.json"
    output = tmp_path / "result.json"
    joined.write_text(
        json.dumps(_join([_candidate(0, 10 * SECOND)], [_reference("r", 10 * SECOND)]))
    )
    criteria.write_text(json.dumps(_criteria()))
    inputs = [joined.read_bytes(), criteria.read_bytes()]
    hashes = [hashlib.sha256(value).hexdigest() for value in inputs]
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "proximity",
            "--join-result",
            str(joined),
            "--join-sha256",
            hashes[0],
            "--criteria",
            str(criteria),
            "--criteria-sha256",
            hashes[1],
            "--output",
            str(output),
        ],
    )
    assert proximity.main() == 0
    result = json.loads(output.read_text())
    assert result["join_sha256"] == hashes[0] and result["criteria_sha256"] == hashes[1]
    assert [joined.read_bytes(), criteria.read_bytes()] == inputs
    retained = output.read_bytes()
    with pytest.raises(reference.ReferenceJoinError, match="must be new"):
        proximity.main()
    assert output.read_bytes() == retained
