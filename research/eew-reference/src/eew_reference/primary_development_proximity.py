"""Bounded nominal-reference proximity bookkeeping for unselected candidates.

This consumes the existing private reference/exposure join. It does not infer
phase, label unmatched candidates, calibrate clocks or select a detector.
"""

from __future__ import annotations

import argparse
import hashlib
import json
from itertools import pairwise
from pathlib import Path

from . import primary_development_join as reference

CRITERIA_SCHEMA = "eew.primary-development-candidate-proximity-criteria/1"
RESULT_SCHEMA = "eew.primary-development-candidate-proximity/1"
MAX_CANDIDATES = 4096
MAX_REFERENCES = 128
MAX_BLOCKS = 64
MAX_METHODS = 8
MAX_CRITERIA_BYTES = 65_536


def _nanos(value: object, name: str) -> int:
    result = reference._integer(value, name)
    if not -(2**63) <= result < 2**63:
        raise reference.ReferenceJoinError(f"{name} exceeds i64 nanoseconds")
    return result


def _criteria(criteria: reference.JsonObject) -> tuple[int, int, int]:
    required = {
        "schema_version": CRITERIA_SCHEMA,
        "source_terms_id": reference.TERMS,
        "development_only": True,
        "protected_access": False,
        "reference_phase_codes": ["P"],
        "candidate_clock": "first_crossing_unix_nanos",
        "assignment": "chronological_reference_then_first_candidate",
        "reference_rule": "offered_with_recorded_characteristic",
        "unknown_uncertainty": "nominal_proximity_only",
    }
    for name, expected in required.items():
        value = criteria.get(name)
        if value != expected or type(value) is not type(expected):
            raise reference.ReferenceJoinError(
                f"unsupported proximity criterion: {name}"
            )
    bounds = tuple(
        _nanos(criteria.get(name), name)
        for name in (
            "early_nanos",
            "late_nanos",
            "confirmation_allowance_nanos",
        )
    )
    if any(not 0 <= value <= 10_000_000_000 for value in bounds):
        raise reference.ReferenceJoinError(
            "proximity/confirmation allowance exceeds bound"
        )
    return bounds[0], bounds[1], bounds[2]


def _block(
    block: reference.JsonObject, early: int, late: int, allowance: int
) -> reference.JsonObject:
    interval = reference._object(block.get("interval"), "interval")
    start = _nanos(interval.get("start_unix_nanos"), "interval start")
    end = _nanos(interval.get("end_exclusive_unix_nanos"), "interval end")
    if start >= end:
        raise reference.ReferenceJoinError("empty/reversed requested interval")
    source = reference._list(block.get("source_tuple"), "source tuple")
    canonical = reference._string(block.get("canonical_source"), "canonical source")
    if len(source) != 4 or not all(isinstance(value, str) for value in source):
        raise reference.ReferenceJoinError("invalid source tuple")
    candidates: dict[str, list[reference.JsonObject]] = {}
    identities: set[tuple[str, int]] = set()
    for raw in reference._list(block.get("candidate_review_inventory"), "candidates"):
        row = reference._object(raw, "candidate row")
        detector = reference._string(row.get("detector"), "detector")
        ordinal = reference._integer(row.get("candidate_ordinal"), "candidate ordinal")
        candidate_identity = detector, ordinal
        if (
            ordinal < 0
            or candidate_identity in identities
            or row.get("review_state") != "unreviewed"
        ):
            raise reference.ReferenceJoinError(
                "duplicate, invalid or already reviewed candidate"
            )
        identities.add(candidate_identity)
        candidate = reference._object(row.get("candidate"), "candidate")
        crossing = _nanos(candidate.get("first_crossing_unix_nanos"), "first crossing")
        emission = _nanos(candidate.get("latest_sample_used_unix_nanos"), "emission")
        if emission < crossing or not start <= emission < end:
            raise reference.ReferenceJoinError(
                "candidate clocks contradict requested emission"
            )
        wait = emission - crossing
        candidates.setdefault(detector, []).append(
            {
                "candidate_ordinal": ordinal,
                "candidate": candidate,
                "first_crossing_unix_nanos": crossing,
                "latest_sample_used_unix_nanos": emission,
                "confirmation_wait_nanos": wait,
                "confirmation_allowance_exceeded": wait > allowance,
                "review_state": "unreviewed",
                "assigned_reference_id": None,
            }
        )
    if len(candidates) > MAX_METHODS:
        raise reference.ReferenceJoinError("method inventory exceeds bound")
    references = []
    reference_ids: set[str] = set()
    for raw in reference._list(
        block.get("nominal_references_inside_requested_interval"), "references"
    ):
        row = reference._object(raw, "reference row")
        phase = reference._object(row.get("reference"), "phase reference")
        identity = reference._string(phase.get("reference_id"), "reference identity")
        arrival = _nanos(phase.get("arrival_unix_nanos"), "reference arrival")
        if identity in reference_ids or not start <= arrival < end:
            raise reference.ReferenceJoinError("duplicate or out-of-interval reference")
        reference_ids.add(identity)
        if [
            phase.get(name) for name in ("network", "station", "location", "channel")
        ] != source:
            raise reference.ReferenceJoinError(
                "reference source differs from its block"
            )
        exposure = reference._object(row.get("exposure"), "reference exposure")
        method_ids: set[str] = set()
        for raw_method in reference._list(
            exposure.get("detectors"), "detector exposure"
        ):
            method = reference._object(raw_method, "method exposure")
            detector = reference._string(method.get("detector"), "exposure detector")
            if detector in method_ids:
                raise reference.ReferenceJoinError("duplicate method exposure")
            method_ids.add(detector)
            candidates.setdefault(detector, [])
            if len(candidates) > MAX_METHODS:
                raise reference.ReferenceJoinError("method inventory exceeds bound")
        references.append(row)
    references.sort(
        key=lambda row: (
            row["reference"]["arrival_unix_nanos"],
            row["reference"]["reference_id"],
        )
    )
    methods = []
    for detector, rows in sorted(candidates.items()):
        rows.sort(
            key=lambda row: (row["first_crossing_unix_nanos"], row["candidate_ordinal"])
        )
        windows: list[tuple[int, int, str]] = []
        reference_rows = []
        pairs = []
        for row in references:
            phase = row["reference"]
            identity = phase["reference_id"]
            arrival = phase["arrival_unix_nanos"]
            exposure = row["exposure"]
            nominal_method = next(
                (
                    item
                    for item in exposure["detectors"]
                    if item["detector"] == detector
                ),
                None,
            )
            reason = None
            if phase.get("detailed_phase") != "P":
                reason = "unsupported_detailed_phase"
            elif arrival - early < start or arrival + late >= end:
                reason = "proximity_window_outside_requested_interval"
            elif (
                exposure.get("state") != "offered"
                or nominal_method is None
                or nominal_method.get("state") != "offered"
                or nominal_method.get("characteristic_available") is not True
            ):
                reason = "nominal_method_observation_unavailable"
            assigned = None
            if reason is None:
                windows.append((arrival - early, arrival + late, identity))
                assigned = next(
                    (
                        item
                        for item in rows
                        if item["assigned_reference_id"] is None
                        and start <= item["first_crossing_unix_nanos"] < end
                        and arrival - early
                        <= item["first_crossing_unix_nanos"]
                        <= arrival + late
                    ),
                    None,
                )
                if assigned is not None:
                    assigned["assigned_reference_id"] = identity
                    pairs.append(
                        {
                            "reference_id": identity,
                            "candidate_ordinal": assigned["candidate_ordinal"],
                            "crossing_minus_nominal_reference_nanos": assigned[
                                "first_crossing_unix_nanos"
                            ]
                            - arrival,
                            "emission_minus_nominal_reference_nanos": assigned[
                                "latest_sample_used_unix_nanos"
                            ]
                            - arrival,
                        }
                    )
            reference_rows.append(
                {
                    "input_reference": row,
                    "exclusion_reason": reason,
                    "assigned_candidate_ordinal": assigned["candidate_ordinal"]
                    if assigned is not None
                    else None,
                }
            )
        for row in rows:
            row["compatible_reference_ids"] = [
                identity
                for lower, upper, identity in windows
                if lower <= row["first_crossing_unix_nanos"] <= upper
            ]
            row["proximity_state"] = (
                "assigned_nominal_proximity"
                if row["assigned_reference_id"] is not None
                else "first_crossing_outside_requested_interval"
                if not start <= row["first_crossing_unix_nanos"] < end
                else "additional_temporally_compatible_candidate"
                if row["compatible_reference_ids"]
                else "no_admitted_proximity_window"
            )
        methods.append(
            {
                "detector": detector,
                "candidate_count": len(rows),
                "admitted_nominal_reference_count": len(windows),
                "nominal_proximity_pair_count": len(pairs),
                "confirmation_allowance_exceeded_count": sum(
                    row["confirmation_allowance_exceeded"] for row in rows
                ),
                "pairs": pairs,
                "references": reference_rows,
                "candidates": rows,
            }
        )
    return {"canonical_source": canonical, "interval": interval, "methods": methods}


def proximity(
    joined: reference.JsonObject, criteria: reference.JsonObject
) -> reference.JsonObject:
    """Assign nominal proximity without modifying inputs or inferring pick truth."""
    early, late, allowance = _criteria(criteria)
    if (
        joined.get("schema_version") != reference.JOIN_SCHEMA
        or joined.get("source_terms_id") != reference.TERMS
        or joined.get("development_only") is not True
        or joined.get("non_authoritative_tooling") is not True
        or any(
            joined.get(name) is not False
            for name in (
                "protected_access",
                "phase_picking",
                "scientific_detector_selection",
                "accuracy_or_false_pick_rate_assessed",
            )
        )
    ):
        raise reference.ReferenceJoinError(
            "permitted unselected development join required"
        )
    reference._require_historical_evidence(joined)
    blocks = [
        reference._object(row, "block")
        for row in reference._list(joined.get("blocks"), "blocks")
    ]
    candidate_count = sum(
        len(reference._list(row.get("candidate_review_inventory"), "candidates"))
        for row in blocks
    )
    reference_count = sum(
        len(
            reference._list(
                row.get("nominal_references_inside_requested_interval"), "references"
            )
        )
        for row in blocks
    )
    if (
        len(blocks) > MAX_BLOCKS
        or candidate_count > MAX_CANDIDATES
        or reference_count > MAX_REFERENCES
    ):
        raise reference.ReferenceJoinError("bounded proximity population exceeded")
    spans: dict[str, list[tuple[int, int]]] = {}
    for row in blocks:
        source = reference._string(row.get("canonical_source"), "canonical source")
        interval = reference._object(row.get("interval"), "interval")
        start = _nanos(interval.get("start_unix_nanos"), "interval start")
        end = _nanos(interval.get("end_exclusive_unix_nanos"), "interval end")
        spans.setdefault(source, []).append((start, end))
    for intervals in spans.values():
        intervals.sort()
        if any(right[0] < left[1] for left, right in pairwise(intervals)):
            raise reference.ReferenceJoinError("overlapping source/interval blocks")
    return {
        "schema_version": RESULT_SCHEMA,
        "evidence_class": reference.HISTORICAL_EVIDENCE_CLASS,
        "prospective_metrics_eligible": False,
        "development_only": True,
        "non_authoritative_tooling": True,
        "source_terms_id": reference.TERMS,
        "candidate_count": candidate_count,
        "reference_count": reference_count,
        "blocks": [_block(row, early, late, allowance) for row in blocks],
        "reviewed_count": 0,
        "actual_review_sampling_fraction": 0,
        "reference_uncertainty_calibrated": False,
        "window_observability_over_reference_uncertainty_established": False,
        "accuracy_or_false_pick_rate_assessed": False,
        "phase_picking": False,
        "scientific_detector_selection": False,
        "latency_qualified": False,
        "warning_capability": False,
        "protected_access": False,
        "network_access": False,
        "interpretation": (
            "nominal temporal proximity only; all candidates remain unreviewed"
        ),
    }


def main() -> int:
    """Write a fresh bounded private result from independently hash-bound inputs."""
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("join-result", "join-sha256", "criteria", "criteria-sha256", "output"):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    output = reference._private(Path(args.output))
    if output.exists() or not output.parent.is_dir():
        raise reference.ReferenceJoinError(
            "output must be new under an existing private parent"
        )
    criteria = reference._read_json(
        Path(args.criteria), args.criteria_sha256, MAX_CRITERIA_BYTES
    )
    joined = reference._read_json(
        Path(args.join_result), args.join_sha256, reference.MAX_RESULT_BYTES
    )
    result = proximity(joined, criteria)
    result.update(
        {"join_sha256": args.join_sha256, "criteria_sha256": args.criteria_sha256}
    )
    encoded = (json.dumps(result, indent=2, allow_nan=False) + "\n").encode()
    if len(encoded) > reference.MAX_RESULT_BYTES:
        raise reference.ReferenceJoinError("proximity result exceeds byte bound")
    with output.open("xb") as handle:
        handle.write(encoded)
    print(
        json.dumps(
            {
                "schema_version": RESULT_SCHEMA,
                "evidence_class": result["evidence_class"],
                "prospective_metrics_eligible": result["prospective_metrics_eligible"],
                "candidate_count": result["candidate_count"],
                "sha256": hashlib.sha256(encoded).hexdigest(),
            }
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
