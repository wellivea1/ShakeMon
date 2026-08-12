"""Validate versioned provider-audit observations and their safety invariants."""

from __future__ import annotations

import ipaddress
import json
import re
import sys
from datetime import datetime
from itertools import pairwise
from pathlib import Path
from typing import cast

SCHEMA_VERSION = "eew.provider-audit-observation/1"
ATTEMPT_SCHEMA_VERSION = "eew.provider-audit-attempt/1"
PROTOCOL_VERSION = "eew.provider-audit-protocol/1"
SHA256_PATTERN = re.compile(r"^[0-9a-f]{64}$")
GIT_COMMIT_PATTERN = re.compile(r"^[0-9a-f]{40}$")
AUDIT_FILE_PATTERN = "*-provider-audit-observation.json"
ATTEMPT_FILE_PATTERN = "*-provider-audit-attempt.json"


def _object(
    parent: dict[str, object], key: str, path: str, failures: list[str]
) -> dict[str, object] | None:
    value = parent.get(key)
    if not isinstance(value, dict):
        failures.append(f"{path}.{key}: expected object")
        return None
    return cast(dict[str, object], value)


def _string(parent: dict[str, object], key: str, path: str, failures: list[str]) -> str | None:
    value = parent.get(key)
    if not isinstance(value, str) or not value:
        failures.append(f"{path}.{key}: expected non-empty string")
        return None
    return value


def _integer(parent: dict[str, object], key: str, path: str, failures: list[str]) -> int | None:
    value = parent.get(key)
    if type(value) is not int:
        failures.append(f"{path}.{key}: expected integer")
        return None
    return value


def _boolean(parent: dict[str, object], key: str, path: str, failures: list[str]) -> bool | None:
    value = parent.get(key)
    if type(value) is not bool:
        failures.append(f"{path}.{key}: expected boolean")
        return None
    return value


def _exact_keys(
    value: dict[str, object], expected: set[str], path: str, failures: list[str]
) -> None:
    missing = sorted(expected - value.keys())
    extra = sorted(value.keys() - expected)
    if missing:
        failures.append(f"{path}: missing keys {missing}")
    if extra:
        failures.append(f"{path}: unexpected keys {extra}")


def _expect(value: object, expected: object, path: str, failures: list[str]) -> None:
    if value != expected:
        failures.append(f"{path}: expected {expected!r}, observed {value!r}")


def _timestamp(value: str | None, path: str, failures: list[str]) -> datetime | None:
    if value is None:
        return None
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        failures.append(f"{path}: expected RFC 3339 timestamp")
        return None
    if parsed.tzinfo is None:
        failures.append(f"{path}: timestamp must include UTC offset")
        return None
    return parsed


def _sha256(value: str | None, path: str, failures: list[str]) -> None:
    if value is not None and SHA256_PATTERN.fullmatch(value) is None:
        failures.append(f"{path}: expected lowercase SHA-256")


def validate_observation(value: object) -> list[str]:
    """Return stable diagnostics for an invalid provider-audit observation."""
    failures: list[str] = []
    if not isinstance(value, dict):
        return ["$: expected object"]
    root = cast(dict[str, object], value)
    _exact_keys(
        root,
        {
            "schema_version",
            "protocol_version",
            "audit_id",
            "evidence_class",
            "observation_mode",
            "terms",
            "provider",
            "registered_limits",
            "started_at_utc",
            "completed_at_utc",
            "duration_monotonic_ns",
            "hello",
            "packets",
            "continuity",
            "data_age",
            "stream_inventory",
            "retention",
            "qualification",
        },
        "$",
        failures,
    )
    _expect(root.get("schema_version"), SCHEMA_VERSION, "$.schema_version", failures)
    _expect(root.get("protocol_version"), PROTOCOL_VERSION, "$.protocol_version", failures)
    _expect(root.get("evidence_class"), "component_only", "$.evidence_class", failures)
    _expect(
        root.get("observation_mode"),
        "live_provider_preflight",
        "$.observation_mode",
        failures,
    )
    audit_id = _string(root, "audit_id", "$", failures)
    if audit_id is not None and not audit_id.startswith("iteration-0-"):
        failures.append("$.audit_id: expected Iteration 0 identity")

    terms = _object(root, "terms", "$", failures)
    if terms is not None:
        term_keys = {
            "reviewed_at_utc_date",
            "access_verdict",
            "local_retention_verdict",
            "redistribution_verdict",
            "service_terms_url",
            "service_documentation_url",
            "network_access_url",
            "network_registry_url",
            "citation_url",
        }
        _exact_keys(terms, term_keys, "$.terms", failures)
        _expect(
            terms.get("access_verdict"),
            "permitted_with_conditions",
            "$.terms.access_verdict",
            failures,
        )
        _expect(
            terms.get("local_retention_verdict"),
            "not_exercised",
            "$.terms.local_retention_verdict",
            failures,
        )
        _expect(
            terms.get("redistribution_verdict"),
            "not_authorized_for_repository",
            "$.terms.redistribution_verdict",
            failures,
        )
        for key in term_keys - {
            "reviewed_at_utc_date",
            "access_verdict",
            "local_retention_verdict",
            "redistribution_verdict",
        }:
            url = _string(terms, key, "$.terms", failures)
            if url is not None and not url.startswith("https://"):
                failures.append(f"$.terms.{key}: expected HTTPS source URL")

    provider = _object(root, "provider", "$", failures)
    if provider is not None:
        _exact_keys(
            provider,
            {
                "name",
                "host",
                "port",
                "transport_security",
                "seedlink_protocol",
                "endpoint_ip_observed",
            },
            "$.provider",
            failures,
        )
        _expect(provider.get("host"), "rtserve.earthscope.org", "$.provider.host", failures)
        _expect(provider.get("port"), 18000, "$.provider.port", failures)
        _expect(provider.get("seedlink_protocol"), "4.0", "$.provider.seedlink_protocol", failures)
        _expect(
            provider.get("transport_security"),
            "none_public_data_preflight_only",
            "$.provider.transport_security",
            failures,
        )
        address = _string(provider, "endpoint_ip_observed", "$.provider", failures)
        if address is not None:
            try:
                ipaddress.ip_address(address)
            except ValueError:
                failures.append("$.provider.endpoint_ip_observed: expected IP address")

    limits = _object(root, "registered_limits", "$", failures)
    maximum_packets = 0
    maximum_payload = 0
    if limits is not None:
        _exact_keys(
            limits,
            {
                "concurrent_connections",
                "heartbeat_sent",
                "maximum_packets",
                "maximum_payload_bytes_per_packet",
                "observation_timeout_seconds",
                "requested_station",
                "requested_stream",
            },
            "$.registered_limits",
            failures,
        )
        registered = {
            "concurrent_connections": 1,
            "heartbeat_sent": False,
            "maximum_packets": 4,
            "maximum_payload_bytes_per_packet": 65_536,
            "observation_timeout_seconds": 45,
            "requested_station": "IU_ANMO",
            "requested_stream": "00_B_H_Z",
        }
        for key, expected in registered.items():
            _expect(limits.get(key), expected, f"$.registered_limits.{key}", failures)
        maximum_packets = 4
        maximum_payload = 65_536

    started = _timestamp(
        _string(root, "started_at_utc", "$", failures), "$.started_at_utc", failures
    )
    completed = _timestamp(
        _string(root, "completed_at_utc", "$", failures), "$.completed_at_utc", failures
    )
    if started is not None and completed is not None and completed < started:
        failures.append("$.completed_at_utc: precedes start")
    duration = _integer(root, "duration_monotonic_ns", "$", failures)
    if duration is not None and duration <= 0:
        failures.append("$.duration_monotonic_ns: expected positive duration")

    hello = root.get("hello")
    if (
        not isinstance(hello, list)
        or len(hello) != 2
        or not all(isinstance(item, str) for item in hello)
    ):
        failures.append("$.hello: expected two provider greeting strings")
    elif not hello[0].startswith("SeedLink v4"):
        failures.append("$.hello[0]: expected SeedLink v4 greeting")

    packets_value = root.get("packets")
    packet_sequences: list[int] = []
    packet_offsets: list[int] = []
    if not isinstance(packets_value, list):
        failures.append("$.packets: expected array")
    else:
        if not 1 <= len(packets_value) <= maximum_packets:
            failures.append("$.packets: expected one to four packets")
        for index, candidate in enumerate(packets_value):
            path = f"$.packets[{index}]"
            if not isinstance(candidate, dict):
                failures.append(f"{path}: expected object")
                continue
            packet = cast(dict[str, object], candidate)
            _exact_keys(
                packet,
                {
                    "ordinal",
                    "arrival_utc",
                    "arrival_monotonic_ns",
                    "interarrival_ns",
                    "station_id",
                    "sequence",
                    "format",
                    "subformat",
                    "payload_length",
                    "payload_sha256",
                },
                path,
                failures,
            )
            _expect(packet.get("ordinal"), index + 1, f"{path}.ordinal", failures)
            _expect(packet.get("station_id"), "IU_ANMO", f"{path}.station_id", failures)
            _expect(packet.get("format"), "2", f"{path}.format", failures)
            _expect(packet.get("subformat"), "D", f"{path}.subformat", failures)
            _timestamp(
                _string(packet, "arrival_utc", path, failures), f"{path}.arrival_utc", failures
            )
            offset = _integer(packet, "arrival_monotonic_ns", path, failures)
            if offset is not None:
                packet_offsets.append(offset)
            interval = _integer(packet, "interarrival_ns", path, failures)
            if interval is not None and interval < 0:
                failures.append(f"{path}.interarrival_ns: expected non-negative interval")
            sequence = _integer(packet, "sequence", path, failures)
            if sequence is not None:
                packet_sequences.append(sequence)
            payload_length = _integer(packet, "payload_length", path, failures)
            if payload_length is not None and not 1 <= payload_length <= maximum_payload:
                failures.append(f"{path}.payload_length: outside registered bound")
            _sha256(
                _string(packet, "payload_sha256", path, failures),
                f"{path}.payload_sha256",
                failures,
            )
    if packet_offsets != sorted(packet_offsets) or len(set(packet_offsets)) != len(packet_offsets):
        failures.append("$.packets: monotonic arrivals are not strictly ordered")

    continuity = _object(root, "continuity", "$", failures)
    if continuity is not None:
        _exact_keys(
            continuity,
            {"sequence_strictly_increasing", "sequence_consecutive", "interpretation"},
            "$.continuity",
            failures,
        )
        increasing = all(right > left for left, right in pairwise(packet_sequences))
        consecutive = all(right == left + 1 for left, right in pairwise(packet_sequences))
        _expect(
            _boolean(continuity, "sequence_strictly_increasing", "$.continuity", failures),
            increasing,
            "$.continuity.sequence_strictly_increasing",
            failures,
        )
        _expect(
            _boolean(continuity, "sequence_consecutive", "$.continuity", failures),
            consecutive,
            "$.continuity.sequence_consecutive",
            failures,
        )
        _string(continuity, "interpretation", "$.continuity", failures)

    data_age = _object(root, "data_age", "$", failures)
    if data_age is not None:
        _exact_keys(
            data_age,
            {
                "verdict",
                "source",
                "info_received_at_utc",
                "age_ms",
                "clock_quality",
                "interpretation",
            },
            "$.data_age",
            failures,
        )
        _expect(data_age.get("verdict"), "observed_unqualified", "$.data_age.verdict", failures)
        _timestamp(
            _string(data_age, "info_received_at_utc", "$.data_age", failures),
            "$.data_age.info_received_at_utc",
            failures,
        )
        _integer(data_age, "age_ms", "$.data_age", failures)
        _string(data_age, "source", "$.data_age", failures)
        _string(data_age, "clock_quality", "$.data_age", failures)
        _string(data_age, "interpretation", "$.data_age", failures)

    inventory = _object(root, "stream_inventory", "$", failures)
    if inventory is not None:
        _exact_keys(
            inventory,
            {
                "station_id",
                "stream_id",
                "format",
                "subformat",
                "start_time",
                "end_time",
                "info_arrival_monotonic_ns",
                "info_payload_length",
                "info_payload_sha256",
            },
            "$.stream_inventory",
            failures,
        )
        expected_inventory = {
            "station_id": "IU_ANMO",
            "stream_id": "00_B_H_Z",
            "format": "2",
            "subformat": "D",
        }
        for key, expected in expected_inventory.items():
            _expect(inventory.get(key), expected, f"$.stream_inventory.{key}", failures)
        inventory_start = _timestamp(
            _string(inventory, "start_time", "$.stream_inventory", failures),
            "$.stream_inventory.start_time",
            failures,
        )
        inventory_end = _timestamp(
            _string(inventory, "end_time", "$.stream_inventory", failures),
            "$.stream_inventory.end_time",
            failures,
        )
        if (
            inventory_start is not None
            and inventory_end is not None
            and inventory_end < inventory_start
        ):
            failures.append("$.stream_inventory.end_time: precedes start")
        _integer(inventory, "info_arrival_monotonic_ns", "$.stream_inventory", failures)
        info_length = _integer(inventory, "info_payload_length", "$.stream_inventory", failures)
        if info_length is not None and not 1 <= info_length <= 262_144:
            failures.append("$.stream_inventory.info_payload_length: outside registered bound")
        _sha256(
            _string(inventory, "info_payload_sha256", "$.stream_inventory", failures),
            "$.stream_inventory.info_payload_sha256",
            failures,
        )

    retention = _object(root, "retention", "$", failures)
    if retention is not None:
        expected_retention = {
            "raw_payloads_persisted": False,
            "raw_payloads_committed": False,
            "hashes_only": True,
        }
        _exact_keys(retention, set(expected_retention), "$.retention", failures)
        for key, expected in expected_retention.items():
            _expect(retention.get(key), expected, f"$.retention.{key}", failures)

    qualification = _object(root, "qualification", "$", failures)
    if qualification is not None:
        qualification_keys = {
            "earthquake_detector_exists",
            "warning_capability",
            "latency_claim",
            "availability_claim",
            "scientific_gate_satisfied",
            "public_candidate_gate_satisfied",
        }
        _exact_keys(qualification, qualification_keys, "$.qualification", failures)
        for key in qualification_keys:
            _expect(qualification.get(key), False, f"$.qualification.{key}", failures)
    return failures


def validate_attempt(value: object) -> list[str]:
    """Return stable diagnostics for a failed provider-audit attempt record."""
    failures: list[str] = []
    if not isinstance(value, dict):
        return ["$: expected object"]
    root = cast(dict[str, object], value)
    _exact_keys(
        root,
        {
            "schema_version",
            "recorded_at_utc",
            "protocol_version",
            "protocol_commit",
            "audit_id",
            "evidence_class",
            "observation_mode",
            "command",
            "provider",
            "registered_source",
            "outcome",
            "failure",
            "execution",
            "retention",
            "risk_verdicts",
            "qualification",
            "next_bounded_action",
        },
        "$",
        failures,
    )
    expected_scalars = {
        "schema_version": ATTEMPT_SCHEMA_VERSION,
        "protocol_version": PROTOCOL_VERSION,
        "evidence_class": "component_only",
        "observation_mode": "live_provider_preflight",
        "outcome": "fail",
    }
    for key, expected in expected_scalars.items():
        _expect(root.get(key), expected, f"$.{key}", failures)
    _timestamp(_string(root, "recorded_at_utc", "$", failures), "$.recorded_at_utc", failures)
    commit = _string(root, "protocol_commit", "$", failures)
    if commit is not None and GIT_COMMIT_PATTERN.fullmatch(commit) is None:
        failures.append("$.protocol_commit: expected full Git commit hash")
    _string(root, "audit_id", "$", failures)
    _string(root, "command", "$", failures)
    _string(root, "next_bounded_action", "$", failures)

    provider = _object(root, "provider", "$", failures)
    if provider is not None:
        expected_provider: dict[str, object] = {
            "name": "EarthScope SeedLink Export Service",
            "host": "rtserve.earthscope.org",
            "port": 18000,
            "seedlink_protocol": "4.0",
        }
        _exact_keys(provider, set(expected_provider), "$.provider", failures)
        for key, expected_value in expected_provider.items():
            _expect(provider.get(key), expected_value, f"$.provider.{key}", failures)

    source = _object(root, "registered_source", "$", failures)
    if source is not None:
        expected_source: dict[str, object] = {
            "station_id": "IU_ANMO",
            "stream_id": "00_B_H_Z",
            "format": "2",
            "subformat": "D",
            "maximum_data_packets": 4,
        }
        _exact_keys(source, set(expected_source), "$.registered_source", failures)
        for key, expected_value in expected_source.items():
            _expect(source.get(key), expected_value, f"$.registered_source.{key}", failures)

    failure = _object(root, "failure", "$", failures)
    if failure is not None:
        _exact_keys(
            failure,
            {"stage", "category", "diagnostic", "interpretation"},
            "$.failure",
            failures,
        )
        _expect(
            failure.get("stage"),
            "info_stream_validation",
            "$.failure.stage",
            failures,
        )
        _expect(
            failure.get("category"),
            "registered_stream_not_observed",
            "$.failure.category",
            failures,
        )
        _expect(
            failure.get("diagnostic"),
            "INFO response omitted registered station",
            "$.failure.diagnostic",
            failures,
        )
        _string(failure, "interpretation", "$.failure", failures)

    execution = _object(root, "execution", "$", failures)
    if execution is not None:
        expected_execution: dict[str, object] = {
            "single_connection_attempted": True,
            "seedlink_v4_negotiated": True,
            "info_streams_response_received": True,
            "data_request_sent": False,
            "data_packets_observed": 0,
            "retry_count": 0,
            "observation_file_created": False,
            "orchestrator_elapsed_seconds": 3,
        }
        _exact_keys(execution, set(expected_execution), "$.execution", failures)
        for key, expected_value in expected_execution.items():
            _expect(execution.get(key), expected_value, f"$.execution.{key}", failures)

    retention = _object(root, "retention", "$", failures)
    if retention is not None:
        expected_retention: dict[str, object] = {
            "raw_provider_payloads_persisted": False,
            "raw_provider_payloads_committed": False,
            "provider_info_payload_persisted": False,
            "credentials_used": False,
        }
        _exact_keys(retention, set(expected_retention), "$.retention", failures)
        for key, expected_value in expected_retention.items():
            _expect(retention.get(key), expected_value, f"$.retention.{key}", failures)

    risks = _object(root, "risk_verdicts", "$", failures)
    if risks is not None:
        expected_risks = {
            "R1": "insufficient_evidence",
            "R2": "not_run",
            "R6": "not_run",
            "R7": "partial_access_terms_only",
            "R15": "not_run",
            "R16": "negative_preflight",
        }
        _exact_keys(risks, set(expected_risks), "$.risk_verdicts", failures)
        for key, expected in expected_risks.items():
            _expect(risks.get(key), expected, f"$.risk_verdicts.{key}", failures)

    qualification = _object(root, "qualification", "$", failures)
    if qualification is not None:
        qualification_keys = {
            "earthquake_detector_exists",
            "warning_capability",
            "latency_claim",
            "availability_claim",
            "scientifically_qualified",
            "operationally_qualified",
        }
        _exact_keys(qualification, qualification_keys, "$.qualification", failures)
        for key in qualification_keys:
            _expect(qualification.get(key), False, f"$.qualification.{key}", failures)
    return failures


def validate_provider_record(value: object) -> list[str]:
    """Dispatch a provider evidence record to its versioned validator."""
    if isinstance(value, dict) and value.get("schema_version") == ATTEMPT_SCHEMA_VERSION:
        return validate_attempt(value)
    return validate_observation(value)


def validate_provider_audits(root: Path) -> list[str]:
    """Validate every committed provider-audit observation."""
    failures: list[str] = []
    report_root = root / "docs" / "reports"
    paths = {
        *report_root.glob(AUDIT_FILE_PATTERN),
        *report_root.glob(ATTEMPT_FILE_PATTERN),
    }
    for path in sorted(paths):
        try:
            value: object = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            failures.append(f"{path.relative_to(root)}: cannot read JSON: {error}")
            continue
        for failure in validate_provider_record(value):
            failures.append(f"{path.relative_to(root)}: {failure}")
    return failures


def main(arguments: list[str] | None = None) -> int:
    """Validate explicit observations and return a conventional exit code."""
    paths = [Path(argument) for argument in (arguments if arguments is not None else sys.argv[1:])]
    if not paths:
        print(
            "usage: python tools/check_provider_audit.py <observation.json> [...]", file=sys.stderr
        )
        return 2
    failures: list[str] = []
    for path in paths:
        try:
            value: object = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            failures.append(f"{path}: cannot read JSON: {error}")
            continue
        failures.extend(f"{path}: {failure}" for failure in validate_provider_record(value))
    if failures:
        for failure in failures:
            print(failure, file=sys.stderr)
        return 1
    print(f"provider-audit validation passed for {len(paths)} observation(s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
