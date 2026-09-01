"""Strict public reader for EXP-0018 value-free preflight and plan artifacts."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from collections import Counter
from pathlib import Path
from typing import Any, Final

from . import gate_a_stage_two as legacy
from .exp0018_qualified_count_domain_public_fixture import (
    REQUIRED_PROFILES,
    REQUIRED_STREAMS,
    _rust_ordered_domain_hash,
)

JsonObject = dict[str, Any]

PROFILE_SCHEMA: Final = "eew.exp0018-qualified-count-domain-profile-preflight/1"
PROFILE_IDENTITY: Final = "eew-core/exp0018-qualified-count-domain-profile-preflight/1"
PLAN_SCHEMA: Final = "eew.exp0018-qualified-count-domain-plan/1"
PLAN_IDENTITY: Final = "eew-core/exp0018-qualified-count-domain-plan/1"
REGISTRATION_SHA256: Final = (
    "ba15e7a1306cdc84acd135bdfa719c0b33eb527b2c0d1ad2086f75eb0f3df664"
)
EVIDENCE_CLASS: Final = "historical_scientific_replay_without_latency_claim"
PROFILE_OBJECTS_HASH_DOMAIN: Final = (
    b"eew-exp0018-qualified-count-domain-profile-objects-v1\0"
)
PROFILE_PREFLIGHT_HASH_DOMAIN: Final = (
    b"eew-exp0018-qualified-count-domain-profile-preflight-v1\0"
)
PLAN_OBJECTS_HASH_DOMAIN: Final = (
    b"eew-exp0018-qualified-count-domain-plan-objects-v1\0"
)
PLAN_HASH_DOMAIN: Final = b"eew-exp0018-qualified-count-domain-plan-v1\0"
MAXIMUM_PREFLIGHT_AND_PLAN_BYTES: Final = 8_388_608

PROFILE_FIELDS: Final = {
    "schema_version",
    "inspector_identity",
    "header_inspection_identity",
    "public_qualification_identity",
    "public_qualification_sha256",
    "evidence_class",
    "experiment_id",
    "exp0018_registration_sha256",
    "configuration_sha256",
    "receipt_sha256",
    "provider_id",
    "required_streams",
    "output_value_domain",
    "qualified_profiles",
    "observed_secondary_domain",
    "object_summaries",
    "object_summaries_sha256",
    "observed_profile_counts",
    "records_inspected",
    "qualified_records",
    "profile_rows_sha256",
    "retained_failures",
    "unretained_failure_count",
    "verdict",
    "claim_limits",
    "deterministic_summary_sha256",
}
PLAN_FIELDS: Final = {
    "schema_version",
    "planner_identity",
    "evidence_class",
    "experiment_id",
    "exp0018_registration_sha256",
    "configuration_sha256",
    "receipt_sha256",
    "required_streams",
    "record_rows_emitted",
    "record_rows_count",
    "record_rows_sha256",
    "object_plan_summaries",
    "object_plan_summaries_sha256",
    "candidate_valid_samples_by_stream",
    "declared_input_unit_by_stream",
    "declared_output_unit_by_stream",
    "output_value_domain_by_stream",
    "profile_preflight_sha256",
    "profile_rows_sha256",
    "profile_classification_before_amplitudes",
    "full_sample_decode_used",
    "waveform_amplitudes_used",
    "integer_values_emitted",
    "sensitivity_applied_to_values",
    "response_removed",
    "resampled",
    "orientation_applied",
    "coalesced_trace_identity_used",
    "interpolation_used",
    "fitted_shift_used",
    "timestamp_relabeling_used",
    "outcome_selected_exclusion_used",
    "warmup_samples",
    "lookahead_samples",
    "claim_limits",
    "deterministic_summary_sha256",
}
CLAIM_FIELDS: Final = {
    "waveform_amplitudes_accessed",
    "full_sample_decode_used",
    "private_paths_emitted",
    "sensitivity_applied_to_values",
    "response_removed",
    "resampled",
    "orientation_applied",
    "profile_substitution_addition_merge_rewrite_or_relaxation_authorized",
    "predecessor_private_artifact_or_outcome_reused",
    "physical_amplitude_or_response_accuracy",
    "natural_waveform_suitability",
    "detector_threshold_tuning",
    "detector_or_picker_selection",
    "captured_or_modeled_latency",
    "warning_capability",
    "operational_qualification",
}


class QualifiedCountPlanError(RuntimeError):
    """Fail-closed value-free artifact boundary."""


def _read_artifact(path: Path, label: str) -> tuple[bytes, JsonObject]:
    if not path.is_absolute() or not path.is_file() or path.is_symlink():
        raise QualifiedCountPlanError(f"{label} must be an absolute regular file")
    value = path.read_bytes()
    if len(value) > MAXIMUM_PREFLIGHT_AND_PLAN_BYTES:
        raise QualifiedCountPlanError(f"{label} exceeds the combined byte cap")
    return value, legacy._object(json.loads(value), label)


def _sha256(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def _require_claim_limits(value: object) -> None:
    claims = legacy._object(value, "claim limits")
    legacy._require_exact_fields(claims, CLAIM_FIELDS, "claim limits")
    if any(item is not False for item in claims.values()):
        raise QualifiedCountPlanError("value-free claim boundary expanded")


def _require_summary(value: JsonObject, domain: bytes, label: str) -> None:
    core = dict(value)
    observed = legacy._sha256(
        core.pop("deterministic_summary_sha256"), f"{label} summary"
    )
    if _rust_ordered_domain_hash(domain, core) != observed:
        raise QualifiedCountPlanError(f"{label} deterministic summary disagrees")


def _profile_object_row(value: JsonObject) -> list[object]:
    return [
        value.get("station_id"),
        value.get("interval_id"),
        value.get("fdsn"),
        value.get("object_sha256"),
        value.get("object_bytes"),
        value.get("records_inspected"),
        value.get("qualified_records"),
        value.get("profile_counts"),
        value.get("first_record_start_unix_nanos"),
        value.get("last_record_end_exclusive_unix_nanos"),
        value.get("profile_rows_sha256"),
        value.get("failures"),
    ]


def _plan_object_row(value: JsonObject) -> list[object]:
    return [
        value.get("station_id"),
        value.get("interval_id"),
        value.get("fdsn"),
        value.get("object_content_sha256"),
        value.get("records"),
        value.get("segments"),
        value.get("profile_counts"),
        value.get("first_record_start_unix_nanos"),
        value.get("last_record_end_exclusive_unix_nanos"),
        value.get("candidate_valid_samples"),
        value.get("record_rows_sha256"),
    ]


def _validate_preflight(value: JsonObject) -> None:
    legacy._require_exact_fields(value, PROFILE_FIELDS, "EXP-0018 profile preflight")
    if (
        value.get("schema_version") != PROFILE_SCHEMA
        or value.get("inspector_identity") != PROFILE_IDENTITY
        or value.get("header_inspection_identity")
        != "eew-ingest/strict-miniseed-profile-inspection/1"
        or value.get("public_qualification_identity")
        != "eew-xtask/exp0016-observed-miniseed-profile-public-qualification/1"
        or value.get("public_qualification_sha256")
        != "09c566191a9a4ba1c43f86031c217f5214b6112d4de14691ca2d3acb14a29609"
        or value.get("evidence_class") != EVIDENCE_CLASS
        or value.get("experiment_id") != "EXP-0018"
        or value.get("exp0018_registration_sha256") != REGISTRATION_SHA256
        or value.get("provider_id") != "scedc-pds"
        or set(legacy._array(value.get("required_streams"), "required streams"))
        != REQUIRED_STREAMS
        or value.get("output_value_domain") != "digital_counts"
    ):
        raise QualifiedCountPlanError("profile-preflight identity changed")
    profiles = {
        legacy._sha256(
            legacy._object(item, "qualified profile").get("signature_id"),
            "qualified profile identity",
        )
        for item in legacy._array(value.get("qualified_profiles"), "qualified profiles")
    }
    if profiles != REQUIRED_PROFILES:
        raise QualifiedCountPlanError("profile-preflight qualified set changed")
    summaries = [
        legacy._object(item, "profile object summary")
        for item in legacy._array(value.get("object_summaries"), "object summaries")
    ]
    identities = [
        (
            legacy._string(item.get("station_id"), "object station"),
            legacy._string(item.get("interval_id"), "object interval"),
            legacy._string(item.get("fdsn"), "object FDSN"),
            legacy._sha256(item.get("object_sha256"), "object identity"),
        )
        for item in summaries
    ]
    if (
        identities != sorted(identities)
        or {item[2] for item in identities} != REQUIRED_STREAMS
    ):
        raise QualifiedCountPlanError("profile-preflight object ordering changed")
    expected_object_hash = _rust_ordered_domain_hash(
        PROFILE_OBJECTS_HASH_DOMAIN, [_profile_object_row(item) for item in summaries]
    )
    if value.get("object_summaries_sha256") != expected_object_hash:
        raise QualifiedCountPlanError("profile-preflight object summary hash disagrees")
    records = sum(
        legacy._integer(item.get("records_inspected"), "records inspected")
        for item in summaries
    )
    qualified = sum(
        legacy._integer(item.get("qualified_records"), "qualified records")
        for item in summaries
    )
    failures = sum(
        legacy._integer(item.get("failures"), "profile failures") for item in summaries
    )
    counts = legacy._object(value.get("observed_profile_counts"), "profile counts")
    if (
        records != value.get("records_inspected")
        or qualified != value.get("qualified_records")
        or sum(legacy._integer(item, "profile count") for item in counts.values())
        != qualified
        or value.get("verdict") != "pass"
        or records <= 0
        or records != qualified
        or failures != 0
        or value.get("retained_failures") != []
        or value.get("unretained_failure_count") != 0
    ):
        raise QualifiedCountPlanError("profile-preflight pass topology changed")
    legacy._sha256(value.get("profile_rows_sha256"), "profile-row SHA-256")
    _require_claim_limits(value.get("claim_limits"))
    _require_summary(value, PROFILE_PREFLIGHT_HASH_DOMAIN, "profile preflight")


def _validate_plan(
    value: JsonObject, preflight: JsonObject, preflight_sha: str
) -> None:
    legacy._require_exact_fields(value, PLAN_FIELDS, "EXP-0018 value-free plan")
    expected_input = {"CI.GSC.--.HNZ": "M/S**2", "CI.PASC.00.HHZ": "M/S"}
    expected_output = {fdsn: "COUNTS" for fdsn in sorted(REQUIRED_STREAMS)}
    expected_domain = {fdsn: "digital_counts" for fdsn in sorted(REQUIRED_STREAMS)}
    false_fields = {
        "record_rows_emitted",
        "full_sample_decode_used",
        "waveform_amplitudes_used",
        "integer_values_emitted",
        "sensitivity_applied_to_values",
        "response_removed",
        "resampled",
        "orientation_applied",
        "coalesced_trace_identity_used",
        "interpolation_used",
        "fitted_shift_used",
        "timestamp_relabeling_used",
        "outcome_selected_exclusion_used",
    }
    if (
        value.get("schema_version") != PLAN_SCHEMA
        or value.get("planner_identity") != PLAN_IDENTITY
        or value.get("evidence_class") != EVIDENCE_CLASS
        or value.get("experiment_id") != "EXP-0018"
        or value.get("exp0018_registration_sha256") != REGISTRATION_SHA256
        or set(legacy._array(value.get("required_streams"), "required streams"))
        != REQUIRED_STREAMS
        or value.get("configuration_sha256") != preflight.get("configuration_sha256")
        or value.get("receipt_sha256") != preflight.get("receipt_sha256")
        or value.get("profile_preflight_sha256") != preflight_sha
        or value.get("profile_rows_sha256") != preflight.get("profile_rows_sha256")
        or value.get("declared_input_unit_by_stream") != expected_input
        or value.get("declared_output_unit_by_stream") != expected_output
        or value.get("output_value_domain_by_stream") != expected_domain
        or value.get("profile_classification_before_amplitudes") is not True
        or value.get("warmup_samples") != 150
        or value.get("lookahead_samples") != 0
        or any(value.get(field) is not False for field in false_fields)
    ):
        raise QualifiedCountPlanError("value-free plan identity or claims changed")
    summaries = [
        legacy._object(item, "plan object summary")
        for item in legacy._array(
            value.get("object_plan_summaries"), "object plan summaries"
        )
    ]
    identities = [
        (
            legacy._string(item.get("station_id"), "plan station"),
            legacy._string(item.get("interval_id"), "plan interval"),
            legacy._string(item.get("fdsn"), "plan FDSN"),
            legacy._sha256(item.get("object_content_sha256"), "plan object"),
        )
        for item in summaries
    ]
    if (
        identities != sorted(identities)
        or {item[2] for item in identities} != REQUIRED_STREAMS
    ):
        raise QualifiedCountPlanError("value-free plan object ordering changed")
    expected_object_hash = _rust_ordered_domain_hash(
        PLAN_OBJECTS_HASH_DOMAIN, [_plan_object_row(item) for item in summaries]
    )
    if value.get("object_plan_summaries_sha256") != expected_object_hash:
        raise QualifiedCountPlanError("value-free plan object hash disagrees")
    records = sum(
        legacy._integer(item.get("records"), "planned records") for item in summaries
    )
    candidates = Counter[str]()
    for item in summaries:
        candidates[legacy._string(item.get("fdsn"), "plan FDSN")] += legacy._integer(
            item.get("candidate_valid_samples"), "candidate valid samples"
        )
        legacy._sha256(item.get("record_rows_sha256"), "object row SHA-256")
    observed_candidates = legacy._object(
        value.get("candidate_valid_samples_by_stream"), "candidate counts"
    )
    if (
        value.get("record_rows_count") != records
        or records <= 0
        or dict(sorted(candidates.items())) != observed_candidates
        or set(observed_candidates) != REQUIRED_STREAMS
        or any(
            legacy._integer(item, "stream candidate count") <= 0
            for item in observed_candidates.values()
        )
    ):
        raise QualifiedCountPlanError("value-free plan counts changed")
    legacy._sha256(value.get("record_rows_sha256"), "record-row SHA-256")
    _require_claim_limits(value.get("claim_limits"))
    _require_summary(value, PLAN_HASH_DOMAIN, "value-free plan")


def validate_pair(preflight_path: Path, plan_path: Path) -> JsonObject:
    """Validate one fresh EXP-0018 preflight/plan pair without opening samples."""
    try:
        preflight_bytes, preflight = _read_artifact(preflight_path, "profile preflight")
        plan_bytes, plan = _read_artifact(plan_path, "value-free plan")
        if preflight_path.parent != plan_path.parent:
            raise QualifiedCountPlanError("preflight and plan do not share one parent")
        if len(preflight_bytes) + len(plan_bytes) > MAXIMUM_PREFLIGHT_AND_PLAN_BYTES:
            raise QualifiedCountPlanError(
                "preflight and plan exceed their combined cap"
            )
        _validate_preflight(preflight)
        preflight_sha = _sha256(preflight_bytes)
        _validate_plan(plan, preflight, preflight_sha)
    except legacy.StageTwoError as error:
        raise QualifiedCountPlanError(str(error)) from error
    return {
        "schema_version": "eew.exp0018-qualified-count-domain-plan-validation/1",
        "validator_identity": (
            "eew-reference/exp0018-qualified-count-domain-plan-validation/1"
        ),
        "exp0018_registration_sha256": REGISTRATION_SHA256,
        "profile_preflight_sha256": preflight_sha,
        "value_free_plan_sha256": _sha256(plan_bytes),
        "record_rows_count": plan["record_rows_count"],
        "candidate_valid_samples_by_stream": plan["candidate_valid_samples_by_stream"],
        "combined_bytes": len(preflight_bytes) + len(plan_bytes),
        "maximum_combined_bytes": MAXIMUM_PREFLIGHT_AND_PLAN_BYTES,
        "waveform_amplitudes_accessed": False,
        "verdict": "pass",
    }


def build_parser() -> argparse.ArgumentParser:
    """Build the strict public plan-validator CLI."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile-preflight", required=True, type=Path)
    parser.add_argument("--plan", required=True, type=Path)
    return parser


def main() -> int:
    """Validate and print one public EXP-0018 value-free pair."""
    arguments = build_parser().parse_args()
    try:
        result = validate_pair(
            arguments.profile_preflight.resolve(), arguments.plan.resolve()
        )
    except (
        OSError,
        ValueError,
        QualifiedCountPlanError,
        legacy.StageTwoError,
    ) as error:
        print(f"EXP-0018 value-free plan failed: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, indent=2, sort_keys=True, allow_nan=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
