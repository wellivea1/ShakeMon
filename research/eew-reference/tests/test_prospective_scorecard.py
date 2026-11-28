from __future__ import annotations

import hashlib
import json
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

from eew_reference import prospective_scorecard as scorecard

SECOND = scorecard.SECOND
START = 1_800_000_000 * SECOND
END = START + 200 * SECOND


def _pin(character: str) -> str:
    return character * 64


def _write(path: Path, item: dict[str, Any]) -> str:
    encoded = (json.dumps(item, indent=2) + "\n").encode()
    path.write_bytes(encoded)
    return hashlib.sha256(encoded).hexdigest()


def _time(seconds: int, basis: str, *, error: int = 0) -> dict[str, Any]:
    return {
        "basis": basis,
        "evidence_class": "prospective",
        "clock_assessment_sha256": _pin("1"),
        "clock_id": "authored-calibrated-clock",
        "original_nanos": START + seconds * SECOND + 40,
        "utc_minus_original_nanos": -40,
        "total_uncertainty_nanos": error,
        "source_sha256": _pin("c"),
    }


def _case(event: str, origin: int, site: str = "a") -> dict[str, Any]:
    return {
        "event_id": event,
        "site_id": site,
        "evidence_class": "prospective",
        "event_origin": _time(origin, "adjudicated_event_origin"),
        "threshold_status": "crossed",
        "threshold_crossing": _time(origin + 5, "observed_site_threshold"),
        "oracle_availability": _time(origin + 1, "recorded_packet_availability"),
    }


def _noncrossing_case(event: str, origin: int) -> dict[str, Any]:
    return dict(
        _case(event, origin, "b"),
        threshold_status="not_crossed",
        threshold_crossing=None,
        oracle_availability=None,
    )


def _fixture() -> tuple[dict[str, Any], ...]:
    scope = {
        "schema_version": "eew.prospective-wt6-scope/1",
        "controlled_fixture": True,
        "window_utc_nanos": [START, END],
        "site_ids": ["a", "b"],
        "threshold_definition_sha256": _pin("a"),
        "oracle_rule_id": "authored-packet-oracle",
        "oracle_registration_sha256": _pin("2"),
        "clock_assessment_sha256": _pin("1"),
        "maximum_utc_error_nanos": 1_000_000,
        "site_monitor_profile_sha256": _pin("b"),
        "minimum_opportunity_nanos": 3 * SECOND,
        "match_before_origin_nanos": SECOND,
        "match_after_origin_nanos": 12 * SECOND,
        "run_custodian_id": "authored-run",
        "outcome_adjudicator_id": "authored-adjudication",
        "capture_activation_sha256": _pin("c"),
        "provider_station_inventory_sha256": _pin("d"),
    }
    candidate = {
        "code_commit": "1" * 40,
        "build_provenance_sha256": _pin("1"),
        "configuration_sha256": _pin("2"),
        "preprocessing_sha256": _pin("3"),
        "models": [],
        "coefficients": [],
    }
    registration = {
        "schema_version": "eew.gate-registration/1",
        "lineage_id": "authored-wt6",
        "gate_id": "WT-6",
        "gate_class": "S",
        "status": "frozen",
        "frozen_at_utc": "2026-12-12T00:00:00Z",
        "source_registry_sha256": _pin("a"),
        "metric_definition": "Authored interface exercise for zero or negative lead",
        "threshold": "Authored reference threshold",
        "corpus": {
            "id": "authored-tests",
            "version": "1",
            "access_state": "prospective",
        },
        "registered_slices": [
            {
                "id": name,
                "definition": "frozen workflow definition",
                "exclusion_rule": "frozen workflow exclusions",
            }
            for name in scorecard.SLICES
        ],
        "evidence_classes": ["prospective"],
        "workflow": {
            "id": scorecard.WORKFLOW,
            "version": "1",
            "invocation": "python -m eew_reference.prospective_scorecard",
        },
        "hardware_profile": {
            "id": "fixture",
            "version": "1",
            "manifest_sha256": _pin("a"),
        },
        "artifact_hashes": candidate,
        "statistical_plan": {
            "independence_unit": "event",
            "interval_method": "bounded timestamps",
            "conservative_bound_rule": "explicit timed bounds",
            "multiple_comparison_policy": "sentinel census",
        },
        "verdict_logic": {
            key: "fixture only"
            for key in ("pass", "fail", "insufficient_evidence", "sentinel_only")
        },
        "owner": "authored-owner",
        "reviewers": ["authored-reviewer"],
        "result_schema_version": "eew.gate-result/1",
        "human_report_path": "internal/evidence/reports/fixture-wt6.md",
        "protected_access": {
            "protected_splits": [],
            "access_log_path": "fixture-only-access.jsonl",
            "outcome_accessed_at_freeze": False,
        },
    }
    run = {
        "schema_version": "eew.prospective-wt6-run/1",
        "evidence_class": "prospective",
        "execution_mode": "registered_live",
        "controlled_fixture": True,
        "artifact_hashes": dict(candidate),
        "exposure_sealed_at_utc_nanos": END + SECOND,
        "monitored_sites": [
            {
                "site_id": site,
                "evidence_class": "prospective",
                "status": "complete",
                "window_utc_nanos": [START, END],
                "clock_assessment_sha256": _pin("1"),
                "monitor_evidence_sha256": _pin("f"),
            }
            for site in ("a", "b")
        ],
        "presentations": [
            {
                "id": identifier,
                "site_id": site,
                "time": _time(at, "observed_client_presentation", error=error),
            }
            for identifier, site, at, error in [
                ("on-time", "a", 22, 0),
                ("duplicate", "a", 27, 0),
                ("late", "b", 25, 0),
                ("uncertain", "a", 95, 1_000_000),
                ("unmatched", "b", 180, 0),
            ]
        ],
        "capture_activation_sha256": _pin("c"),
        "provider_station_inventory_sha256": _pin("d"),
        "run_custodian_id": "authored-run",
    }
    unknown = _case("missing-threshold", 150)
    unknown.update(
        threshold_status="indeterminate",
        threshold_crossing=None,
        oracle_availability=None,
    )
    physically_limited = _case("late-oracle", 90)
    physically_limited["oracle_availability"] = _time(
        94, "recorded_packet_availability"
    )
    outcomes = {
        "schema_version": "eew.prospective-wt6-outcomes/1",
        "evidence_class": "prospective",
        "controlled_fixture": True,
        "first_outcome_access_utc_nanos": END + 2 * SECOND,
        "site_census_complete": True,
        "outcome_adjudicator_id": "authored-adjudication",
        "adjudication_sha256": _pin("e"),
        "cases": [
            _case("paired", 20),
            _case("paired", 20, "b"),
            _case("missing-display", 60),
            physically_limited,
            unknown,
            _noncrossing_case("missing-display", 60),
            _noncrossing_case("late-oracle", 90),
            _noncrossing_case("missing-threshold", 150),
        ],
    }
    return scope, registration, run, outcomes


def _inputs(root: Path, documents: tuple[dict[str, Any], ...]) -> list[str]:
    scope, registration, run, outcomes = documents
    pins = {}
    pins["scope"] = _write(root / "scope.json", scope)
    registration["corpus"]["manifest_sha256"] = pins["scope"]
    pins["registration"] = _write(root / "registration.json", registration)
    run["scope_sha256"] = pins["scope"]
    run["registration_sha256"] = pins["registration"]
    pins["run"] = _write(root / "run.json", run)
    outcomes["run_sha256"] = pins["run"]
    outcomes["registration_sha256"] = pins["registration"]
    pins["outcomes"] = _write(root / "outcomes.json", outcomes)
    return [
        item
        for role, pin in pins.items()
        for item in (f"--{role}", str(root / f"{role}.json"), f"--{role}-sha256", pin)
    ]


def _invoke(
    root: Path, arguments: list[str], exercise: bool = True
) -> subprocess.CompletedProcess[str]:
    command = [
        sys.executable,
        "-m",
        "eew_reference.prospective_scorecard",
        *arguments,
        "--output",
        str(root / "scorecard.json"),
    ]
    if exercise:
        command.append("--exercise")
    return subprocess.run(
        command, capture_output=True, text=True, timeout=20, check=False
    )


def test_wt6_fixture_uses_same_admission_and_publishes_only_exercise_counts(
    tmp_path: Path,
) -> None:
    arguments = _inputs(tmp_path, _fixture())
    completed = _invoke(tmp_path, arguments, exercise=False)
    assert completed.returncode != 0 and not (tmp_path / "scorecard.json").exists()
    completed = _invoke(tmp_path, arguments)
    assert completed.returncode == 0, completed.stderr
    output = tmp_path / "scorecard.json"
    first = output.read_bytes()
    report = json.loads(first)
    assert report["verdict"] == "sentinel_only"
    assert report["evidence_class"] == "synthetic_fault_injection"
    assert report["prospective_metrics_eligible"] is False
    assert "prospective_counts" not in report
    all_sites, conditioned = report["exercise_counts"]["slice_counts"].values()
    assert all_sites == {
        "threshold_opportunities": 4,
        "measured_nonpositive_lead": 1,
        "measured_positive_lead": 1,
        "uncertainty_straddles_zero": 1,
        "no_observed_presentation": 1,
        "definite_sign_denominator": 2,
    }
    assert conditioned == dict(
        all_sites, threshold_opportunities=3, uncertainty_straddles_zero=0
    )
    assert report["presentations_outside_adjudicated_windows"] == 1
    cases = {
        row["event_id"] + row["site_id"]: row
        for row in report["exercise_counts"]["cases"]
    }
    assert cases["paireda"]["lead_interval_nanos"] == [3 * SECOND, 3 * SECOND]
    assert cases["paireda"]["matched_presentation_ids"] == ["duplicate", "on-time"]
    assert cases["missing-thresholda"]["outcome"] == "indeterminate"
    assert cases["late-oraclea"]["opportunity_eligibility"] == "ineligible"
    assert _invoke(tmp_path, arguments).returncode != 0
    assert output.read_bytes() == first


@pytest.mark.parametrize(
    ("fault", "reason"),
    [
        ("historical_run", "non-prospective"),
        ("mixed_presentation", "presentation requires matching qualified"),
        ("mixed_monitor", "monitor scope"),
        ("authored_clock", "presentation requires matching qualified"),
        ("unclassified", "presentation fields differ"),
        ("unknown_evidence_class", "presentation requires matching qualified"),
        ("other_clock_assessment", "presentation requires matching qualified"),
        ("replay_clock_outcome", "oracle requires matching qualified"),
        ("mixed_case", "ineligible event/site case"),
        ("known_outcome", "outcomes accessed before"),
        ("incomplete_sites", "monitor inventory differs"),
        ("incomplete_census", "census differs from frozen roster"),
        ("clock_uncertainty", "timing error"),
        ("replayed_scope", "before the run"),
        ("changed_build", "non-prospective"),
        ("overlap", "matching windows overlap"),
        ("ambiguous_clock", "uncertainty crosses"),
        ("repeated_presentation", "repeated presentation"),
    ],
)
def test_ineligible_input_refuses_before_any_scorecard(
    tmp_path: Path, fault: str, reason: str
) -> None:
    scope, registration, run, outcomes = _fixture()
    first = run["presentations"][0]["time"]
    if fault == "historical_run":
        run["execution_mode"] = "recorded_replay"
    elif fault == "mixed_presentation":
        first["evidence_class"] = "historical_scientific_replay"
    elif fault == "mixed_monitor":
        run["monitored_sites"][0]["evidence_class"] = "component_only"
    elif fault == "authored_clock":
        first["basis"] = "authored_replay"
    elif fault == "unclassified":
        del first["evidence_class"]
    elif fault == "unknown_evidence_class":
        first["evidence_class"] = "legacy_unknown"
    elif fault == "other_clock_assessment":
        first["clock_assessment_sha256"] = _pin("7")
    elif fault == "replay_clock_outcome":
        outcomes["cases"][0]["oracle_availability"]["basis"] = "nominal_s_arrival"
    elif fault == "mixed_case":
        outcomes["cases"][0]["evidence_class"] = "captured_latency_replay"
    elif fault == "known_outcome":
        outcomes["first_outcome_access_utc_nanos"] = END
    elif fault == "incomplete_sites":
        run["monitored_sites"].pop()
    elif fault == "incomplete_census":
        outcomes["cases"].pop()
    elif fault == "clock_uncertainty":
        first["total_uncertainty_nanos"] = scope["maximum_utc_error_nanos"] + 1
    elif fault == "replayed_scope":
        registration["frozen_at_utc"] = "2027-02-01T00:00:00Z"
    elif fault == "changed_build":
        run["artifact_hashes"]["code_commit"] = "2" * 40
    elif fault == "overlap":
        outcomes["cases"].extend(
            [_case("overlaps", 21), _noncrossing_case("overlaps", 21)]
        )
    elif fault == "ambiguous_clock":
        run["presentations"].append(
            {
                "id": "boundary",
                "site_id": "a",
                "time": _time(19, "observed_client_presentation", error=1),
            }
        )
    else:
        run["presentations"].append(run["presentations"][0])
    arguments = _inputs(tmp_path, (scope, registration, run, outcomes))
    result = _invoke(tmp_path, arguments)
    assert result.returncode != 0
    assert reason in result.stderr
    assert not (tmp_path / "scorecard.json").exists()


def test_changed_bytes_do_not_follow_the_reviewed_pin(tmp_path: Path) -> None:
    arguments = _inputs(tmp_path, _fixture())
    with (tmp_path / "run.json").open("ab") as stream:
        stream.write(b"\n")
    result = _invoke(tmp_path, arguments)
    assert result.returncode != 0
    assert "artifact bound or content identity differs" in result.stderr
    assert not (tmp_path / "scorecard.json").exists()
