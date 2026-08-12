"""Validate the frozen Iteration 0 provider inventory-query registration."""

from __future__ import annotations

import json
from pathlib import Path
from typing import cast

REGISTRATION_FILE_PATTERN = "*-provider-inventory-registration.json"


def expected_registration() -> dict[str, object]:
    """Return the exact pre-registered provider inventory query contract."""
    return {
        "schema_version": "eew.provider-inventory-query-registration/1",
        "registered_at_utc_date": "2026-08-12",
        "protocol_version": "eew.provider-inventory-query-protocol/1",
        "audit_id": "iteration-0-earthscope-iu-anmo-inventory-2026-08-12",
        "evidence_class": "component_only",
        "observation_mode": "live_provider_inventory_only",
        "execution_state": "registered_not_executed",
        "command": (
            "cargo xtask provider-audit earthscope-inventory --output "
            "docs/reports/2026-08-12-earthscope-provider-inventory-observation.json"
        ),
        "provider": {
            "name": "EarthScope SeedLink Export Service",
            "host": "rtserve.earthscope.org",
            "port": 18000,
            "seedlink_protocol": "4.0",
            "transport_security": "none_public_data_inventory_only",
        },
        "wire_sequence": [
            "HELLO",
            "SLPROTO 4.0",
            "USERAGENT eew-iteration0-audit/0.1",
            "INFO STREAMS IU_ANMO *",
        ],
        "query": {
            "info_item": "STREAMS",
            "station_pattern": "IU_ANMO",
            "stream_pattern": "*",
            "format_subformat_pattern": "omitted",
            "empty_result_policy": "write_no_station_match_observation",
            "unexpected_station_policy": "fail_without_observation",
        },
        "limits": {
            "maximum_successful_connections": 1,
            "maximum_info_requests": 1,
            "maximum_info_payload_bytes": 262_144,
            "read_write_timeout_seconds": 10,
            "observation_timeout_seconds": 45,
            "heartbeat_sent": False,
            "retry_count": 0,
            "credentials_used": False,
        },
        "forbidden_commands": [
            "STATION",
            "SELECT",
            "DATA",
            "FETCH",
            "TIME",
            "END",
            "ENDFETCH",
        ],
        "retention": {
            "raw_info_payload_persisted": False,
            "raw_waveform_payloads_requested": False,
            "raw_waveform_payloads_persisted": False,
            "structured_inventory_persisted": True,
            "info_payload_hash_persisted": True,
            "credentials_persisted": False,
        },
        "terms": {
            "reviewed_at_utc_date": "2026-08-12",
            "access_verdict": "permitted_with_conditions",
            "local_retention_verdict": "structured_inventory_only",
            "redistribution_verdict": "raw_provider_payload_not_authorized_for_repository",
            "service_terms_url": "https://www.earthscope.org/terms-of-service/",
            "service_documentation_url": "https://docs.earthscope.org/service/seedlink",
            "network_access_url": "https://www.earthscope.org/gsn/",
            "network_registry_url": "https://fdsn.org/networks/detail/IU/",
            "citation_url": "https://www.earthscope.org/how-to-cite/",
            "protocol_url": ("https://docs.fdsn.org/projects/seedlink/en/v4.0-d0/protocol.html"),
        },
        "prior_evidence": {
            "attempt_schema_version": "eew.provider-audit-attempt/1",
            "attempt_record": ("docs/reports/2026-08-12-earthscope-provider-audit-attempt.json"),
            "prior_outcome": "registered_stream_not_observed",
            "reason_for_new_query": (
                "distinguish an empty exact-match response from broader station inventory "
                "without requesting data"
            ),
        },
        "qualification": {
            "earthquake_detector_exists": False,
            "warning_capability": False,
            "latency_claim": False,
            "availability_claim": False,
            "scientific_gate_satisfied": False,
            "public_candidate_gate_satisfied": False,
        },
    }


def _compare(observed: object, expected: object, path: str, failures: list[str]) -> None:
    if type(observed) is not type(expected):
        failures.append(
            f"{path}: expected {type(expected).__name__}, observed {type(observed).__name__}"
        )
        return
    if isinstance(expected, dict):
        observed_object = cast(dict[str, object], observed)
        expected_object = cast(dict[str, object], expected)
        missing = sorted(expected_object.keys() - observed_object.keys())
        extra = sorted(observed_object.keys() - expected_object.keys())
        if missing:
            failures.append(f"{path}: missing keys {missing}")
        if extra:
            failures.append(f"{path}: unexpected keys {extra}")
        for key in sorted(expected_object.keys() & observed_object.keys()):
            _compare(observed_object[key], expected_object[key], f"{path}.{key}", failures)
        return
    if isinstance(expected, list):
        observed_list = cast(list[object], observed)
        expected_list = cast(list[object], expected)
        if len(observed_list) != len(expected_list):
            failures.append(
                f"{path}: expected {len(expected_list)} items, observed {len(observed_list)}"
            )
        for index, (observed_item, expected_item) in enumerate(
            zip(observed_list, expected_list, strict=False)
        ):
            _compare(observed_item, expected_item, f"{path}[{index}]", failures)
        return
    if observed != expected:
        failures.append(f"{path}: expected {expected!r}, observed {observed!r}")


def validate_registration(value: object) -> list[str]:
    """Return stable diagnostics for a changed or malformed registration."""
    failures: list[str] = []
    _compare(value, expected_registration(), "$", failures)
    return failures


def validate_provider_inventory_registrations(root: Path) -> list[str]:
    """Validate every committed inventory registration and require at least one."""
    failures: list[str] = []
    audit_root = root / "docs" / "audits"
    paths = sorted(audit_root.glob(REGISTRATION_FILE_PATTERN))
    if not paths:
        return ["docs/audits: provider inventory registration is missing"]
    for path in paths:
        try:
            value: object = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            failures.append(f"{path.relative_to(root)}: cannot read JSON: {error}")
            continue
        for failure in validate_registration(value):
            failures.append(f"{path.relative_to(root)}: {failure}")
    return failures
