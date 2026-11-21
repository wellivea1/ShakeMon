"""Offline provider-reference/exposure joins; no picking or signal classification.

STP columns follow SCEDC's manual sections 4.5 and 6.9. Provider quality is
retained, not converted to seconds or a calibrated probability. Phase arrivals
always use their own header origin, including when the catalog snapshot differs.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import re
from dataclasses import asdict, dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

JsonObject = dict[str, Any]
PERIOD = 10_000_000
MAX_RESULT_BYTES = 16 * 1_048_576
MAX_PHASE_BYTES = 262_144
MAX_CATALOG_BYTES = 64 * 1_048_576
TERMS = "scedc-aws-direct-grant/2026-08-16"
HISTORICAL_EVIDENCE_CLASS = "historical_scientific_replay"
_LEGACY_EVIDENCE_CLASS = "historical_scientific_replay_without_latency_claim"
JOIN_SCHEMA = "eew.primary-development-reference-exposure-join/1"
INPUT_SCHEMAS = {
    "eew.qualified-count-candidate-development/1",
    "eew.qualified-count-candidate-development/2",
}


class ReferenceJoinError(ValueError):
    """An explicit identity, format, or exposure contradiction."""


def _require_historical_evidence(document: JsonObject) -> None:
    # Callers first establish the historical-only schema and development scope.
    # Released inputs may omit the tags. Explicit tags must agree at every row.
    pending: list[object] = [document]
    while pending:
        value = pending.pop()
        if isinstance(value, dict):
            if (
                "evidence_class" in value
                and value["evidence_class"]
                not in (HISTORICAL_EVIDENCE_CLASS, _LEGACY_EVIDENCE_CLASS)
            ) or value.get("prospective_metrics_eligible", False) is not False:
                raise ReferenceJoinError("conflicting historical evidence provenance")
            pending.extend(value.values())
        elif isinstance(value, list):
            pending.extend(value)


def _object(value: object, name: str) -> JsonObject:
    if not isinstance(value, dict) or not all(isinstance(key, str) for key in value):
        raise ReferenceJoinError(f"{name} must be an object")
    return value


def _list(value: object, name: str) -> list[Any]:
    if not isinstance(value, list):
        raise ReferenceJoinError(f"{name} must be an array")
    return value


def _integer(value: object, name: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool):
        raise ReferenceJoinError(f"{name} must be an integer")
    return value


def _string(value: object, name: str) -> str:
    if not isinstance(value, str) or not value:
        raise ReferenceJoinError(f"{name} must be a nonempty string")
    return value


def decimal_nanos(text: str) -> int:
    """Preserve signed decimal seconds exactly; never round a label timestamp."""
    if len(text) > 64 or not re.fullmatch(r"[+-]?\d+(?:\.\d+)?", text):
        raise ReferenceJoinError("invalid decimal time")
    negative = text.startswith("-")
    whole, _, fraction = text.lstrip("+-").partition(".")
    if any(digit != "0" for digit in fraction[9:]):
        raise ReferenceJoinError("time is below exact nanosecond resolution")
    scaled = int(whole) * 1_000_000_000 + int(fraction[:9].ljust(9, "0") or "0")
    if negative:
        scaled = -scaled
    if not -(2**63) <= scaled < 2**63:
        raise ReferenceJoinError("time is outside exact i64 nanoseconds")
    return int(scaled)


def origin_nanos(text: str) -> int:
    """Decode documented UTC calendar fields with integer nanoseconds."""
    match = re.fullmatch(
        r"(\d{4})/(\d{1,2})/(\d{1,2}),(\d{1,2}):(\d{1,2}):(\d{1,2}(?:\.\d+)?)",
        text,
    )
    if match is None:
        raise ReferenceJoinError("unsupported UTC origin format")
    fields = match.groups()
    second = decimal_nanos(fields[5])
    if not 0 <= second < 60_000_000_000:
        raise ReferenceJoinError("invalid or unsupported leap-second origin")
    try:
        year, month, day, hour, minute = (int(field) for field in fields[:5])
        value = datetime(year, month, day, hour, minute, tzinfo=UTC)
    except ValueError as error:
        raise ReferenceJoinError("invalid UTC calendar fields") from error
    epoch = value - datetime(1970, 1, 1, tzinfo=UTC)
    result = (epoch.days * 86_400 + epoch.seconds) * 1_000_000_000 + second
    if not -(2**63) <= result < 2**63:
        raise ReferenceJoinError("origin is outside i64 nanoseconds")
    return result


def _number(text: str) -> float:
    try:
        value = float(text)
    except ValueError as error:
        raise ReferenceJoinError("invalid metadata number") from error
    if len(text) > 64 or not math.isfinite(value):
        raise ReferenceJoinError("non-finite metadata number")
    return value


def _event_id(text: str) -> str:
    if not re.fullmatch(r"\d{1,24}", text):
        raise ReferenceJoinError("invalid event identity")
    return text


@dataclass(frozen=True)
class Event:
    """One original event row with its snapshot's own origin."""

    event_id: str
    origin_text: str
    origin_unix_nanos: int
    raw_row: str
    line_number: int
    fields: tuple[str, ...]


@dataclass(frozen=True)
class PhaseReference:
    """An uncertain provider phase row, separate from an inferred pick."""

    reference_id: str
    event_id: str
    network: str
    station: str
    channel: str
    location: str
    raw_location: str
    detailed_phase: str
    polarity: str
    onset_code: str
    provider_quality: str
    latitude_text: str
    longitude_text: str
    elevation_text: str
    epicentral_distance_text: str
    offset_seconds: str
    arrival_unix_nanos: int
    raw_row: str
    line_number: int

    def source_tuple(self) -> tuple[str, str, str, str]:
        """Only the documented blank location placeholder is normalized."""
        return self.network, self.station, self.location, self.channel


def parse_catalog(text: str) -> dict[str, Event]:
    """Read annual SCEDC rows without modeled arrival screening."""
    events: dict[str, Event] = {}
    for line_number, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        fields = line.split()
        if len(fields) != 13 or len(events) >= 500_000:
            raise ReferenceJoinError(f"invalid catalog row/bound at line {line_number}")
        identity = _event_id(fields[10])
        if identity in events:
            raise ReferenceJoinError("catalog repeats an event identity")
        for field in (fields[4], fields[6], fields[7], fields[8]):
            _number(field)
        if not -90 <= _number(fields[6]) <= 90 or not -180 <= _number(fields[7]) <= 180:
            raise ReferenceJoinError("catalog coordinates out of range")
        if not fields[11].isdigit() or not fields[12].isdigit():
            raise ReferenceJoinError("invalid catalog phase/trace count")
        origin = fields[0] + "," + fields[1]
        events[identity] = Event(
            identity, origin, origin_nanos(origin), line, line_number, tuple(fields)
        )
    return events


def parse_phase(text: str, file_sha256: str) -> tuple[Event, list[PhaseReference]]:
    """Read current or legacy STP headers and exact channel observations."""
    lines = [
        (index, line) for index, line in enumerate(text.splitlines(), 1) if line.strip()
    ]
    if not lines or len(lines) > 10_001:
        raise ReferenceJoinError("empty or overbound phase file")
    line_number, header = lines[0]
    fields = header.lstrip("#").split()
    if len(fields) not in {9, 10}:
        raise ReferenceJoinError("unsupported STP event header")
    origin_index = 3 if len(fields) == 10 else 2
    identity = _event_id(fields[0])
    for field in fields[origin_index + 1 : origin_index + 5]:
        _number(field)
    event = Event(
        identity,
        fields[origin_index],
        origin_nanos(fields[origin_index]),
        header,
        line_number,
        tuple(fields),
    )
    references = []
    for line_number, line in lines[1:]:
        fields = line.split()
        if len(fields) != 13:
            raise ReferenceJoinError(f"unsupported phase row at line {line_number}")
        network, station, channel, location = fields[:4]
        if not all(re.fullmatch(r"[A-Za-z0-9_-]{1,16}", value) for value in fields[:4]):
            raise ReferenceJoinError("invalid phase source identity")
        if len(channel) != 3:
            raise ReferenceJoinError("unsupported phase channel code")
        for field in (fields[4], fields[5], fields[6], fields[10], fields[11]):
            _number(field)
        if not -90 <= _number(fields[4]) <= 90 or not -180 <= _number(fields[5]) <= 180:
            raise ReferenceJoinError("phase coordinates out of range")
        if not 0 <= _number(fields[10]) <= 1:
            raise ReferenceJoinError("phase quality out of range")
        arrival = event.origin_unix_nanos + decimal_nanos(fields[12])
        if not -(2**63) <= arrival < 2**63:
            raise ReferenceJoinError("arrival time overflow")
        reference_id = hashlib.sha256(
            f"{file_sha256}:{line_number}".encode()
        ).hexdigest()
        references.append(
            PhaseReference(
                reference_id,
                identity,
                network,
                station,
                channel,
                "" if location == "--" else location,
                location,
                fields[7],
                fields[8],
                fields[9],
                fields[10],
                fields[4],
                fields[5],
                fields[6],
                fields[11],
                fields[12],
                arrival,
                line,
                line_number,
            )
        )
    return event, references


def _private(path: Path) -> Path:
    if not path.is_absolute() or path.is_symlink():
        raise ReferenceJoinError("inputs/output must be absolute private paths")
    resolved = path.resolve()
    if any((parent / ".git").exists() for parent in (resolved, *resolved.parents)):
        raise ReferenceJoinError("provider artifacts must stay outside Git")
    return resolved


def _read(path: Path, expected: str, maximum: int) -> bytes:
    path = _private(path)
    if not re.fullmatch(r"[0-9a-f]{64}", expected):
        raise ReferenceJoinError("invalid content identity")
    with path.open("rb") as handle:
        data = handle.read(maximum + 1)
    if len(data) > maximum or hashlib.sha256(data).hexdigest() != expected:
        raise ReferenceJoinError("artifact bound or content identity differs")
    return data


def _read_json(path: Path, expected: str, maximum: int) -> JsonObject:
    return _parse_artifact(_read(path, expected, maximum))


def _parse_artifact(data: bytes) -> JsonObject:
    def unique_object(pairs: list[tuple[str, Any]]) -> JsonObject:
        result: JsonObject = {}
        for name, value in pairs:
            if name in result:
                raise ReferenceJoinError(f"duplicate artifact field: {name}")
            result[name] = value
        return result

    return _object(
        json.loads(data, object_pairs_hook=unique_object),
        "artifact",
    )


def _contains(ranges: object, index: int, count: int) -> bool:
    previous = -1
    found = False
    for raw in _list(ranges, "observation ranges"):
        row = _list(raw, "observation range")
        if len(row) != 2:
            raise ReferenceJoinError("invalid observation range")
        first, end = (_integer(value, "range index") for value in row)
        if not 0 <= first < end <= count or first < previous:
            raise ReferenceJoinError("overlapping or invalid observation ranges")
        previous = end
        found |= first <= index < end
    return found


def point_exposure(stream: JsonObject, arrival: int, schema: str) -> JsonObject:
    """Join a nominal provider point to recorded sample intervals, not pick truth."""
    covered = []
    for raw_frame in _list(stream.get("frames"), "frames"):
        frame = _object(raw_frame, "frame")
        start = _integer(frame.get("start_unix_nanos"), "frame start")
        end = _integer(frame.get("end_exclusive_unix_nanos"), "frame end")
        count = _integer(frame.get("sample_count"), "frame count")
        if count <= 0 or end - start != count * PERIOD:
            raise ReferenceJoinError("invalid native frame grid")
        if start <= arrival < end:
            covered.append(frame)
    if not covered:
        return {"state": "no_observed_sample_interval", "detectors": []}
    if len(covered) != 1:
        return {
            "state": "ambiguous_observed_overlap",
            "detectors": [],
            "frame_ordinals": [frame["frame_ordinal"] for frame in covered],
        }
    frame = covered[0]
    count = _integer(frame["sample_count"], "frame count")
    index = (arrival - _integer(frame["start_unix_nanos"], "frame start")) // PERIOD
    valid_from = _object(frame.get("validity"), "validity").get(
        "valid_from_sample_index"
    )
    state = "offered"
    if valid_from is None or index < _integer(valid_from, "valid from"):
        state = "dsp_warmup"
    elif frame.get("eligibility") == "excluded":
        state = "health_excluded"
    methods = _list(stream.get("methods"), "methods")
    observations = frame.get("detector_observations")
    detectors = []
    for method_index, raw_method in enumerate(methods):
        method = _object(raw_method, "method")
        record: JsonObject = {
            "detector": method["detector"],
            "state": state,
            "phase": None,
            "characteristic_available": None,
        }
        if state == "offered":
            if schema.endswith("/1"):
                record["state"] = "detector_observation_not_recorded"
            else:
                rows = _list(observations, "detector observations")
                if len(rows) != len(methods):
                    raise ReferenceJoinError("observation/method count differs")
                row = _object(rows[method_index], "detector observation")
                phases = _object(row.get("phases"), "phases")
                observed = [
                    name
                    for name, ranges in phases.items()
                    if _contains(ranges, index, count)
                ]
                if len(observed) != 1 or observed[0] not in {
                    "warmup",
                    "quiet",
                    "triggered",
                    "debounce",
                }:
                    raise ReferenceJoinError(
                        "offered sample has contradictory phase ranges"
                    )
                available = not _contains(
                    row.get("characteristic_unavailable"), index, count
                )
                record.update(
                    {
                        "phase": observed[0],
                        "characteristic_available": available,
                        "noise_updated": _contains(
                            row.get("noise_updates"), index, count
                        ),
                    }
                )
                if observed[0] == "warmup":
                    record["state"] = "detector_noise_warmup"
                elif not available:
                    record["state"] = "characteristic_unavailable"
        detectors.append(record)
    return {
        "state": state,
        "frame_ordinal": frame["frame_ordinal"],
        "sample_interval_index": index,
        "state_epoch": frame["state_epoch"],
        "basis_sha256": frame["basis_sha256"],
        "eligibility": frame["eligibility"],
        "source_ownership": frame["source_ownership"],
        "detectors": detectors,
    }


def _source_tuple(stream: JsonObject, canonical: str) -> tuple[str, str, str, str]:
    identities = set()
    for raw in _object(stream.get("input_bases"), "input bases").values():
        basis = _object(raw, "input basis")
        if basis.get("canonical_source") != canonical:
            raise ReferenceJoinError("input basis source differs")
        identity = tuple(
            _string(basis.get(key), key) for key in ("network", "station", "channel")
        )
        location = basis.get("location")
        if not isinstance(location, str):
            raise ReferenceJoinError("invalid source location")
        channel = identity[2]
        if len(channel) != 3 or canonical != (
            f"FDSN:{identity[0]}_{identity[1]}_{location}_"
            f"{channel[0]}_{channel[1]}_{channel[2]}"
        ):
            raise ReferenceJoinError("canonical source and basis fields differ")
        identities.add((identity[0], identity[1], location, identity[2]))
    if len(identities) != 1:
        raise ReferenceJoinError("stream has ambiguous source identity")
    return next(iter(identities))


def _receipt_object(receipt: JsonObject, identity: str) -> JsonObject:
    rows = receipt.get("objects", receipt.get("results", [receipt]))
    matches = [
        row
        for row in _list(rows, "receipt objects")
        if isinstance(row, dict)
        and row.get("sha256", row.get("content_sha256")) == identity
    ]
    if len(matches) != 1:
        raise ReferenceJoinError("artifact has missing/ambiguous retrieval provenance")
    return _object(matches[0], "retrieved object")


def join(args: argparse.Namespace) -> JsonObject:
    """Retain reference completeness gaps and a census review plan without metrics."""
    bindings = _read_json(
        Path(args.phase_bindings), args.phase_bindings_sha256, 1_048_576
    )
    if (
        bindings.get("schema_version") != "eew.primary-development-phase-bindings/1"
        or bindings.get("split_role") != "development"
        or bindings.get("source_terms_id") != TERMS
        or bindings.get("protected_access") is not False
    ):
        raise ReferenceJoinError("a permitted development binding is required")
    _require_historical_evidence(bindings)
    catalog_spec = _object(bindings.get("catalog"), "catalog binding")
    catalog_hash = _string(catalog_spec.get("sha256"), "catalog identity")
    catalog = parse_catalog(
        _read(Path(catalog_spec["path"]), catalog_hash, MAX_CATALOG_BYTES).decode(
            "utf-8"
        )
    )
    catalog_receipt = _read_json(
        Path(catalog_spec["receipt_path"]),
        catalog_spec["receipt_sha256"],
        4 * 1_048_576,
    )
    catalog_object = _receipt_object(catalog_receipt, catalog_hash)
    if catalog_object.get("source_terms_id") != TERMS:
        raise ReferenceJoinError("catalog terms differ")
    phase_files: dict[str, JsonObject] = {}
    references: list[PhaseReference] = []
    phase_specs = _list(bindings.get("phase_files"), "phase bindings")
    if len(phase_specs) > 128:
        raise ReferenceJoinError("phase file bound exceeded")
    for raw in phase_specs:
        spec = _object(raw, "phase binding")
        phase_hash = _string(spec.get("sha256"), "phase identity")
        event, rows = parse_phase(
            _read(Path(spec["path"]), phase_hash, MAX_PHASE_BYTES).decode("utf-8"),
            phase_hash,
        )
        if event.event_id != spec.get("event_id") or event.event_id in phase_files:
            raise ReferenceJoinError(
                "phase binding repeats/disagrees with event identity"
            )
        receipt = _read_json(
            Path(spec["receipt_path"]), spec["receipt_sha256"], 4 * 1_048_576
        )
        scope = _object(receipt.get("plan", receipt), "phase receipt scope")
        if (
            scope.get("source_terms_id") != TERMS
            or scope.get("protected_access") is not False
        ):
            raise ReferenceJoinError("phase receipt terms/split differ")
        received = _receipt_object(receipt, phase_hash)
        received_event = received.get("event_id")
        if received_event is None:
            received_event = _object(received.get("event"), "retrieved event").get(
                "event_id"
            )
        if received_event != event.event_id or received.get("status") not in {
            "retrieved",
            200,
        }:
            raise ReferenceJoinError("phase retrieval identity/status differs")
        origin_date = datetime.strptime(event.origin_text.split(",", 1)[0], "%Y/%m/%d")
        expected_key = (
            f"event_phases/{origin_date.year}/{origin_date.strftime('%Y_%j')}/"
            f"{event.event_id}.phase"
        )
        if received.get("key") != expected_key or received.get("url") != (
            "https://scedc-pds.s3.us-west-2.amazonaws.com/" + expected_key
        ):
            raise ReferenceJoinError("phase provider key/URL differs")
        catalog_event = catalog.get(event.event_id)
        relation = "missing_catalog_event"
        if catalog_event is not None:
            relation = (
                "exact_origin_agreement"
                if catalog_event.origin_unix_nanos == event.origin_unix_nanos
                else "origin_precision_or_revision_difference"
            )
        phase_files[event.event_id] = {
            "phase_file_sha256": phase_hash,
            "phase_event": asdict(event),
            "catalog_event": asdict(catalog_event)
            if catalog_event is not None
            else None,
            "origin_relation": relation,
            "retrieval_receipt_sha256": spec["receipt_sha256"],
            "retrieved_object": received,
            "reference_rows": len(rows),
            "mode_or_analyst": None,
            "timing_uncertainty_seconds": None,
        }
        references.extend(rows)
    # Label bindings and parsing are complete before candidate output is opened.
    pilot = _read_json(Path(args.pilot_result), args.pilot_sha256, MAX_RESULT_BYTES)
    schema = _string(pilot.get("schema_version"), "pilot schema")
    if (
        schema not in INPUT_SCHEMAS
        or pilot.get("development_only") is not True
        or pilot.get("protected_access") is not False
        or pilot.get("phase_picking") is not False
        or pilot.get("registered_experiment_run") is not False
        or pilot.get("warning_capability") is not False
        or pilot.get("scientific_detector_selection") is not False
        or pilot.get("input_pipeline_identity")
        != "eew-core/qualified-count-detector-input/3"
        or pilot.get("native_sample_rate_hz") != 100
        or pilot.get("receipt_sha256") != catalog_spec["receipt_sha256"]
    ):
        raise ReferenceJoinError("pilot scope/receipt differs")
    _require_historical_evidence(pilot)
    intervals = [
        _object(row, "interval") for row in _list(pilot.get("intervals"), "intervals")
    ]
    source_streams = _object(pilot.get("streams"), "streams")
    margin = _integer(
        bindings.get("catalog_origin_margin_nanos"), "catalog search margin"
    )
    if not 0 <= margin <= 86_400_000_000_000:
        raise ReferenceJoinError("catalog search margin out of bounds")
    blocks = []
    for interval in intervals:
        start = _integer(interval.get("start_unix_nanos"), "interval start")
        end = _integer(interval.get("end_exclusive_unix_nanos"), "interval end")
        if start >= end:
            raise ReferenceJoinError("empty/reversed interval")
        origin_events = [
            event
            for event in catalog.values()
            if start - margin <= event.origin_unix_nanos < end
        ]
        for canonical, raw_stream in source_streams.items():
            stream = _object(raw_stream, "stream")
            source = _source_tuple(stream, canonical)
            joined = []
            for reference in references:
                if (
                    reference.source_tuple() == source
                    and start <= reference.arrival_unix_nanos < end
                ):
                    joined.append(
                        {
                            "reference": asdict(reference),
                            "reference_version": phase_files[reference.event_id],
                            "exposure": point_exposure(
                                stream, reference.arrival_unix_nanos, schema
                            ),
                        }
                    )
            candidates = []
            for raw_method in _list(stream.get("methods"), "methods"):
                method = _object(raw_method, "method")
                if method.get("threshold_basis") != "unselected":
                    raise ReferenceJoinError(
                        "this pilot join requires unselected methods"
                    )
                for index, raw_candidate in enumerate(
                    _list(method.get("candidates"), "candidates")
                ):
                    candidate = _object(raw_candidate, "candidate")
                    emission = _integer(
                        candidate.get("latest_sample_used_unix_nanos"),
                        "candidate emission",
                    )
                    if start <= emission < end:
                        candidates.append(
                            {
                                "detector": method["detector"],
                                "candidate_ordinal": index,
                                "candidate": candidate,
                                "review_state": "unreviewed",
                                "reference_matching": "not_performed",
                            }
                        )
            blocks.append(
                {
                    "interval": interval,
                    "canonical_source": canonical,
                    "source_tuple": source,
                    "catalog_events_in_origin_search": [
                        asdict(event) for event in origin_events
                    ],
                    "missing_phase_event_ids": [
                        event.event_id
                        for event in origin_events
                        if event.event_id not in phase_files
                    ],
                    "events_without_exact_source_reference": [
                        event.event_id
                        for event in origin_events
                        if event.event_id in phase_files
                        and not any(
                            row.event_id == event.event_id
                            and row.source_tuple() == source
                            for row in references
                        )
                    ],
                    "reference_completeness": (
                        "unknown; bounded origin search and incomplete provider catalog"
                    ),
                    "nominal_references_inside_requested_interval": joined,
                    "candidate_review_inventory": candidates,
                    "review_plan": {
                        "strategy": "census of this bounded pilot",
                        "planned_count": len(candidates),
                        "reviewed_count": 0,
                        "actual_sampling_fraction": 0,
                        "responsible": "maintainer-designated reviewers; none recorded",
                        "categories": [
                            "confirmed_false",
                            "likely_uncataloged_seismic",
                            "unresolved",
                        ],
                        "independent_or_human_review_completed": False,
                    },
                }
            )
    return {
        "schema_version": JOIN_SCHEMA,
        "evidence_class": HISTORICAL_EVIDENCE_CLASS,
        "prospective_metrics_eligible": False,
        "development_only": True,
        "non_authoritative_tooling": True,
        "pilot_sha256": args.pilot_sha256,
        "phase_bindings_sha256": args.phase_bindings_sha256,
        "catalog_sha256": catalog_hash,
        "source_terms_id": TERMS,
        "phase_files": phase_files,
        "blocks": blocks,
        "network_access": False,
        "protected_access": False,
        "phase_picking": False,
        "public_redistribution_authorized": False,
        "scientific_detector_selection": False,
        "accuracy_or_false_pick_rate_assessed": False,
        "observation_boundary": (
            "post-step state at the sample-interval start; nominal points do not "
            "establish availability over reference uncertainty"
        ),
        "interpretation": (
            "nominal provider points joined to recorded sample/observation "
            "intervals; uncertainty remains unknown"
        ),
    }


def main() -> int:
    """Write a fresh private development join from hash-bound inputs."""
    parser = argparse.ArgumentParser(description=__doc__)
    for name in (
        "pilot-result",
        "pilot-sha256",
        "phase-bindings",
        "phase-bindings-sha256",
        "output",
    ):
        parser.add_argument("--" + name, required=True)
    args = parser.parse_args()
    output = _private(Path(args.output))
    if output.exists() or not output.parent.is_dir():
        raise ReferenceJoinError("output must be new under an existing private parent")
    result = join(args)
    encoded = (json.dumps(result, indent=2, allow_nan=False) + "\n").encode()
    if len(encoded) > MAX_RESULT_BYTES:
        raise ReferenceJoinError("joined result exceeds byte bound")
    with output.open("xb") as handle:
        handle.write(encoded)
    print(
        json.dumps(
            {
                "schema_version": result["schema_version"],
                "evidence_class": result["evidence_class"],
                "prospective_metrics_eligible": result["prospective_metrics_eligible"],
                "blocks": len(result["blocks"]),
                "sha256": hashlib.sha256(encoded).hexdigest(),
            }
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
