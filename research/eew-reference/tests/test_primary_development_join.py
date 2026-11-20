"""Authored references test identity, exact UTC and observed availability."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
from typing import Any

import pytest

from eew_reference import primary_development_join as join

HEADER = "700001 eq l 2000/01/01,00:00:00.003 34.0 -118.0 10.0 1.2 l 1.0"
ROW = "CI AAA HHZ 00 34.0 -118.0 100.0 P c. i 0.8 3.0 0.072"
SECOND = "CI AAA HHZ 00 34.0 -118.0 100.0 S .. e 0.5 3.0 0.122"
CATALOG = "2000/01/01 00:00:00.00 eq l 1.2 l 34.0 -118.0 10.0 A 700001 2 4\n"
START = 946_684_800_000_000_000


def _write(path: Path, value: object) -> str:
    data = (json.dumps(value) + "\n").encode()
    path.write_bytes(data)
    return hashlib.sha256(data).hexdigest()


def _text(path: Path, value: str) -> str:
    data = value.encode()
    path.write_bytes(data)
    return hashlib.sha256(data).hexdigest()


def _stream() -> dict[str, Any]:
    observation = {
        "phases": {"warmup": [[5, 10]], "quiet": [[10, 20]]},
        "characteristic_unavailable": [[5, 10]],
        "noise_updates": [[5, 20]],
    }
    return {
        "input_bases": {
            "basis": {
                "canonical_source": "FDSN:CI_AAA_00_H_H_Z",
                "network": "CI",
                "station": "AAA",
                "location": "00",
                "channel": "HHZ",
            }
        },
        "frames": [
            {
                "frame_ordinal": 0,
                "start_unix_nanos": START,
                "end_exclusive_unix_nanos": START + 200_000_000,
                "sample_count": 20,
                "validity": {"valid_from_sample_index": 5},
                "eligibility": "eligible",
                "state_epoch": 1,
                "basis_sha256": "basis",
                "source_ownership": {"raw_record_sha256": "a" * 64},
                "detector_observations": [observation],
            }
        ],
        "methods": [
            {
                "detector": "authored-method",
                "threshold_basis": "unselected",
                "candidates": [{"latest_sample_used_unix_nanos": START + 130_000_000}],
            }
        ],
    }


def _inputs(tmp_path: Path) -> argparse.Namespace:
    catalog_path = tmp_path / "catalog"
    catalog_hash = _text(catalog_path, CATALOG)
    catalog_receipt = tmp_path / "catalog-receipt.json"
    catalog_receipt_hash = _write(
        catalog_receipt,
        {
            "objects": [
                {
                    "source_terms_id": join.TERMS,
                    "content_sha256": catalog_hash,
                }
            ]
        },
    )
    phase_path = tmp_path / "700001.phase"
    phase_hash = _text(phase_path, HEADER + "\n" + ROW + "\n" + SECOND + "\n")
    phase_receipt = tmp_path / "phase-receipt.json"
    phase_receipt_hash = _write(
        phase_receipt,
        {
            "source_terms_id": join.TERMS,
            "protected_access": False,
            "objects": [
                {
                    "event_id": "700001",
                    "sha256": phase_hash,
                    "status": "retrieved",
                    "key": "event_phases/2000/2000_001/700001.phase",
                    "url": (
                        "https://scedc-pds.s3.us-west-2.amazonaws.com/"
                        "event_phases/2000/2000_001/700001.phase"
                    ),
                }
            ],
        },
    )
    bindings_path = tmp_path / "bindings.json"
    bindings_hash = _write(
        bindings_path,
        {
            "schema_version": "eew.primary-development-phase-bindings/1",
            "source_terms_id": join.TERMS,
            "split_role": "development",
            "protected_access": False,
            "catalog_origin_margin_nanos": 0,
            "catalog": {
                "path": str(catalog_path),
                "sha256": catalog_hash,
                "receipt_path": str(catalog_receipt),
                "receipt_sha256": catalog_receipt_hash,
            },
            "phase_files": [
                {
                    "event_id": "700001",
                    "path": str(phase_path),
                    "sha256": phase_hash,
                    "receipt_path": str(phase_receipt),
                    "receipt_sha256": phase_receipt_hash,
                }
            ],
        },
    )
    pilot_path = tmp_path / "pilot.json"
    pilot_hash = _write(
        pilot_path,
        {
            "schema_version": "eew.qualified-count-candidate-development/2",
            "development_only": True,
            "protected_access": False,
            "phase_picking": False,
            "registered_experiment_run": False,
            "warning_capability": False,
            "scientific_detector_selection": False,
            "native_sample_rate_hz": 100,
            "input_pipeline_identity": "eew-core/qualified-count-detector-input/3",
            "receipt_sha256": catalog_receipt_hash,
            "intervals": [
                {
                    "interval_id": "block",
                    "start_unix_nanos": START,
                    "end_exclusive_unix_nanos": START + 200_000_000,
                }
            ],
            "streams": {"FDSN:CI_AAA_00_H_H_Z": _stream()},
        },
    )
    return argparse.Namespace(
        pilot_result=str(pilot_path),
        pilot_sha256=pilot_hash,
        phase_bindings=str(bindings_path),
        phase_bindings_sha256=bindings_hash,
    )


def test_exact_origin_offset_and_retained_provider_fields() -> None:
    event, references = join.parse_phase(HEADER + "\n" + ROW, "a" * 64)
    assert event.origin_unix_nanos == START + 3_000_000
    assert references[0].arrival_unix_nanos == START + 75_000_000
    assert references[0].onset_code == "i"
    assert references[0].provider_quality == "0.8"
    assert references[0].raw_row == ROW
    assert references[0].source_tuple() == ("CI", "AAA", "00", "HHZ")
    assert references[0].latitude_text == "34.0"
    _, blank = join.parse_phase(
        HEADER + "\n" + ROW.replace("HHZ 00", "HHZ --"), "a" * 64
    )
    assert blank[0].location == "" and blank[0].raw_location == "--"


def test_legacy_header_and_day_rollover_stay_exact() -> None:
    event, _ = join.parse_phase(HEADER.replace("eq l", "le"), "a" * 64)
    assert event.origin_unix_nanos == START + 3_000_000
    origin = join.origin_nanos("1999/12/31,23:59:59.999")
    assert origin + join.decimal_nanos("0.002") == START + 1_000_000
    assert join.decimal_nanos("-0.000000001") == -1
    assert join.decimal_nanos("1.0000000000000000000000000000000000") == 1_000_000_000


@pytest.mark.parametrize(
    "text",
    [
        "0.0000000001",
        "1.0000000000000000000000000000000001",
        "NaN",
        "1e2",
        "999999999999999999",
    ],
)
def test_timestamp_does_not_round_or_accept_unsupported_decimal(text: str) -> None:
    with pytest.raises(join.ReferenceJoinError):
        join.decimal_nanos(text)


@pytest.mark.parametrize(
    "text", ["2001/2/29,00:00:00", "2000/1/1,24:00:00", "2000/1/1,00:00:60"]
)
def test_invalid_utc_fields_fail_explicitly(text: str) -> None:
    with pytest.raises(join.ReferenceJoinError):
        join.origin_nanos(text)


def test_join_preserves_origin_revision_difference_and_warmup(tmp_path: Path) -> None:
    result = join.join(_inputs(tmp_path))
    assert result["evidence_class"] == join.HISTORICAL_EVIDENCE_CLASS
    assert result["prospective_metrics_eligible"] is False
    block = result["blocks"][0]
    assert block["missing_phase_event_ids"] == []
    rows = block["nominal_references_inside_requested_interval"]
    assert len(rows) == 2
    assert (
        rows[0]["reference_version"]["origin_relation"]
        == "origin_precision_or_revision_difference"
    )
    assert rows[0]["reference"]["arrival_unix_nanos"] == START + 75_000_000
    assert rows[0]["exposure"]["detectors"][0]["state"] == "detector_noise_warmup"
    assert rows[1]["exposure"]["detectors"][0]["phase"] == "quiet"
    assert rows[1]["exposure"]["detectors"][0]["characteristic_available"]
    assert rows[0]["reference_version"]["timing_uncertainty_seconds"] is None
    assert block["review_plan"]["reviewed_count"] == 0
    assert block["candidate_review_inventory"][0]["review_state"] == "unreviewed"
    assert not result["accuracy_or_false_pick_rate_assessed"]


@pytest.mark.parametrize(
    "tags",
    [
        {"evidence_class": "prospective"},
        {"evidence_class": "synthetic_fault_injection"},
        {"evidence_class": None},
        {"prospective_metrics_eligible": True},
    ],
)
def test_join_refuses_conflicting_class_before_counting_nested_exposure(
    tmp_path: Path, tags: dict[str, Any]
) -> None:
    args = _inputs(tmp_path)
    pilot_path = Path(args.pilot_result)
    pilot = json.loads(pilot_path.read_bytes())
    pilot["evidence_class"] = "historical_scientific_replay_without_latency_claim"
    pilot["streams"]["FDSN:CI_AAA_00_H_H_Z"]["frames"][0].update(tags)
    args.pilot_sha256 = _write(pilot_path, pilot)
    with pytest.raises(join.ReferenceJoinError, match="historical evidence provenance"):
        join.join(args)


def test_duplicate_class_cannot_hide_earlier_claim(tmp_path: Path) -> None:
    args = _inputs(tmp_path)
    pilot = Path(args.pilot_result)
    data = pilot.read_bytes().replace(
        b"{",
        b'{"evidence_class":"prospective","evidence_class":"historical_scientific_replay",',
        1,
    )
    pilot.write_bytes(data)
    args.pilot_sha256 = hashlib.sha256(data).hexdigest()
    with pytest.raises(join.ReferenceJoinError, match="duplicate artifact field"):
        join.join(args)


def test_exposure_distinguishes_dsp_health_missing_overlap_and_legacy() -> None:
    stream = _stream()
    schema = "eew.qualified-count-candidate-development/2"
    assert (
        join.point_exposure(stream, START + 10_000_000, schema)["state"] == "dsp_warmup"
    )
    assert (
        join.point_exposure(stream, START + 200_000_000, schema)["state"]
        == "no_observed_sample_interval"
    )
    stream["frames"][0]["eligibility"] = "excluded"
    assert (
        join.point_exposure(stream, START + 100_000_000, schema)["state"]
        == "health_excluded"
    )
    stream["frames"][0]["eligibility"] = "eligible"
    legacy = join.point_exposure(stream, START + 100_000_000, schema[:-1] + "1")
    assert legacy["detectors"][0]["state"] == "detector_observation_not_recorded"
    stream["frames"].append(stream["frames"][0].copy())
    assert (
        join.point_exposure(stream, START + 100_000_000, schema)["state"]
        == "ambiguous_observed_overlap"
    )


def test_overlapping_method_states_are_not_resolved_arbitrarily() -> None:
    stream = _stream()
    stream["frames"][0]["detector_observations"][0]["phases"]["quiet"] = [[8, 20]]
    with pytest.raises(join.ReferenceJoinError, match="contradictory phase"):
        join.point_exposure(
            stream, START + 80_000_000, "eew.qualified-count-candidate-development/2"
        )


def test_exact_channel_location_and_missing_phase_are_visible(tmp_path: Path) -> None:
    args = _inputs(tmp_path)
    pilot_path = Path(args.pilot_result)
    pilot = json.loads(pilot_path.read_bytes())
    stream = pilot["streams"].pop("FDSN:CI_AAA_00_H_H_Z")
    pilot["streams"]["FDSN:CI_AAA_10_H_H_Z"] = stream
    stream["input_bases"]["basis"]["canonical_source"] = "FDSN:CI_AAA_10_H_H_Z"
    stream["input_bases"]["basis"]["location"] = "10"
    args.pilot_sha256 = _write(pilot_path, pilot)
    block = join.join(args)["blocks"][0]
    assert block["nominal_references_inside_requested_interval"] == []
    assert block["events_without_exact_source_reference"] == ["700001"]
    bindings_path = Path(args.phase_bindings)
    bindings = json.loads(bindings_path.read_bytes())
    bindings["phase_files"] = []
    args.phase_bindings_sha256 = _write(bindings_path, bindings)
    block = join.join(args)["blocks"][0]
    assert block["missing_phase_event_ids"] == ["700001"]


def test_protected_binding_or_unbound_receipt_is_refused(tmp_path: Path) -> None:
    args = _inputs(tmp_path)
    bindings_path = Path(args.phase_bindings)
    bindings = json.loads(bindings_path.read_bytes())
    bindings["split_role"] = "protected"
    args.phase_bindings_sha256 = _write(bindings_path, bindings)
    with pytest.raises(join.ReferenceJoinError, match="development binding"):
        join.join(args)
    bindings["split_role"] = "development"
    bindings["phase_files"][0]["event_id"] = "700002"
    args.phase_bindings_sha256 = _write(bindings_path, bindings)
    with pytest.raises(join.ReferenceJoinError, match="event identity"):
        join.join(args)


def test_phase_content_change_is_refused_before_candidate_output(
    tmp_path: Path,
) -> None:
    args = _inputs(tmp_path)
    Path(tmp_path / "700001.phase").write_text(HEADER + "\n", encoding="utf-8")
    Path(args.pilot_result).unlink()
    with pytest.raises(join.ReferenceJoinError, match="content identity differs"):
        join.join(args)


def test_canonical_source_contradiction_is_rejected(tmp_path: Path) -> None:
    args = _inputs(tmp_path)
    path = Path(args.pilot_result)
    pilot = json.loads(path.read_bytes())
    pilot["streams"]["FDSN:CI_AAA_00_H_H_Z"]["input_bases"]["basis"]["channel"] = "HHN"
    args.pilot_sha256 = _write(path, pilot)
    with pytest.raises(join.ReferenceJoinError, match="canonical source"):
        join.join(args)


@pytest.mark.parametrize("status", [200, 404])
def test_retained_search_receipt_preserves_nested_event_and_http_status(
    tmp_path: Path, status: int
) -> None:
    args = _inputs(tmp_path)
    receipt_path = tmp_path / "phase-receipt.json"
    receipt = json.loads(receipt_path.read_bytes())
    received = receipt["objects"][0]
    received["event"] = {"event_id": received.pop("event_id")}
    received["status"] = status
    retained = {
        "plan": {
            "source_terms_id": receipt["source_terms_id"],
            "protected_access": receipt["protected_access"],
        },
        "results": [received],
    }
    receipt_hash = _write(receipt_path, retained)
    bindings_path = Path(args.phase_bindings)
    bindings = json.loads(bindings_path.read_bytes())
    bindings["phase_files"][0]["receipt_sha256"] = receipt_hash
    args.phase_bindings_sha256 = _write(bindings_path, bindings)
    if status == 200:
        result = join.join(args)
        assert result["phase_files"]["700001"]["retrieved_object"] == received
        assert (
            result["phase_files"]["700001"]["retrieval_receipt_sha256"] == receipt_hash
        )
    else:
        with pytest.raises(join.ReferenceJoinError, match="identity/status"):
            join.join(args)
