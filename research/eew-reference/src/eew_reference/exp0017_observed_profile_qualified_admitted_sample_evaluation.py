"""Independent EXP-0017 admitted-sample typed reference evaluation.

The evaluator never decodes private miniSEED. It verifies the compact
header-only plan from provenance carried by the Rust admitted-integer sidecar,
freezes StationXML/scalar/filter reference values, and only then opens the
candidate-value sidecar.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import platform
import shutil
import sys
from collections import Counter, defaultdict
from typing import Any, Final

import numpy as np
import obspy  # type: ignore[import-untyped]
import scipy  # type: ignore[import-untyped]

from . import (
    exp0017_observed_profile_qualified_admitted_sample_diagnostic as diagnostic,
)
from . import exp0017_observed_profile_qualified_admitted_sample_review as review_aid
from . import gate_a_native_passband as base
from . import gate_a_record_reference as record
from . import gate_a_stage_two as legacy

JsonObject = dict[str, Any]
NativePassbandError = base.NativePassbandError

REGISTRATION_SHA256: Final = base.EXP0017_REGISTRATION_SHA256
PROFILE_PREFLIGHT_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-profile-preflight-v1\0"
)
PROFILE_OBJECTS_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-profile-objects-v1\0"
)
PLAN_OBJECT_RECORD_ROWS_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-plan-object-record-rows-v1\0"
)
PLAN_OBJECTS_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-plan-objects-v1\0"
)
PRODUCTION_SUMMARY_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-admitted-sample-typed-production-v1\0"
)
ADMITTED_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-admitted-integer-reference-input-v1\0"
)
CANDIDATE_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-admitted-sample-candidate-values-v1\0"
)
SERIALIZED_SUMMARY_FIELD_PREFIX: Final = b',"deterministic_summary_sha256":"'
SERIALIZED_SUMMARY_SUFFIX: Final = b'"}\n'
ADMITTED_SCHEMA: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-integer-reference-input/1"
)
ADMITTED_IDENTITY: Final = (
    "eew-core/exp0017-observed-profile-qualified-admitted-integer-reference-input/1"
)
CANDIDATE_SCHEMA: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-candidate-values/1"
)
CANDIDATE_IDENTITY: Final = (
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-candidate-values/1"
)
ADMITTED_KIND: Final = "exp0017_admitted_integer_reference_input"
CANDIDATE_KIND: Final = "exp0017_production_candidate_values"
PRODUCTION_QUALIFICATION: Final = (
    "private EXP-0017 observed-profile-qualified admitted-integer and typed "
    "candidate values for one registered offline comparison; not universal "
    "decode equivalence, response removal, detector accuracy, latency, warning, "
    "or qualification"
)
PUBLIC_QUALIFICATION_IDENTITY: Final = (
    "eew-xtask/exp0016-observed-miniseed-profile-public-qualification/1"
)
PUBLIC_QUALIFICATION_SHA256: Final = (
    "09c566191a9a4ba1c43f86031c217f5214b6112d4de14691ca2d3acb14a29609"
)
HEADER_INSPECTION_IDENTITY: Final = "eew-ingest/strict-miniseed-profile-inspection/1"
MAX_PRIVATE_ARTIFACT_BYTES: Final = 128 * 1_048_576
MAX_PREFLIGHT_PLAN_BYTES: Final = 16 * 1_048_576
REGISTRATION_FIELDS: Final = frozenset(
    {
        "schema_version",
        "experiment_id",
        "status",
        "date_registered",
        "gate",
        "decision_basis",
        "predecessor_lineage",
        "public_qualification_baseline",
        "hypothesis",
        "materially_new_variable",
        "immutable_development_inputs",
        "qualified_profile_contract",
        "fresh_candidate_identities",
        "causal_information_budget",
        "production_contract",
        "independent_reference_contract",
        "registered_metrics",
        "real_record_review",
        "resource_and_process_boundary",
        "implementation_boundary",
        "registered_command_identities",
        "failure_mode_tests_required_before_binding",
        "execution_order",
        "verdicts",
        "continue_rule",
        "stop_rules",
        "claim_limits",
        "completion_matrix_effect_at_registration",
        "next_bounded_action",
    }
)
FRESH_IDENTITIES: Final[JsonObject] = {
    "profile_preflight_schema": base.EXP0017_PROFILE_PREFLIGHT_SCHEMA,
    "profile_preflight_identity": base.EXP0017_PROFILE_PREFLIGHT_IDENTITY,
    "value_free_plan_schema": base.EXP0017_PLAN_SCHEMA,
    "planner_identity": base.EXP0017_PLAN_IDENTITY,
    "production_manifest_schema": base.EXP0017_PRODUCTION_SCHEMA,
    "production_exporter_identity": base.EXP0017_PRODUCTION_IDENTITY,
    "admitted_integer_schema": ADMITTED_SCHEMA,
    "admitted_integer_identity": ADMITTED_IDENTITY,
    "candidate_values_schema": CANDIDATE_SCHEMA,
    "candidate_values_identity": CANDIDATE_IDENTITY,
    "independent_reference_identity": (
        "observed-profile-qualified-admitted-sample-typed-reference/1"
    ),
    "evaluation_schema": base.EXP0017_RESULT_SCHEMA,
    "evaluator_identity": base.EXP0017_EVALUATOR_IDENTITY,
    "diagnostic_schema": diagnostic.SCHEMA_VERSION,
    "diagnostic_identity": diagnostic.IDENTITY,
    "review_aid_schema": review_aid.SCHEMA_VERSION,
    "review_aid_identity": review_aid.IDENTITY,
    "predecessor_artifact_accepted_as_EXP_0017_input": False,
}
REGISTERED_COMMANDS: Final[JsonObject] = {
    "profile_preflight_subcommand": "event-rich-exp0017-observed-profile-preflight",
    "value_free_plan_subcommand": (
        "event-rich-exp0017-observed-profile-qualified-admitted-sample-plan"
    ),
    "production_export_subcommand": (
        "event-rich-exp0017-observed-profile-qualified-admitted-sample-export"
    ),
    "independent_evaluator_module": (
        "eew_reference.exp0017_observed_profile_qualified_admitted_sample_evaluation"
    ),
    "diagnostic_module": (
        "eew_reference.exp0017_observed_profile_qualified_admitted_sample_diagnostic"
    ),
    "review_module": (
        "eew_reference.exp0017_observed_profile_qualified_admitted_sample_review"
    ),
}


def _validate_registration(registration: JsonObject) -> None:
    legacy._require_exact_fields(
        registration, set(REGISTRATION_FIELDS), "EXP-0017 registration"
    )
    if (
        registration.get("schema_version") != base.EXP0017_REGISTRATION_SCHEMA
        or registration.get("experiment_id") != "EXP-0017"
        or registration.get("status") != base.EXP0017_REGISTRATION_STATUS
    ):
        raise NativePassbandError("EXP-0017 registration identity changed")
    immutable = legacy._object(
        registration.get("immutable_development_inputs"), "immutable inputs"
    )
    if (
        immutable.get("receipt_sha256") != base.RECEIPT_SHA256
        or immutable.get("run_configuration_sha256") != base.CONFIGURATION_SHA256
        or immutable.get("protected_access_authorized") is not False
    ):
        raise NativePassbandError("EXP-0017 immutable input binding changed")
    identities = legacy._object(
        registration.get("fresh_candidate_identities"), "fresh identities"
    )
    if identities != FRESH_IDENTITIES:
        raise NativePassbandError("EXP-0017 fresh candidate identities changed")
    commands = legacy._object(
        registration.get("registered_command_identities"), "registered commands"
    )
    if commands != REGISTERED_COMMANDS:
        raise NativePassbandError("EXP-0017 command identities changed")
    profiles = legacy._object(
        registration.get("qualified_profile_contract"), "qualified profile contract"
    )
    signatures = {
        legacy._sha256(
            legacy._object(value, "qualified signature").get("signature_id"),
            "qualified signature",
        )
        for value in legacy._array(profiles.get("required_signatures"), "signatures")
    }
    if (
        signatures != base.EXP0017_PROFILE_IDS
        or profiles.get("required_signature_count") != 6
        or profiles.get(
            "all_private_records_must_match_one_exact_signature_and_secondary_domain"
        )
        is not True
        or profiles.get("reserved_octet_70_interpreted_semantically") is not False
        or profiles.get("reserved_octet_70_called_FDSN_conformant") is not False
    ):
        raise NativePassbandError("EXP-0017 qualified profile contract changed")


def _profile_object_hash_rows(profile: JsonObject) -> list[list[object]]:
    rows: list[list[object]] = []
    for value in legacy._array(profile.get("object_summaries"), "object summaries"):
        item = legacy._object(value, "profile object summary")
        legacy._require_exact_fields(
            item,
            {
                "station_id",
                "interval_id",
                "fdsn",
                "object_sha256",
                "object_bytes",
                "records_inspected",
                "qualified_records",
                "profile_counts",
                "first_record_start_unix_nanos",
                "last_record_end_exclusive_unix_nanos",
                "profile_rows_sha256",
                "failures",
            },
            "profile object summary",
        )
        rows.append(
            [
                item["station_id"],
                item["interval_id"],
                item["fdsn"],
                item["object_sha256"],
                item["object_bytes"],
                item["records_inspected"],
                item["qualified_records"],
                item["profile_counts"],
                item["first_record_start_unix_nanos"],
                item["last_record_end_exclusive_unix_nanos"],
                item["profile_rows_sha256"],
                item["failures"],
            ]
        )
    return rows


def _validate_profile_preflight(
    profile: JsonObject,
    *,
    configuration_sha256: str,
    receipt_sha256: str,
) -> None:
    fields = {
        "schema_version",
        "inspector_identity",
        "header_inspection_identity",
        "public_qualification_identity",
        "public_qualification_sha256",
        "evidence_class",
        "experiment_id",
        "exp0017_registration_sha256",
        "configuration_sha256",
        "receipt_sha256",
        "provider_id",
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
    legacy._require_exact_fields(profile, fields, "EXP-0017 profile preflight")
    if (
        profile.get("schema_version") != base.EXP0017_PROFILE_PREFLIGHT_SCHEMA
        or profile.get("inspector_identity") != base.EXP0017_PROFILE_PREFLIGHT_IDENTITY
        or profile.get("header_inspection_identity") != HEADER_INSPECTION_IDENTITY
        or profile.get("public_qualification_identity") != PUBLIC_QUALIFICATION_IDENTITY
        or profile.get("public_qualification_sha256") != PUBLIC_QUALIFICATION_SHA256
        or profile.get("evidence_class") != base.EVIDENCE_CLASS
        or profile.get("experiment_id") != "EXP-0017"
        or profile.get("exp0017_registration_sha256") != REGISTRATION_SHA256
        or profile.get("configuration_sha256") != configuration_sha256
        or profile.get("receipt_sha256") != receipt_sha256
        or profile.get("provider_id") != "scedc-pds"
        or profile.get("verdict") != "pass"
        or profile.get("retained_failures") != []
        or profile.get("unretained_failure_count") != 0
    ):
        raise NativePassbandError("EXP-0017 profile preflight identity changed")
    inspected = legacy._integer(profile.get("records_inspected"), "records inspected")
    qualified = legacy._integer(profile.get("qualified_records"), "qualified records")
    if inspected <= 0 or inspected != qualified:
        raise NativePassbandError("EXP-0017 preflight did not qualify every record")
    qualified_profiles = legacy._array(
        profile.get("qualified_profiles"), "qualified profiles"
    )
    signatures = {
        legacy._sha256(
            legacy._object(value, "qualified profile").get("signature_id"),
            "qualified profile signature",
        )
        for value in qualified_profiles
    }
    counts = legacy._object(
        profile.get("observed_profile_counts"), "observed profile counts"
    )
    if signatures != base.EXP0017_PROFILE_IDS or not set(counts).issubset(signatures):
        raise NativePassbandError("EXP-0017 profile set changed")
    if (
        sum(legacy._integer(value, "profile count") for value in counts.values())
        != inspected
    ):
        raise NativePassbandError("EXP-0017 profile counts disagree")
    claims = legacy._object(profile.get("claim_limits"), "profile claims")
    expected_claims = {
        "waveform_amplitudes_accessed",
        "full_sample_decode_used",
        "private_paths_emitted",
        "profile_substitution_addition_merge_rewrite_or_relaxation_authorized",
        "reserved_octet_70_interpreted_semantically",
        "reserved_octet_70_fdsn_conformance_claimed",
        "natural_waveform_suitability",
        "universal_miniseed_equivalence",
        "detector_or_picker_selection",
        "captured_or_modeled_latency",
        "warning_capability",
        "operational_qualification",
    }
    legacy._require_exact_fields(claims, expected_claims, "profile claims")
    if any(value is not False for value in claims.values()):
        raise NativePassbandError("EXP-0017 profile claim boundary expanded")
    object_hash = legacy._sha256(
        profile.get("object_summaries_sha256"), "object summaries SHA-256"
    )
    if object_hash != record._domain_hash(
        PROFILE_OBJECTS_HASH_DOMAIN, _profile_object_hash_rows(profile)
    ):
        raise NativePassbandError("EXP-0017 profile object-summary hash disagrees")
    legacy._sha256(profile.get("profile_rows_sha256"), "profile rows SHA-256")
    summary_values = [
        profile["schema_version"],
        profile["inspector_identity"],
        profile["header_inspection_identity"],
        profile["public_qualification_identity"],
        profile["public_qualification_sha256"],
        profile["exp0017_registration_sha256"],
        profile["configuration_sha256"],
        profile["receipt_sha256"],
        profile["qualified_profiles"],
        profile["observed_secondary_domain"],
        profile["object_summaries_sha256"],
        profile["observed_profile_counts"],
        profile["records_inspected"],
        profile["qualified_records"],
        profile["profile_rows_sha256"],
        profile["retained_failures"],
        profile["unretained_failure_count"],
        profile["verdict"],
        profile["claim_limits"],
    ]
    if profile.get("deterministic_summary_sha256") != record._domain_hash(
        PROFILE_PREFLIGHT_HASH_DOMAIN, summary_values
    ):
        raise NativePassbandError("EXP-0017 profile-preflight summary disagrees")


def _plan_object_hash_rows(plan: JsonObject) -> list[list[object]]:
    rows: list[list[object]] = []
    for value in legacy._array(plan.get("object_plan_summaries"), "plan objects"):
        item = legacy._object(value, "plan object summary")
        legacy._require_exact_fields(
            item,
            {
                "station_id",
                "interval_id",
                "fdsn",
                "object_content_sha256",
                "records",
                "segments",
                "profile_counts",
                "first_record_start_unix_nanos",
                "last_record_end_exclusive_unix_nanos",
                "candidate_valid_samples",
                "record_rows_sha256",
            },
            "plan object summary",
        )
        rows.append(
            [
                item["station_id"],
                item["interval_id"],
                item["fdsn"],
                item["object_content_sha256"],
                item["records"],
                item["segments"],
                item["profile_counts"],
                item["first_record_start_unix_nanos"],
                item["last_record_end_exclusive_unix_nanos"],
                item["candidate_valid_samples"],
                item["record_rows_sha256"],
            ]
        )
    return rows


def _validate_compact_plan(
    plan: JsonObject,
    *,
    configuration_sha256: str,
    receipt_sha256: str,
    profile_preflight_sha256: str,
    profile_preflight: JsonObject,
) -> None:
    fields = {
        "schema_version",
        "planner_identity",
        "evidence_class",
        "exp0017_registration_sha256",
        "configuration_sha256",
        "receipt_sha256",
        "record_rows_emitted",
        "record_rows_count",
        "record_rows_sha256",
        "object_plan_summaries",
        "object_plan_summaries_sha256",
        "candidate_valid_samples_by_stream",
        "physical_unit_by_stream",
        "profile_preflight_sha256",
        "profile_rows_sha256",
        "profile_classification_before_amplitudes",
        "full_sample_decode_used",
        "waveform_amplitudes_used",
        "coalesced_trace_identity_used",
        "interpolation_used",
        "fitted_shift_used",
        "timestamp_relabeling_used",
        "outcome_selected_exclusion_used",
        "deterministic_summary_sha256",
    }
    legacy._require_exact_fields(plan, fields, "EXP-0017 compact plan")
    false_fields = (
        "record_rows_emitted",
        "full_sample_decode_used",
        "waveform_amplitudes_used",
        "coalesced_trace_identity_used",
        "interpolation_used",
        "fitted_shift_used",
        "timestamp_relabeling_used",
        "outcome_selected_exclusion_used",
    )
    if (
        plan.get("schema_version") != base.EXP0017_PLAN_SCHEMA
        or plan.get("planner_identity") != base.EXP0017_PLAN_IDENTITY
        or plan.get("evidence_class") != base.EVIDENCE_CLASS
        or plan.get("exp0017_registration_sha256") != REGISTRATION_SHA256
        or plan.get("configuration_sha256") != configuration_sha256
        or plan.get("receipt_sha256") != receipt_sha256
        or plan.get("profile_preflight_sha256") != profile_preflight_sha256
        or plan.get("profile_rows_sha256")
        != profile_preflight.get("profile_rows_sha256")
        or plan.get("profile_classification_before_amplitudes") is not True
        or any(plan.get(name) is not False for name in false_fields)
    ):
        raise NativePassbandError("EXP-0017 compact-plan lineage changed")
    record_count = legacy._integer(plan.get("record_rows_count"), "plan record count")
    if record_count <= 0:
        raise NativePassbandError("EXP-0017 compact plan has no records")
    record_rows_sha256 = legacy._sha256(
        plan.get("record_rows_sha256"), "plan record rows SHA-256"
    )
    object_hash = legacy._sha256(
        plan.get("object_plan_summaries_sha256"), "plan objects SHA-256"
    )
    object_rows = _plan_object_hash_rows(plan)
    if object_hash != record._domain_hash(PLAN_OBJECTS_HASH_DOMAIN, object_rows):
        raise NativePassbandError("EXP-0017 plan object-summary hash disagrees")
    objects = [
        legacy._object(value, "plan object")
        for value in legacy._array(plan.get("object_plan_summaries"), "plan objects")
    ]
    if (
        sum(
            legacy._integer(item.get("records"), "object record count")
            for item in objects
        )
        != record_count
    ):
        raise NativePassbandError("EXP-0017 plan object counts disagree")
    counts = legacy._object(
        plan.get("candidate_valid_samples_by_stream"), "plan candidate counts"
    )
    units = legacy._object(plan.get("physical_unit_by_stream"), "plan units")
    if units != dict(sorted(base.EXP0017_SPEC.registered_units.items())):
        raise NativePassbandError("EXP-0017 plan unit contract changed")
    if set(counts) != set(base.REGISTERED_STREAMS.values()) or any(
        legacy._integer(value, "candidate count") <= 0 for value in counts.values()
    ):
        raise NativePassbandError("EXP-0017 plan candidate counts changed")
    summary = record._domain_hash(
        base.EXP0017_SPEC.plan_summary_hash_domain,
        [
            REGISTRATION_SHA256,
            configuration_sha256,
            receipt_sha256,
            record_rows_sha256,
            record_count,
            object_hash,
            counts,
            units,
            profile_preflight_sha256,
            plan["profile_rows_sha256"],
        ],
    )
    if plan.get("deterministic_summary_sha256") != summary:
        raise NativePassbandError("EXP-0017 compact-plan summary hash disagrees")


def _validate_manifest(
    manifest: JsonObject,
    *,
    configuration: JsonObject,
    configuration_sha256: str,
    receipt_sha256: str,
    profile_preflight_sha256: str,
    plan_sha256: str,
    plan: JsonObject,
) -> dict[str, JsonObject]:
    fields = {
        "schema_version",
        "exporter_identity",
        "evidence_class",
        "qualification",
        "exp0017_registration_sha256",
        "configuration_sha256",
        "receipt_sha256",
        "profile_preflight_sha256",
        "plan_sha256",
        "plan_record_rows_count",
        "plan_record_rows_sha256",
        "profile_rows_sha256",
        "corpus",
        "native_sample_rate_hz",
        "high_pass_hz",
        "low_pass_hz",
        "order_per_section",
        "warmup_samples",
        "lookahead_samples",
        "response_removed",
        "resampled",
        "orientation_applied",
        "files",
        "reference_order",
        "claim_limits",
        "deterministic_summary_sha256",
    }
    legacy._require_exact_fields(manifest, fields, "EXP-0017 manifest")
    if (
        manifest.get("schema_version") != base.EXP0017_PRODUCTION_SCHEMA
        or manifest.get("exporter_identity") != base.EXP0017_PRODUCTION_IDENTITY
        or manifest.get("evidence_class") != base.EVIDENCE_CLASS
        or manifest.get("qualification") != PRODUCTION_QUALIFICATION
        or manifest.get("exp0017_registration_sha256") != REGISTRATION_SHA256
        or manifest.get("configuration_sha256") != configuration_sha256
        or manifest.get("receipt_sha256") != receipt_sha256
        or manifest.get("profile_preflight_sha256") != profile_preflight_sha256
        or manifest.get("plan_sha256") != plan_sha256
        or manifest.get("plan_record_rows_count") != plan.get("record_rows_count")
        or manifest.get("plan_record_rows_sha256") != plan.get("record_rows_sha256")
        or manifest.get("profile_rows_sha256") != plan.get("profile_rows_sha256")
        or manifest.get("native_sample_rate_hz") != 100
        or manifest.get("high_pass_hz") != base.HIGH_PASS_HZ
        or manifest.get("low_pass_hz") != base.LOW_PASS_HZ
        or manifest.get("order_per_section") != base.FILTER_ORDER
        or manifest.get("warmup_samples") != base.WARMUP_SAMPLES
        or manifest.get("lookahead_samples") != 0
        or manifest.get("response_removed") is not False
        or manifest.get("resampled") is not False
        or manifest.get("orientation_applied") is not False
    ):
        raise NativePassbandError("EXP-0017 manifest lineage changed")
    configured_corpus = legacy._object(configuration.get("corpus"), "configured corpus")
    corpus = legacy._object(manifest.get("corpus"), "manifest corpus")
    legacy._require_exact_fields(
        corpus,
        {
            "provider_id",
            "archive_endpoint_id",
            "source_terms_id",
            "acquisition_receipt_schema",
            "acquisition_receipt_sha256",
            "manifest_sha256",
            "plan_id",
            "object_payloads_retained",
            "payloads_public_redistribution_authorized",
        },
        "manifest corpus",
    )
    if (
        corpus.get("provider_id") != "scedc-pds"
        or corpus.get("archive_endpoint_id") != "scedc-pds"
        or corpus.get("source_terms_id") != "scedc-aws-direct-grant/2026-08-16"
        or corpus.get("acquisition_receipt_schema")
        != configured_corpus.get("acquisition_receipt_schema")
        or corpus.get("acquisition_receipt_sha256") != receipt_sha256
        or corpus.get("manifest_sha256") != configured_corpus.get("manifest_sha256")
        or corpus.get("plan_id") != configured_corpus.get("plan_id")
        or corpus.get("object_payloads_retained") is not True
        or corpus.get("payloads_public_redistribution_authorized") is not False
    ):
        raise NativePassbandError("EXP-0017 manifest corpus changed")
    reference_order = legacy._object(manifest.get("reference_order"), "reference order")
    if reference_order != {
        "admitted_integers_must_be_read_first": True,
        "stationxml_reference_must_be_frozen_before_candidate_open": True,
        "candidate_file_contains_no_reference_input": True,
        "independent_private_raw_decode_authorized": False,
    }:
        raise NativePassbandError("EXP-0017 reference order changed")
    claims = legacy._object(manifest.get("claim_limits"), "manifest claims")
    true_claims = {
        "admitted_integer_samples_retained",
        "derived_scalar_and_passband_values_retained",
    }
    expected_claims = {
        "admitted_integer_samples_retained",
        "original_transport_payloads_retained",
        "derived_scalar_and_passband_values_retained",
        "public_redistribution_authorized",
        "response_removed",
        "broadband_physical_accuracy",
        "acceleration_velocity_equivalence",
        "cross_unit_amplitude_comparison",
        "detector_or_picker_selection",
        "protected_comparison",
        "captured_or_modeled_latency",
        "warning_capability",
        "operational_qualification",
    }
    legacy._require_exact_fields(claims, expected_claims, "manifest claims")
    if any(claims.get(name) is not (name in true_claims) for name in expected_claims):
        raise NativePassbandError("EXP-0017 manifest claims expanded")
    expected_files = (
        ("admitted-integers.json", ADMITTED_KIND),
        ("candidate-values.json", CANDIDATE_KIND),
    )
    values = legacy._array(manifest.get("files"), "manifest files")
    if len(values) != 2:
        raise NativePassbandError("EXP-0017 manifest file count changed")
    files: dict[str, JsonObject] = {}
    for value, (path, kind) in zip(values, expected_files, strict=True):
        item = legacy._object(value, "manifest file")
        legacy._require_exact_fields(
            item, {"relative_path", "artifact_kind", "sha256", "bytes"}, "manifest file"
        )
        if (
            item.get("relative_path") != path
            or item.get("artifact_kind") != kind
            or legacy._integer(item.get("bytes"), "manifest file bytes") <= 0
        ):
            raise NativePassbandError("EXP-0017 manifest file identity changed")
        legacy._sha256(item.get("sha256"), "manifest file SHA-256")
        files[path] = item
    core_order = (
        "schema_version",
        "exporter_identity",
        "evidence_class",
        "qualification",
        "exp0017_registration_sha256",
        "configuration_sha256",
        "receipt_sha256",
        "profile_preflight_sha256",
        "plan_sha256",
        "plan_record_rows_count",
        "plan_record_rows_sha256",
        "profile_rows_sha256",
        "corpus",
        "native_sample_rate_hz",
        "high_pass_hz",
        "low_pass_hz",
        "order_per_section",
        "warmup_samples",
        "lookahead_samples",
        "response_removed",
        "resampled",
        "orientation_applied",
        "files",
        "reference_order",
        "claim_limits",
    )
    core = {key: manifest[key] for key in core_order}
    if manifest.get("deterministic_summary_sha256") != base._rust_ordered_domain_hash(
        PRODUCTION_SUMMARY_HASH_DOMAIN, core
    ):
        raise NativePassbandError("EXP-0017 manifest summary hash disagrees")
    return files


def _validate_sidecar(
    artifact: JsonObject,
    *,
    admitted: bool,
    configuration_sha256: str,
    profile_preflight_sha256: str,
    plan_sha256: str,
    plan: JsonObject,
    serialized_artifact: bytes | None = None,
) -> None:
    common = {
        "schema_version",
        "artifact_kind",
        "exp0017_registration_sha256",
        "configuration_sha256",
        "profile_preflight_sha256",
        "plan_sha256",
        "plan_record_rows_count",
        "plan_record_rows_sha256",
        "profile_rows_sha256",
        "streams",
        "deterministic_summary_sha256",
    }
    fields = (
        common
        | {
            "reference_input_identity",
            "full_private_raw_decode_count",
            "production_scalar_or_filter_values_present",
        }
        if admitted
        else common | {"candidate_identity", "reference_input_present"}
    )
    label = "EXP-0017 admitted artifact" if admitted else "EXP-0017 candidate artifact"
    legacy._require_exact_fields(artifact, fields, label)
    identity_ok = (
        artifact.get("schema_version") == ADMITTED_SCHEMA
        and artifact.get("artifact_kind") == ADMITTED_KIND
        and artifact.get("reference_input_identity") == ADMITTED_IDENTITY
        and artifact.get("full_private_raw_decode_count") == 1
        and artifact.get("production_scalar_or_filter_values_present") is False
        if admitted
        else artifact.get("schema_version") == CANDIDATE_SCHEMA
        and artifact.get("artifact_kind") == CANDIDATE_KIND
        and artifact.get("candidate_identity") == CANDIDATE_IDENTITY
        and artifact.get("reference_input_present") is False
    )
    if (
        not identity_ok
        or artifact.get("exp0017_registration_sha256") != REGISTRATION_SHA256
        or artifact.get("configuration_sha256") != configuration_sha256
        or artifact.get("profile_preflight_sha256") != profile_preflight_sha256
        or artifact.get("plan_sha256") != plan_sha256
        or artifact.get("plan_record_rows_count") != plan.get("record_rows_count")
        or artifact.get("plan_record_rows_sha256") != plan.get("record_rows_sha256")
        or artifact.get("profile_rows_sha256") != plan.get("profile_rows_sha256")
    ):
        raise NativePassbandError(f"{label} lineage or separation boundary changed")
    core_order = (
        (
            "schema_version",
            "artifact_kind",
            "reference_input_identity",
            "exp0017_registration_sha256",
            "configuration_sha256",
            "profile_preflight_sha256",
            "plan_sha256",
            "plan_record_rows_count",
            "plan_record_rows_sha256",
            "profile_rows_sha256",
            "streams",
            "full_private_raw_decode_count",
            "production_scalar_or_filter_values_present",
        )
        if admitted
        else (
            "schema_version",
            "artifact_kind",
            "candidate_identity",
            "exp0017_registration_sha256",
            "configuration_sha256",
            "profile_preflight_sha256",
            "plan_sha256",
            "plan_record_rows_count",
            "plan_record_rows_sha256",
            "profile_rows_sha256",
            "streams",
            "reference_input_present",
        )
    )
    domain = ADMITTED_HASH_DOMAIN if admitted else CANDIDATE_HASH_DOMAIN
    if serialized_artifact is None:
        core = {key: artifact[key] for key in core_order}
        if artifact.get(
            "deterministic_summary_sha256"
        ) != base._rust_ordered_domain_hash(domain, core):
            raise NativePassbandError(f"{label} summary hash disagrees")
    else:
        _validate_serialized_sidecar_summary(
            serialized_artifact,
            domain,
            artifact.get("deterministic_summary_sha256"),
            label,
        )


def _validate_serialized_sidecar_summary(
    serialized: bytes, domain: bytes, parsed_summary: object, label: str
) -> None:
    """Verify the Rust flattened-core hash without reserializing float values."""
    if (
        not serialized.startswith(b"{")
        or not serialized.endswith(SERIALIZED_SUMMARY_SUFFIX)
        or serialized.count(SERIALIZED_SUMMARY_FIELD_PREFIX) != 1
    ):
        raise NativePassbandError(f"{label} serialized summary envelope changed")
    marker = serialized.index(SERIALIZED_SUMMARY_FIELD_PREFIX)
    summary_start = marker + len(SERIALIZED_SUMMARY_FIELD_PREFIX)
    embedded_bytes = serialized[summary_start : -len(SERIALIZED_SUMMARY_SUFFIX)]
    try:
        embedded = embedded_bytes.decode("ascii")
    except UnicodeDecodeError as error:
        raise NativePassbandError(f"{label} serialized summary is not ASCII") from error
    if (
        not isinstance(parsed_summary, str)
        or embedded != parsed_summary
        or len(embedded) != 64
        or any(character not in "0123456789abcdef" for character in embedded)
    ):
        raise NativePassbandError(f"{label} serialized summary field disagrees")
    serialized_core = serialized[:marker] + b"}"
    observed = hashlib.sha256(domain + serialized_core).hexdigest()
    if embedded != observed:
        raise NativePassbandError(f"{label} summary hash disagrees")


def _row_hash(row: JsonObject) -> list[object]:
    return [
        row["station_id"],
        row["interval_id"],
        row["fdsn"],
        row["object_content_sha256"],
        row["archive_record_ordinal"],
        row["record_sha256"],
        row["record_start_unix_nanos"],
        row["sample_count"],
        row["timing_precision_basis"],
        row["timing_quantum_nanos"],
        row["segment_index"],
        row["segment_sample_offset"],
        row["record_offset_bytes"],
        row["profile_id"],
    ]


def _candidate_count(row: JsonObject, bounds: tuple[int, int]) -> int:
    start, end = bounds
    count = 0
    sample_count = legacy._integer(row.get("sample_count"), "row sample count")
    record_start = legacy._utc_nanos(row.get("record_start_unix_nanos"), "record start")
    segment_start = legacy._integer(
        row.get("segment_sample_offset"), "segment sample offset"
    )
    for source_index in range(sample_count):
        timestamp = record_start + source_index * base.SAMPLE_PERIOD_NANOS
        if (
            start <= timestamp < end
            and segment_start + source_index >= base.WARMUP_SAMPLES
        ):
            count += 1
    return count


def _reconstruct_and_validate_plan_rows(
    admitted: JsonObject,
    plan: JsonObject,
    configuration: JsonObject,
) -> list[JsonObject]:
    partials: dict[tuple[str, str, str, str, int, str], JsonObject] = {}
    indices: dict[tuple[str, str, str, str, int, str], set[int]] = defaultdict(set)
    seen_samples: set[tuple[tuple[str, str, str, str, int, str], int]] = set()
    for stream_value in legacy._array(admitted.get("streams"), "admitted streams"):
        stream = legacy._object(stream_value, "admitted stream")
        station_id = legacy._string(stream.get("station_id"), "admitted station")
        fdsn = legacy._string(stream.get("fdsn"), "admitted FDSN")
        for frame_value in legacy._array(stream.get("frames"), "admitted frames"):
            frame = legacy._object(frame_value, "admitted frame")
            interval_id = legacy._string(frame.get("interval_id"), "frame interval")
            sample_count = len(
                legacy._array(frame.get("admitted_integer_values"), "admitted integers")
            )
            owners = base._expand_exp0014_owner_runs(
                frame, sample_count, base.EXP0017_SPEC
            )
            for owner in owners:
                object_sha256 = legacy._sha256(
                    owner.get("object_content_sha256"), "owner object SHA-256"
                )
                ordinal = legacy._integer(
                    owner.get("archive_record_ordinal"), "owner ordinal"
                )
                record_sha256 = legacy._sha256(
                    owner.get("record_sha256"), "owner record SHA-256"
                )
                source_index = legacy._integer(
                    owner.get("source_sample_index"), "owner source index"
                )
                source_timestamp = legacy._utc_nanos(
                    owner.get("source_timestamp_utc"), "owner source timestamp"
                )
                segment_offset = legacy._integer(
                    owner.get("segment_sample_offset"), "owner segment offset"
                )
                if source_index < 0 or segment_offset < source_index:
                    raise NativePassbandError(
                        "EXP-0017 owner source topology is invalid"
                    )
                key = (
                    station_id,
                    interval_id,
                    fdsn,
                    object_sha256,
                    ordinal,
                    record_sha256,
                )
                sample_identity = (key, source_index)
                if sample_identity in seen_samples:
                    raise NativePassbandError("EXP-0017 admitted source sample repeats")
                seen_samples.add(sample_identity)
                candidate: JsonObject = {
                    "station_id": station_id,
                    "interval_id": interval_id,
                    "fdsn": fdsn,
                    "object_content_sha256": object_sha256,
                    "archive_record_ordinal": ordinal,
                    "record_sha256": record_sha256,
                    "record_start_unix_nanos": (
                        source_timestamp - source_index * base.SAMPLE_PERIOD_NANOS
                    ),
                    "timing_precision_basis": legacy._string(
                        owner.get("timing_precision_basis"), "owner timing basis"
                    ),
                    "timing_quantum_nanos": legacy._integer(
                        owner.get("timing_quantum_nanos"), "owner timing quantum"
                    ),
                    "segment_index": legacy._integer(
                        owner.get("segment_index"), "owner segment index"
                    ),
                    "segment_sample_offset": segment_offset - source_index,
                    "record_offset_bytes": legacy._integer(
                        owner.get("record_offset_bytes"), "owner record offset"
                    ),
                    "profile_id": legacy._string(
                        owner.get("profile_id"), "owner profile"
                    ),
                }
                previous = partials.setdefault(key, candidate)
                if previous != candidate:
                    raise NativePassbandError(
                        "EXP-0017 admitted record provenance changed"
                    )
                indices[key].add(source_index)
    rows: list[JsonObject] = []
    for key, partial in partials.items():
        observed_indices = indices[key]
        if not observed_indices:
            raise NativePassbandError("EXP-0017 admitted record has no samples")
        sample_count = max(observed_indices) + 1
        if observed_indices != set(range(sample_count)):
            raise NativePassbandError("EXP-0017 admitted record is not complete")
        rows.append({**partial, "sample_count": sample_count})
    rows.sort(
        key=lambda row: (
            str(row["station_id"]),
            str(row["interval_id"]),
            str(row["fdsn"]),
            legacy._integer(row.get("archive_record_ordinal"), "row ordinal"),
        )
    )
    if len(rows) != legacy._integer(plan.get("record_rows_count"), "plan row count"):
        raise NativePassbandError("EXP-0017 admitted record count disagrees with plan")
    rows_hash = record._domain_hash(
        base.EXP0017_SPEC.record_rows_hash_domain, [_row_hash(row) for row in rows]
    )
    if rows_hash != plan.get("record_rows_sha256"):
        raise NativePassbandError(
            "EXP-0017 admitted record-row hash disagrees with plan"
        )

    bounds = base._configured_interval_bounds(configuration)
    grouped: dict[tuple[str, str, str, str], list[JsonObject]] = defaultdict(list)
    for row in rows:
        identity = (
            legacy._string(row.get("station_id"), "row station"),
            legacy._string(row.get("interval_id"), "row interval"),
            legacy._string(row.get("fdsn"), "row FDSN"),
            legacy._sha256(row.get("object_content_sha256"), "row object SHA-256"),
        )
        grouped[identity].append(row)
    summaries: list[JsonObject] = []
    stream_counts: Counter[str] = Counter()
    for identity in sorted(grouped):
        object_rows = grouped[identity]
        profile_counts = Counter(
            legacy._string(row.get("profile_id"), "row profile") for row in object_rows
        )
        if not set(profile_counts).issubset(base.EXP0017_PROFILE_IDS):
            raise NativePassbandError("EXP-0017 admitted profile is unregistered")
        candidates = sum(
            _candidate_count(row, bounds[identity[1]]) for row in object_rows
        )
        stream_counts[identity[2]] += candidates
        last = object_rows[-1]
        summaries.append(
            {
                "station_id": identity[0],
                "interval_id": identity[1],
                "fdsn": identity[2],
                "object_content_sha256": identity[3],
                "records": len(object_rows),
                "segments": max(
                    legacy._integer(row.get("segment_index"), "row segment")
                    for row in object_rows
                )
                + 1,
                "profile_counts": dict(sorted(profile_counts.items())),
                "first_record_start_unix_nanos": object_rows[0][
                    "record_start_unix_nanos"
                ],
                "last_record_end_exclusive_unix_nanos": (
                    legacy._utc_nanos(last.get("record_start_unix_nanos"), "last start")
                    + legacy._integer(last.get("sample_count"), "last sample count")
                    * base.SAMPLE_PERIOD_NANOS
                ),
                "candidate_valid_samples": candidates,
                "record_rows_sha256": record._domain_hash(
                    PLAN_OBJECT_RECORD_ROWS_HASH_DOMAIN,
                    [_row_hash(row) for row in object_rows],
                ),
            }
        )
    if summaries != plan.get("object_plan_summaries"):
        raise NativePassbandError(
            "EXP-0017 admitted object topology disagrees with plan"
        )
    if dict(sorted(stream_counts.items())) != plan.get(
        "candidate_valid_samples_by_stream"
    ):
        raise NativePassbandError(
            "EXP-0017 admitted candidate counts disagree with plan"
        )
    return rows


def evaluate_run(args: argparse.Namespace) -> JsonObject:
    """Run one exact-bound fresh EXP-0017 comparison."""
    namespace = args
    object_root = legacy._absolute_argument_path(namespace.object_root, "object root")
    receipt_path = legacy._absolute_argument_path(namespace.receipt, "receipt")
    configuration_path = legacy._absolute_argument_path(
        namespace.configuration, "configuration"
    )
    registration_path = legacy._absolute_argument_path(
        namespace.registration, "EXP-0017 registration"
    )
    review_criteria_path = legacy._absolute_argument_path(
        namespace.review_criteria, "EXP-0017 review criteria"
    )
    if not namespace.profile_preflight or not namespace.profile_preflight_sha256:
        raise NativePassbandError("EXP-0017 evaluation requires its profile preflight")
    profile_preflight_path = legacy._absolute_argument_path(
        namespace.profile_preflight, "EXP-0017 profile preflight"
    )
    plan_path = legacy._absolute_argument_path(namespace.plan, "EXP-0017 plan")
    manifest_path = legacy._absolute_argument_path(
        namespace.production_export, "EXP-0017 production manifest"
    )
    diagnostic_directory = legacy._absolute_argument_path(
        namespace.diagnostic_directory, "EXP-0017 diagnostics"
    )
    output_path = legacy._absolute_argument_path(namespace.output, "EXP-0017 output")
    for path, label in (
        (object_root, "object root"),
        (receipt_path, "receipt"),
        (profile_preflight_path, "EXP-0017 profile preflight"),
        (plan_path, "EXP-0017 plan"),
        (manifest_path, "EXP-0017 production manifest"),
    ):
        legacy._require_private_path(path, label, existing=True)
    legacy._require_private_path(output_path, "EXP-0017 output", existing=False)
    legacy._require_private_path(
        diagnostic_directory, "EXP-0017 diagnostics", existing=False
    )
    if output_path.exists() or diagnostic_directory.exists():
        raise NativePassbandError("EXP-0017 outputs must be new and no-clobber")
    base._require_exp0014_evaluator_parent(
        profile_preflight_path,
        plan_path,
        manifest_path,
        diagnostic_directory,
        output_path,
    )
    if namespace.registration_sha256 != REGISTRATION_SHA256:
        raise NativePassbandError("EXP-0017 registration hash is not frozen")
    base._require_registered_corpus_hashes(
        namespace.receipt_sha256, namespace.configuration_sha256
    )
    if namespace.review_criteria_sha256 != base.REVIEW_CRITERIA_SHA256:
        raise NativePassbandError("EXP-0017 review-criteria hash is not frozen")
    if (
        profile_preflight_path.stat().st_size + plan_path.stat().st_size
        > MAX_PREFLIGHT_PLAN_BYTES
    ):
        raise NativePassbandError("EXP-0017 preflight and plan exceed 16 MiB")

    receipt = legacy._read_bound_json(receipt_path, namespace.receipt_sha256, "receipt")
    configuration = legacy._read_bound_json(
        configuration_path, namespace.configuration_sha256, "configuration"
    )
    registration = legacy._read_bound_json(
        registration_path, namespace.registration_sha256, "EXP-0017 registration"
    )
    criteria = legacy._read_bound_json(
        review_criteria_path,
        namespace.review_criteria_sha256,
        "EXP-0017 review criteria",
    )
    profile_preflight = legacy._read_bound_json(
        profile_preflight_path,
        namespace.profile_preflight_sha256,
        "EXP-0017 profile preflight",
    )
    plan = legacy._read_bound_json(plan_path, namespace.plan_sha256, "EXP-0017 plan")
    manifest = legacy._read_bound_json(
        manifest_path,
        namespace.production_export_sha256,
        "EXP-0017 production manifest",
    )
    _validate_registration(registration)
    review = base._validate_review_criteria(criteria)
    _validate_profile_preflight(
        profile_preflight,
        configuration_sha256=namespace.configuration_sha256,
        receipt_sha256=namespace.receipt_sha256,
    )
    _validate_compact_plan(
        plan,
        configuration_sha256=namespace.configuration_sha256,
        receipt_sha256=namespace.receipt_sha256,
        profile_preflight_sha256=namespace.profile_preflight_sha256,
        profile_preflight=profile_preflight,
    )
    descriptors = _validate_manifest(
        manifest,
        configuration=configuration,
        configuration_sha256=namespace.configuration_sha256,
        receipt_sha256=namespace.receipt_sha256,
        profile_preflight_sha256=namespace.profile_preflight_sha256,
        plan_sha256=namespace.plan_sha256,
        plan=plan,
    )
    production_directory = manifest_path.parent
    admitted_path = production_directory / "admitted-integers.json"
    admitted, admitted_sha256, admitted_bytes = base._read_exp0014_sidecar(
        admitted_path,
        descriptors["admitted-integers.json"],
        "EXP-0017 admitted integers",
    )
    admitted_serialized = legacy._read_bound_file(
        admitted_path, admitted_sha256, "EXP-0017 admitted integers"
    )
    _validate_sidecar(
        admitted,
        admitted=True,
        configuration_sha256=namespace.configuration_sha256,
        profile_preflight_sha256=namespace.profile_preflight_sha256,
        plan_sha256=namespace.plan_sha256,
        plan=plan,
        serialized_artifact=admitted_serialized,
    )
    del admitted_serialized
    plan_rows = _reconstruct_and_validate_plan_rows(admitted, plan, configuration)

    # Only admitted integer values and independently parsed StationXML are used
    # to create and hash the reference. Candidate values are still unopened.
    inventories = base._read_inventories(object_root, receipt, configuration)
    references, reference_freeze = base._build_exp0014_references(
        admitted,
        admitted_sha256,
        plan,
        configuration,
        inventories,
        spec=base.EXP0017_SPEC,
        plan_rows_override=plan_rows,
    )

    candidate_path = production_directory / "candidate-values.json"
    candidate, candidate_sha256, candidate_bytes = base._read_exp0014_sidecar(
        candidate_path,
        descriptors["candidate-values.json"],
        "EXP-0017 candidate values",
    )
    candidate_serialized = legacy._read_bound_file(
        candidate_path, candidate_sha256, "EXP-0017 candidate values"
    )
    _validate_sidecar(
        candidate,
        admitted=False,
        configuration_sha256=namespace.configuration_sha256,
        profile_preflight_sha256=namespace.profile_preflight_sha256,
        plan_sha256=namespace.plan_sha256,
        plan=plan,
        serialized_artifact=candidate_serialized,
    )
    del candidate_serialized
    combined_streams = base._combine_exp0014_streams(admitted, candidate)
    interval_bounds = base._configured_interval_bounds(configuration)
    metrics: dict[str, JsonObject] = {}
    comparisons: dict[str, base.StreamComparison] = {}
    for stream in combined_streams:
        metric, comparison = base._compare_stream(
            stream, references, interval_bounds, base.EXP0017_SPEC
        )
        if comparison.fdsn in metrics:
            raise NativePassbandError("EXP-0017 candidate repeats a stream")
        metrics[comparison.fdsn] = metric
        comparisons[comparison.fdsn] = comparison
    if set(metrics) != set(base.REGISTERED_STREAMS.values()):
        raise NativePassbandError("EXP-0017 candidate omits a registered stream")
    numerical_verdict = base._numerical_verdict(metrics)

    preflight_bytes = profile_preflight_path.stat().st_size
    plan_bytes = plan_path.stat().st_size
    manifest_bytes = manifest_path.stat().st_size
    production_bytes = manifest_bytes + admitted_bytes + candidate_bytes
    committed_before_diagnostics = preflight_bytes + plan_bytes + production_bytes
    diagnostics = base._write_review_aids(
        diagnostic_directory,
        comparisons,
        review,
        configuration,
        MAX_PRIVATE_ARTIFACT_BYTES - committed_before_diagnostics,
        base.EXP0017_SPEC,
    )
    if diagnostics.get("diagnostic_schema_version") != diagnostic.SCHEMA_VERSION:
        raise NativePassbandError("EXP-0017 diagnostic identity changed")
    if diagnostics.get("review_aid_identity") != review_aid.IDENTITY:
        raise NativePassbandError("EXP-0017 review-aid identity changed")
    required_review_selection = legacy._string(
        diagnostics.get("required_selection_status"), "review selection status"
    )
    physical_review_status = (
        "pending_human_review"
        if required_review_selection == "available"
        else "insufficient_evidence_missing_review_class"
    )
    scientific_gate_c1 = (
        "fail_stage_two_numerical_threshold"
        if numerical_verdict == "fail"
        else "insufficient_evidence_stage_two_numerical_or_sample_floor"
        if numerical_verdict == "insufficient_evidence"
        else "insufficient_evidence_missing_review_class"
        if required_review_selection != "available"
        else "insufficient_evidence_pending_physical_review"
    )
    claim_limits: JsonObject = {
        "universal_miniseed_equivalence": False,
        "FDSN_conformance_of_nonzero_reserved_octet": False,
        "private_record_physical_truth": False,
        "response_removal": False,
        "broadband_physical_accuracy": False,
        "acceleration_velocity_equivalence": False,
        "cross_unit_amplitude_comparison": False,
        "detector_threshold_tuning": False,
        "detector_or_picker_selection": False,
        "protected_comparison": False,
        "captured_or_modeled_latency": False,
        "warning_time": False,
        "warning_capability": False,
        "operational_qualification": False,
        "official_alert_equivalence": False,
    }
    result: JsonObject = {
        "schema_version": base.EXP0017_RESULT_SCHEMA,
        "evaluator_identity": base.EXP0017_EVALUATOR_IDENTITY,
        "evidence_class": base.EVIDENCE_CLASS,
        "qualification": (
            "registered observed-profile-qualified admitted-sample same-unit "
            "comparison; not universal decode equivalence, FDSN conformance of "
            "legacy reserved octets, response removal, detector accuracy, latency, "
            "warning, protected, or operational qualification"
        ),
        "input_sha256": {
            "receipt": namespace.receipt_sha256,
            "configuration": namespace.configuration_sha256,
            "exp0017_registration": namespace.registration_sha256,
            "review_criteria": namespace.review_criteria_sha256,
            "profile_preflight": namespace.profile_preflight_sha256,
            "value_free_plan": namespace.plan_sha256,
            "production_manifest": namespace.production_export_sha256,
            "admitted_integer_reference_input": admitted_sha256,
            "candidate_values": candidate_sha256,
        },
        "runtime": {
            "python": platform.python_version(),
            "numpy": np.__version__,
            "scipy": scipy.__version__,
            "obspy": obspy.__version__,
            "platform": platform.platform(),
            "network_access_used": False,
        },
        "record_plan": {
            "record_rows": len(plan_rows),
            "record_rows_emitted_by_plan": False,
            "record_rows_reconstructed_from_admitted_provenance": True,
            "record_rows_sha256": plan["record_rows_sha256"],
            "object_plan_summaries_sha256": plan["object_plan_summaries_sha256"],
            "candidate_valid_samples_by_stream": plan[
                "candidate_valid_samples_by_stream"
            ],
            "profile_rows_sha256": plan["profile_rows_sha256"],
            "profile_classification_before_amplitudes": True,
            "qualified_header_preflight_and_full_decode_topology_equal": True,
            "waveform_amplitudes_used_to_build_plan": False,
            "evaluator_reopened_waveform_payloads": False,
        },
        "reference_freeze": reference_freeze,
        "reference_order": {
            "admitted_integers_opened_before_stationxml_reference": True,
            (
                "reference_topology_scalar_and_filter_outputs_hashed_before_"
                "candidate_open"
            ): True,
            "candidate_file_contains_no_reference_input": True,
            "independent_private_raw_decode_performed": False,
            "production_full_private_raw_decode_count": 1,
        },
        "filter_contract": {
            "identity": "scipy.signal.butter+sosfilt/1.18.0",
            "sample_rate_hz": base.SAMPLE_RATE_HZ,
            "high_pass_order": base.FILTER_ORDER,
            "high_pass_hz": base.HIGH_PASS_HZ,
            "low_pass_order": base.FILTER_ORDER,
            "low_pass_hz": base.LOW_PASS_HZ,
            "warmup_samples": base.WARMUP_SAMPLES,
            "lookahead_samples": 0,
            "response_removed": False,
            "resampled": False,
            "orientation_applied": False,
        },
        "typed_unit_contract": dict(sorted(base.EXP0017_SPEC.registered_units.items())),
        "cross_unit_numerical_comparison": False,
        "profile_coverage": {
            "observed_profile_counts": profile_preflight["observed_profile_counts"],
            "all_observed_records_qualified": True,
            "unqualified_profile_count": 0,
            "nonzero_reserved_octet_interpreted_semantically": False,
            "nonzero_reserved_octet_FDSN_conformance_claimed": False,
        },
        "natural_record_comparisons": metrics,
        "reference_warning_counts": {},
        "review_selection": diagnostics,
        "stage_two_numerical_verdict": numerical_verdict,
        "physical_review_status": physical_review_status,
        "scientific_gate_c1": scientific_gate_c1,
        "detector_or_picker_selection_authorized": False,
        "claim_limits": claim_limits,
    }
    result["deterministic_summary_sha256"] = record._domain_hash(
        base.EXP0017_SPEC.result_hash_domain, result
    )
    encoded = base._encoded_json(result)
    total = (
        committed_before_diagnostics
        + len(encoded)
        + legacy._integer(diagnostics.get("total_bytes"), "diagnostic bytes")
    )
    if total > MAX_PRIVATE_ARTIFACT_BYTES:
        shutil.rmtree(diagnostic_directory, ignore_errors=True)
        raise NativePassbandError("EXP-0017 private artifact cap exceeded")
    try:
        legacy._atomic_write_new(output_path, encoded)
    except BaseException:
        shutil.rmtree(diagnostic_directory, ignore_errors=True)
        raise
    return result


def main() -> int:
    """Run the frozen EXP-0017 independent comparison command."""
    try:
        result = evaluate_run(base.build_parser(__doc__).parse_args())
    except (OSError, NativePassbandError, ValueError, legacy.StageTwoError) as error:
        print(f"EXP-0017 comparison failed: {error}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "schema_version": result["schema_version"],
                "evaluator_identity": result["evaluator_identity"],
                "stage_two_numerical_verdict": result["stage_two_numerical_verdict"],
                "scientific_gate_c1": result["scientific_gate_c1"],
                "deterministic_summary_sha256": result["deterministic_summary_sha256"],
            },
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
