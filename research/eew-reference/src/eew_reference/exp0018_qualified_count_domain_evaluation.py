"""Independent zero-miniSEED-decode evaluator for EXP-0018 production artifacts.

The command opens the admitted integer and metadata-provenance sidecar first,
independently parses StationXML, designs the frozen SciPy SOS cascade, rebuilds
and hashes every reference value and reset row, and only then opens the Rust
candidate-value sidecar. It makes no latency, detector, warning, protected, or
operational claim.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import shutil
import struct
import sys
import tempfile
from collections import Counter
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any, Final, cast

import numpy as np
import numpy.typing as npt
import obspy  # type: ignore[import-untyped]
import scipy  # type: ignore[import-untyped]
from obspy.core.inventory import Inventory  # type: ignore[import-untyped]
from PIL import Image
from scipy import signal

from . import exp0018_qualified_count_domain_diagnostic as diagnostic
from . import exp0018_qualified_count_domain_plan as plan_contract
from . import exp0018_qualified_count_domain_public_fixture as public
from . import exp0018_qualified_count_domain_review as review_aid
from . import gate_a_native_passband as base
from . import gate_a_stage_two as legacy

JsonObject = dict[str, Any]
FloatArray = npt.NDArray[np.float64]
Int32Array = npt.NDArray[np.int32]
Int64Array = npt.NDArray[np.int64]

REGISTRATION_SHA256: Final = plan_contract.REGISTRATION_SHA256
REGISTRATION_SCHEMA: Final = (
    "eew.exp0018-qualified-count-domain-passband-registration/1"
)
REGISTRATION_STATUS: Final = "registered_before_public_implementation_or_private_access"
REVIEW_CRITERIA_SHA256: Final = (
    "4e19722cc35819528d8bbb3b75d6a1514eda0a7bf19ed261d79c4c42012258a9"
)
RECEIPT_SHA256: Final = base.RECEIPT_SHA256
CONFIGURATION_SHA256: Final = base.CONFIGURATION_SHA256
PRODUCTION_SCHEMA: Final = "eew.exp0018-qualified-count-domain-production/1"
PRODUCTION_IDENTITY: Final = (
    "eew-core/exp0018-qualified-count-domain-production-export/1"
)
ADMITTED_SCHEMA: Final = "eew.exp0018-qualified-count-domain-admitted-integers/1"
ADMITTED_IDENTITY: Final = "eew-core/exp0018-qualified-count-domain-admitted-integers/1"
CANDIDATE_SCHEMA: Final = "eew.exp0018-qualified-count-domain-candidate-values/1"
CANDIDATE_IDENTITY: Final = "eew-core/exp0018-qualified-count-domain-candidate-values/1"
ADMITTED_KIND: Final = "exp0018_admitted_integer_reference_input"
CANDIDATE_KIND: Final = "exp0018_production_candidate_values"
RESULT_SCHEMA: Final = "eew.exp0018-qualified-count-domain-evaluation/1"
EVALUATOR_IDENTITY: Final = "eew-reference/exp0018-qualified-count-domain-evaluation/1"
INDEPENDENT_REFERENCE_IDENTITY: Final = (
    "eew-reference/exp0018-qualified-count-domain-passband/1"
)
EVIDENCE_CLASS: Final = "historical_scientific_replay_without_latency_claim"
PRODUCTION_HASH_DOMAIN: Final = b"eew-exp0018-qualified-count-domain-production-v1\0"
ADMITTED_HASH_DOMAIN: Final = (
    b"eew-exp0018-qualified-count-domain-admitted-integers-v1\0"
)
CANDIDATE_HASH_DOMAIN: Final = (
    b"eew-exp0018-qualified-count-domain-candidate-values-v1\0"
)
FRAME_TOPOLOGY_HASH_DOMAIN: Final = (
    b"eew-exp0018-qualified-count-domain-frame-topology-v1\0"
)
PRODUCT_FRAME_ROWS_HASH_DOMAIN: Final = (
    b"eew-exp0018-qualified-count-domain-product-frame-rows-v1\0"
)
INPUT_BASIS_HASH_DOMAIN: Final = b"eew-exp0018-qualified-count-domain-input-basis-v1\0"
RECORD_ROWS_HASH_DOMAIN: Final = b"eew-exp0018-qualified-count-domain-record-rows-v1\0"
REFERENCE_FREEZE_HASH_DOMAIN: Final = (
    b"eew-exp0018-qualified-count-domain-reference-freeze-v1\0"
)
REVIEW_SELECTION_HASH_DOMAIN: Final = (
    b"eew-exp0018-qualified-count-domain-review-selection-v1\0"
)
RESULT_HASH_DOMAIN: Final = b"eew-exp0018-qualified-count-domain-evaluation-v1\0"
SERIALIZED_SUMMARY_FIELD_PREFIX: Final = b',"deterministic_summary_sha256":"'
SERIALIZED_SUMMARY_SUFFIX: Final = b'"}\n'
MAXIMUM_PREFLIGHT_AND_PLAN_BYTES: Final = 8_388_608
MAXIMUM_PRODUCTION_BYTES: Final = 83_886_080
MAXIMUM_DIAGNOSTIC_BYTES: Final = 33_554_432
MAXIMUM_RESULT_BYTES: Final = 1_048_576
MAXIMUM_ALL_PRIVATE_OUTPUTS_BYTES: Final = 134_217_728
SAMPLE_RATE_HZ: Final = 100.0
SAMPLE_PERIOD_NANOS: Final = 10_000_000
WARMUP_SAMPLES: Final = 150
FIRST_SAMPLE_ANCHOR_IDENTITY: Final = "first_sample_constant_prehistory/1"
SAMPLE_FLOOR: Final = 30_000
REVIEW_WINDOW_SAMPLES: Final = 6_000
REVIEW_WINDOW_NANOS: Final = 60_000_000_000
REFERENCE_RMS_FLOOR: Final = 1.0e-12
COEFFICIENT_TOLERANCE: Final = 5.0e-15
OUTPUT_ABSOLUTE_TOLERANCE: Final = 5.0e-9
OUTPUT_RELATIVE_TOLERANCE: Final = 5.0e-12
NRMSE_MAXIMUM: Final = 1.0e-9
RATIO_MINIMUM: Final = 0.999999999
RATIO_MAXIMUM: Final = 1.000000001
PEARSON_MINIMUM: Final = 0.999999999999
REQUIRED_STREAMS: Final = {"CI.GSC.--.HNZ", "CI.PASC.00.HHZ"}
REQUIRED_UNITS: Final = {"CI.GSC.--.HNZ": "M/S**2", "CI.PASC.00.HHZ": "M/S"}
OWNER_RUN_FIELD_ORDER: Final = [
    "frame_first_index",
    "count",
    "object_content_sha256",
    "record_sha256",
    "archive_record_ordinal",
    "source_first_sample_index",
    "source_first_timestamp_unix_nanos",
    "timing_precision_basis",
    "timing_quantum_nanos",
    "record_offset_bytes",
    "profile_id",
    "segment_index",
    "segment_first_sample_offset",
    "input_basis_sha256",
]
PRODUCT_FRAME_HASH_ROW_FIELD_ORDER: Final = [
    "window_first_index",
    "sample_count",
    "observed_profile_id",
    "raw_record_sha256",
    "source_first_sample_index",
    "output_start_unix_nanos",
    "continuity",
    "validity",
    "input_basis_sha256",
    "input_count_bits_sha256",
    "output_value_bits_sha256",
]
CONTINUITY_OCCURRENCE_FIELD_ORDER: Final = ["window_first_index", "continuity"]


class QualifiedCountEvaluationError(RuntimeError):
    """Fail-closed EXP-0018 evaluation boundary."""


@dataclass(frozen=True)
class OwnerRun:
    """One compact exact source-owner row from the admitted sidecar."""

    frame_first_index: int
    count: int
    object_sha256: str
    record_sha256: str
    archive_record_ordinal: int
    source_first_index: int
    source_first_timestamp: int
    timing_basis: str
    timing_quantum_nanos: int
    record_offset_bytes: int
    profile_id: str
    segment_index: int
    segment_first_offset: int
    basis_sha256: str

    def as_row(self) -> list[object]:
        """Return the exact compact Rust serialization order."""
        return [
            self.frame_first_index,
            self.count,
            self.object_sha256,
            self.record_sha256,
            self.archive_record_ordinal,
            self.source_first_index,
            self.source_first_timestamp,
            self.timing_basis,
            self.timing_quantum_nanos,
            self.record_offset_bytes,
            self.profile_id,
            self.segment_index,
            self.segment_first_offset,
            self.basis_sha256,
        ]


@dataclass(frozen=True)
class ProductSliceReference:
    """Candidate-independent topology prefix and SciPy values for one raw slice."""

    row_without_output_hash: tuple[object, ...]
    reference_values: FloatArray


@dataclass(frozen=True)
class ReferenceFrame:
    """Frozen candidate-independent values and topology for one component frame."""

    frame_ordinal: int
    frame_topology_sha256: str
    interval_id: str
    window_start_unix_nanos: int
    window_end_exclusive_unix_nanos: int
    component_first_sample_index: int
    owners: tuple[OwnerRun, ...]
    raw_counts: Int32Array
    product_slices: tuple[ProductSliceReference, ...]
    filtered: FloatArray
    comparison_indices: Int64Array
    continuity_occurrences: tuple[list[object], ...]


@dataclass(frozen=True)
class ReferenceStream:
    """Frozen independent reference for one exact registered stream."""

    station_id: str
    fdsn: str
    frames: tuple[ReferenceFrame, ...]
    valid_samples: int


@dataclass(frozen=True)
class ReferenceBundle:
    """All frozen references plus the exact reconstructed record plan."""

    streams: dict[str, ReferenceStream]
    record_rows: tuple[list[object], ...]
    freeze_sha256: str
    coefficient_vector: FloatArray
    profile_counts: dict[str, int]


@dataclass(frozen=True)
class CandidateEvaluation:
    """Validated candidate metrics and values retained only for frozen review aids."""

    metrics: dict[str, JsonObject]
    frame_values: dict[str, tuple[FloatArray, ...]]


def _sha256_bytes(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def _read_bound_file(
    path: Path, expected_sha256: str, maximum: int, label: str
) -> bytes:
    if not path.is_absolute() or not path.is_file() or path.is_symlink():
        raise QualifiedCountEvaluationError(f"{label} must be an absolute regular file")
    if path.stat().st_size > maximum:
        raise QualifiedCountEvaluationError(f"{label} exceeds its byte cap")
    value = path.read_bytes()
    if len(value) > maximum or _sha256_bytes(value) != expected_sha256:
        raise QualifiedCountEvaluationError(f"{label} size or SHA-256 changed")
    return value


def _read_bound_json(
    path: Path, expected_sha256: str, maximum: int, label: str
) -> tuple[bytes, JsonObject]:
    value = _read_bound_file(path, expected_sha256, maximum, label)

    def reject_constant(constant: str) -> None:
        raise ValueError(f"non-finite JSON constant {constant}")

    def unique_object(pairs: list[tuple[str, Any]]) -> JsonObject:
        result: JsonObject = {}
        for key, item in pairs:
            if key in result:
                raise ValueError(f"duplicate JSON key {key}")
            result[key] = item
        return result

    try:
        parsed = json.loads(
            value.decode("utf-8"),
            object_pairs_hook=unique_object,
            parse_constant=reject_constant,
        )
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
        raise QualifiedCountEvaluationError(
            f"{label} is not strict UTF-8 JSON"
        ) from error
    return value, legacy._object(parsed, label)


def _validate_serialized_summary(
    serialized: bytes, domain: bytes, parsed_summary: object, label: str
) -> None:
    if (
        not serialized.startswith(b"{")
        or not serialized.endswith(SERIALIZED_SUMMARY_SUFFIX)
        or serialized.count(SERIALIZED_SUMMARY_FIELD_PREFIX) != 1
    ):
        raise QualifiedCountEvaluationError(f"{label} summary envelope changed")
    marker = serialized.index(SERIALIZED_SUMMARY_FIELD_PREFIX)
    summary_start = marker + len(SERIALIZED_SUMMARY_FIELD_PREFIX)
    embedded_bytes = serialized[summary_start : -len(SERIALIZED_SUMMARY_SUFFIX)]
    try:
        embedded = embedded_bytes.decode("ascii")
    except UnicodeDecodeError as error:
        raise QualifiedCountEvaluationError(f"{label} summary is not ASCII") from error
    if (
        not isinstance(parsed_summary, str)
        or embedded != parsed_summary
        or len(embedded) != 64
        or any(character not in "0123456789abcdef" for character in embedded)
    ):
        raise QualifiedCountEvaluationError(f"{label} summary field changed")
    observed = hashlib.sha256(domain + serialized[:marker] + b"}").hexdigest()
    if observed != embedded:
        raise QualifiedCountEvaluationError(f"{label} summary hash disagrees")


def _validate_registration(registration: JsonObject) -> None:
    expected_fields = {
        "schema_version",
        "experiment_id",
        "status",
        "date_registered",
        "gate",
        "decision_basis",
        "predecessor_lineage",
        "materially_new_variable",
        "immutable_development_inputs",
        "qualified_profile_contract",
        "fresh_candidate_identities",
        "production_representation_contract",
        "product_reachability_contract",
        "causal_information_budget",
        "independent_reference_contract",
        "registered_metrics",
        "real_record_review",
        "resource_and_process_boundary",
        "public_prerequisites_before_execution_binding",
        "implementation_boundary",
        "registered_command_identities",
        "execution_order",
        "verdicts",
        "stop_rules",
        "claim_limits",
        "execution_state_at_registration",
        "completion_matrix_effect_at_registration",
        "next_bounded_action",
    }
    legacy._require_exact_fields(registration, expected_fields, "EXP-0018 registration")
    if (
        registration.get("schema_version") != REGISTRATION_SCHEMA
        or registration.get("experiment_id") != "EXP-0018"
        or registration.get("status") != REGISTRATION_STATUS
    ):
        raise QualifiedCountEvaluationError("EXP-0018 registration identity changed")
    immutable = legacy._object(
        registration.get("immutable_development_inputs"), "immutable inputs"
    )
    streams = {
        legacy._string(legacy._object(item, "registered stream").get("fdsn"), "FDSN")
        for item in legacy._array(immutable.get("streams"), "registered streams")
    }
    if (
        immutable.get("receipt_sha256") != RECEIPT_SHA256
        or immutable.get("run_configuration_sha256") != CONFIGURATION_SHA256
        or immutable.get("protected_access_authorized") is not False
        or streams != REQUIRED_STREAMS
        or immutable.get("both_streams_required") is not True
    ):
        raise QualifiedCountEvaluationError("EXP-0018 immutable input binding changed")
    identities = legacy._object(
        registration.get("fresh_candidate_identities"), "fresh identities"
    )
    expected_identities = {
        "product_frame_schema": "eew.qualified-count-detector-input-frame/1",
        "product_frame_identity": "eew-core/qualified-count-detector-input/1",
        "station_adapter_identity": "eew-station/qualified-count-detector-adapter/1",
        "public_fixture_schema": "eew.exp0018-qualified-count-domain-public-fixture/1",
        "public_fixture_identity": (
            "eew-xtask/exp0018-qualified-count-domain-public-fixture/1"
        ),
        "profile_preflight_schema": plan_contract.PROFILE_SCHEMA,
        "profile_preflight_identity": plan_contract.PROFILE_IDENTITY,
        "value_free_plan_schema": plan_contract.PLAN_SCHEMA,
        "planner_identity": plan_contract.PLAN_IDENTITY,
        "production_manifest_schema": PRODUCTION_SCHEMA,
        "production_exporter_identity": PRODUCTION_IDENTITY,
        "admitted_integer_schema": ADMITTED_SCHEMA,
        "candidate_values_schema": CANDIDATE_SCHEMA,
        "independent_reference_identity": INDEPENDENT_REFERENCE_IDENTITY,
        "evaluation_schema": RESULT_SCHEMA,
        "evaluator_identity": EVALUATOR_IDENTITY,
        "diagnostic_schema": diagnostic.SCHEMA_VERSION,
        "diagnostic_identity": diagnostic.IDENTITY,
        "review_aid_schema": review_aid.SCHEMA_VERSION,
        "review_aid_identity": review_aid.IDENTITY,
        "predecessor_artifact_accepted_as_EXP_0018_input": False,
    }
    if identities != expected_identities:
        raise QualifiedCountEvaluationError("EXP-0018 fresh identities changed")
    independent = legacy._object(
        registration.get("independent_reference_contract"), "independent reference"
    )
    resources = legacy._object(
        registration.get("resource_and_process_boundary"), "resource boundary"
    )
    metrics = legacy._object(registration.get("registered_metrics"), "metrics")
    commands = legacy._object(
        registration.get("registered_command_identities"), "registered commands"
    )
    if (
        independent.get("private_miniSEED_decode_count") != 0
        or independent.get("StationXML_sensitivity_used_numerically") is not False
        or independent.get("warmup_samples") != WARMUP_SAMPLES
        or independent.get("lookahead_samples") != 0
        or resources.get("maximum_profile_preflight_and_value_free_plan_bytes")
        != MAXIMUM_PREFLIGHT_AND_PLAN_BYTES
        or resources.get("maximum_production_directory_bytes")
        != MAXIMUM_PRODUCTION_BYTES
        or resources.get("maximum_diagnostic_bytes") != MAXIMUM_DIAGNOSTIC_BYTES
        or resources.get("maximum_result_bytes") != MAXIMUM_RESULT_BYTES
        or resources.get("maximum_all_private_outputs_bytes")
        != MAXIMUM_ALL_PRIVATE_OUTPUTS_BYTES
        or resources.get("production_private_record_decode_count_maximum") != 1
        or resources.get("independent_reference_private_record_decode_count") != 0
        or metrics.get("minimum_valid_comparison_samples_per_stream") != SAMPLE_FLOOR
        or metrics.get("coefficient_maximum_absolute_error") != COEFFICIENT_TOLERANCE
        or commands
        != {
            "profile_preflight_subcommand": (
                "event-rich-exp0018-qualified-count-profile-preflight"
            ),
            "value_free_plan_subcommand": (
                "event-rich-exp0018-qualified-count-domain-plan"
            ),
            "production_export_subcommand": (
                "event-rich-exp0018-qualified-count-domain-export"
            ),
            "independent_evaluator_module": (
                "eew_reference.exp0018_qualified_count_domain_evaluation"
            ),
            "diagnostic_module": (
                "eew_reference.exp0018_qualified_count_domain_diagnostic"
            ),
            "review_module": "eew_reference.exp0018_qualified_count_domain_review",
        }
    ):
        raise QualifiedCountEvaluationError("EXP-0018 execution contract changed")


def _validate_review_criteria(criteria: JsonObject) -> JsonObject:
    legacy._require_exact_fields(
        criteria,
        {
            "schema_version",
            "experiment_id",
            "packages",
            "representation",
            "natural_limits",
            "review_plan",
            "artifact_contract",
            "claim_limits",
        },
        "EXP-0018 review criteria",
    )
    representation = legacy._object(criteria.get("representation"), "representation")
    limits = legacy._object(criteria.get("natural_limits"), "natural limits")
    artifacts = legacy._object(criteria.get("artifact_contract"), "artifact contract")
    claims = legacy._object(criteria.get("claim_limits"), "review claim limits")
    if (
        criteria.get("schema_version")
        != "eew.exp0018-qualified-count-domain-passband-review-criteria/1"
        or criteria.get("experiment_id") != "EXP-0018"
        or representation.get("sample_rate_hz") != SAMPLE_RATE_HZ
        or representation.get("value_domain") != "float64_digital_counts"
        or representation.get("sensitivity_applied") is not False
        or representation.get("response_removed") is not False
        or representation.get("warmup_samples") != WARMUP_SAMPLES
        or representation.get("lookahead_samples") != 0
        or limits.get("candidate_samples_per_stream") != SAMPLE_FLOOR
        or limits.get("reference_rms_floor_counts") != REFERENCE_RMS_FLOOR
        or limits.get("coefficient_maximum_absolute_error") != COEFFICIENT_TOLERANCE
        or limits.get("normalized_rmse_maximum") != NRMSE_MAXIMUM
        or limits.get("zero_lag_pearson_minimum") != PEARSON_MINIMUM
        or limits.get("required_best_lag_samples") != 0
        or artifacts.get("maximum_artifacts") != 32
        or artifacts.get("maximum_bytes_per_artifact") != 1_048_576
        or artifacts.get("maximum_total_diagnostic_bytes") != MAXIMUM_DIAGNOSTIC_BYTES
        or artifacts.get("maximum_result_bytes") != MAXIMUM_RESULT_BYTES
        or not claims
        or any(value is not False for value in claims.values())
    ):
        raise QualifiedCountEvaluationError("EXP-0018 review criteria changed")
    return legacy._object(criteria.get("review_plan"), "review plan")


def _validate_manifest(
    manifest: JsonObject,
    *,
    serialized: bytes,
    configuration: JsonObject,
    configuration_sha256: str,
    receipt_sha256: str,
    profile_preflight_sha256: str,
    plan_sha256: str,
    plan: JsonObject,
) -> tuple[dict[str, JsonObject], FloatArray, float]:
    fields = {
        "schema_version",
        "exporter_identity",
        "evidence_class",
        "qualification",
        "exp0018_registration_sha256",
        "configuration_sha256",
        "receipt_sha256",
        "profile_preflight_sha256",
        "plan_sha256",
        "plan_record_rows_count",
        "plan_record_rows_sha256",
        "profile_rows_sha256",
        "corpus",
        "required_streams",
        "native_sample_rate_hz",
        "passband_design",
        "warmup_samples",
        "lookahead_samples",
        "output_value_domain",
        "sensitivity_applied",
        "response_removed",
        "resampled",
        "orientation_applied",
        "maximum_production_directory_bytes",
        "files",
        "reference_order",
        "claim_limits",
        "deterministic_summary_sha256",
    }
    legacy._require_exact_fields(manifest, fields, "EXP-0018 production manifest")
    if (
        manifest.get("schema_version") != PRODUCTION_SCHEMA
        or manifest.get("exporter_identity") != PRODUCTION_IDENTITY
        or manifest.get("evidence_class") != EVIDENCE_CLASS
        or manifest.get("exp0018_registration_sha256") != REGISTRATION_SHA256
        or manifest.get("configuration_sha256") != configuration_sha256
        or manifest.get("receipt_sha256") != receipt_sha256
        or manifest.get("profile_preflight_sha256") != profile_preflight_sha256
        or manifest.get("plan_sha256") != plan_sha256
        or manifest.get("plan_record_rows_count") != plan.get("record_rows_count")
        or manifest.get("plan_record_rows_sha256") != plan.get("record_rows_sha256")
        or manifest.get("profile_rows_sha256") != plan.get("profile_rows_sha256")
        or set(legacy._array(manifest.get("required_streams"), "required streams"))
        != REQUIRED_STREAMS
        or manifest.get("native_sample_rate_hz") != 100
        or manifest.get("warmup_samples") != WARMUP_SAMPLES
        or manifest.get("lookahead_samples") != 0
        or manifest.get("output_value_domain") != "digital_counts"
        or manifest.get("sensitivity_applied") is not False
        or manifest.get("response_removed") is not False
        or manifest.get("resampled") is not False
        or manifest.get("orientation_applied") is not False
        or manifest.get("maximum_production_directory_bytes")
        != MAXIMUM_PRODUCTION_BYTES
    ):
        raise QualifiedCountEvaluationError("EXP-0018 manifest lineage changed")
    reference_order = legacy._object(manifest.get("reference_order"), "reference order")
    if reference_order != {
        "admitted_integers_and_input_bases_must_be_read_first": True,
        "independent_stationxml_reference_must_be_frozen_before_candidate_open": True,
        "candidate_file_contains_no_reference_input": True,
        "independent_private_miniseed_decode_authorized": False,
    }:
        raise QualifiedCountEvaluationError("EXP-0018 reference order changed")
    expected_claims = {
        "admitted_integer_samples_retained": True,
        "exact_metadata_gain_unit_response_lineage_retained": True,
        "derived_count_passband_values_retained": True,
        "original_transport_payloads_retained": False,
        "private_paths_retained": False,
        "sensitivity_applied_to_values": False,
        "response_removed": False,
        "resampled": False,
        "orientation_applied": False,
        "public_redistribution_authorized": False,
        "physical_amplitude_or_response_accuracy": False,
        "cross_instrument_amplitude_comparison": False,
        "detector_or_picker_selection": False,
        "protected_comparison": False,
        "captured_or_modeled_latency": False,
        "warning_capability": False,
        "operational_qualification": False,
    }
    if (
        legacy._object(manifest.get("claim_limits"), "manifest claims")
        != expected_claims
    ):
        raise QualifiedCountEvaluationError("EXP-0018 manifest claims changed")
    configured_corpus = legacy._object(configuration.get("corpus"), "configured corpus")
    corpus = legacy._object(manifest.get("corpus"), "manifest corpus")
    if (
        corpus.get("provider_id") != "scedc-pds"
        or corpus.get("archive_endpoint_id") != "scedc-pds"
        or corpus.get("source_terms_id") != "scedc-aws-direct-grant/2026-08-16"
        or corpus.get("acquisition_receipt_sha256") != receipt_sha256
        or corpus.get("manifest_sha256") != configured_corpus.get("manifest_sha256")
        or corpus.get("plan_id") != configured_corpus.get("plan_id")
        or corpus.get("object_payloads_retained") is not True
        or corpus.get("payloads_public_redistribution_authorized") is not False
    ):
        raise QualifiedCountEvaluationError("EXP-0018 manifest corpus changed")
    core = dict(manifest)
    observed_summary = legacy._sha256(
        core.pop("deterministic_summary_sha256"), "manifest summary"
    )
    if (
        public._rust_ordered_domain_hash(PRODUCTION_HASH_DOMAIN, core)
        != observed_summary
    ):
        raise QualifiedCountEvaluationError("EXP-0018 manifest summary disagrees")
    if len(serialized) > MAXIMUM_PRODUCTION_BYTES:
        raise QualifiedCountEvaluationError("EXP-0018 manifest exceeds production cap")

    design = legacy._object(manifest.get("passband_design"), "passband design")
    if (
        design.get("sample_rate_hz") != SAMPLE_RATE_HZ
        or design.get("high_pass_hz") != 0.5
        or design.get("low_pass_hz") != 20.0
        or design.get("order_per_section") != 2
        or design.get("total_order") != 4
        or design.get("section_order") != ["high_pass", "low_pass"]
        or design.get("direct_form") != "direct_form_ii_transposed"
        or design.get("stable") is not True
        or design.get("lookahead_samples") != 0
        or design.get("constant_group_delay_samples") is not None
    ):
        raise QualifiedCountEvaluationError("EXP-0018 passband design changed")
    production_coefficients = public._coefficient_vector(design)
    reference_coefficients = base._sections().reshape(-1)
    coefficient_error = float(
        np.max(np.abs(production_coefficients - reference_coefficients))
    )
    if coefficient_error > COEFFICIENT_TOLERANCE:
        raise QualifiedCountEvaluationError("Rust and SciPy coefficients disagree")
    expected_files = (
        ("admitted-integers.json", ADMITTED_KIND),
        ("candidate-values.json", CANDIDATE_KIND),
    )
    descriptors: dict[str, JsonObject] = {}
    values = legacy._array(manifest.get("files"), "manifest files")
    if len(values) != len(expected_files):
        raise QualifiedCountEvaluationError("EXP-0018 manifest file count changed")
    for value, (relative, kind) in zip(values, expected_files, strict=True):
        item = legacy._object(value, "manifest file")
        legacy._require_exact_fields(
            item, {"relative_path", "artifact_kind", "sha256", "bytes"}, "manifest file"
        )
        if (
            item.get("relative_path") != relative
            or item.get("artifact_kind") != kind
            or legacy._integer(item.get("bytes"), "manifest bytes") <= 0
        ):
            raise QualifiedCountEvaluationError("EXP-0018 manifest file changed")
        legacy._sha256(item.get("sha256"), "manifest file SHA-256")
        descriptors[relative] = item
    return descriptors, production_coefficients, coefficient_error


def _read_sidecar(
    production_directory: Path, descriptor: JsonObject, label: str
) -> tuple[bytes, JsonObject, str]:
    relative = legacy._string(descriptor.get("relative_path"), f"{label} path")
    if relative not in {"admitted-integers.json", "candidate-values.json"}:
        raise QualifiedCountEvaluationError(f"{label} relative path changed")
    expected_sha = legacy._sha256(descriptor.get("sha256"), f"{label} SHA-256")
    expected_bytes = legacy._integer(descriptor.get("bytes"), f"{label} bytes")
    serialized, value = _read_bound_json(
        production_directory / relative,
        expected_sha,
        MAXIMUM_PRODUCTION_BYTES,
        label,
    )
    if len(serialized) != expected_bytes:
        raise QualifiedCountEvaluationError(f"{label} descriptor size disagrees")
    return serialized, value, expected_sha


def _owner_run(value: object, required_profiles: set[str] | None = None) -> OwnerRun:
    row = legacy._array(value, "EXP-0018 owner run")
    if len(row) != len(OWNER_RUN_FIELD_ORDER):
        raise QualifiedCountEvaluationError("EXP-0018 owner-run width changed")
    owner = OwnerRun(
        frame_first_index=legacy._integer(row[0], "owner frame index"),
        count=legacy._integer(row[1], "owner count"),
        object_sha256=legacy._sha256(row[2], "owner object SHA-256"),
        record_sha256=legacy._sha256(row[3], "owner record SHA-256"),
        archive_record_ordinal=legacy._integer(row[4], "owner record ordinal"),
        source_first_index=legacy._integer(row[5], "owner source index"),
        source_first_timestamp=legacy._utc_nanos(row[6], "owner source timestamp"),
        timing_basis=legacy._string(row[7], "owner timing basis"),
        timing_quantum_nanos=legacy._integer(row[8], "owner timing quantum"),
        record_offset_bytes=legacy._integer(row[9], "owner record offset"),
        profile_id=legacy._sha256(row[10], "owner profile identity"),
        segment_index=legacy._integer(row[11], "owner segment index"),
        segment_first_offset=legacy._integer(row[12], "owner segment offset"),
        basis_sha256=legacy._sha256(row[13], "owner input-basis identity"),
    )
    if (
        owner.frame_first_index < 0
        or owner.count <= 0
        or owner.archive_record_ordinal < 0
        or owner.source_first_index < 0
        or owner.timing_basis != "mini_seed2_blockette1001"
        or owner.timing_quantum_nanos != 1_000
        or owner.record_offset_bytes < 0
        or owner.profile_id
        not in (
            public.REQUIRED_PROFILES if required_profiles is None else required_profiles
        )
        or owner.segment_index < 0
        or owner.segment_first_offset < owner.source_first_index
    ):
        raise QualifiedCountEvaluationError("EXP-0018 owner provenance changed")
    return owner


def _continuity(value: object) -> JsonObject:
    continuity = legacy._object(value, "EXP-0018 continuity")
    state = legacy._string(continuity.get("state"), "continuity state")
    if state == "reset":
        legacy._require_exact_fields(continuity, {"state", "reasons"}, "continuity")
        reasons = legacy._array(continuity.get("reasons"), "reset reasons")
        if not reasons:
            raise QualifiedCountEvaluationError("EXP-0018 reset has no reason")
        observed: set[str] = set()
        for value in reasons:
            reason = legacy._object(value, "reset reason")
            name = legacy._string(reason.get("reason"), "reset reason name")
            fields = (
                {"reason", "duration_nanos"}
                if name in {"gap", "overlap"}
                else {"reason"}
            )
            legacy._require_exact_fields(reason, fields, "reset reason")
            if (
                "duration_nanos" in fields
                and legacy._integer(reason.get("duration_nanos"), "reset duration") <= 0
            ):
                raise QualifiedCountEvaluationError(
                    "EXP-0018 reset duration is invalid"
                )
            observed.add(name)
        if len(observed) != len(reasons):
            raise QualifiedCountEvaluationError("EXP-0018 reset reason repeats")
    elif state == "first_observed":
        legacy._require_exact_fields(continuity, {"state"}, "continuity")
    else:
        raise QualifiedCountEvaluationError(
            "serialized occurrence is not discontinuous"
        )
    return continuity


def _continuity_occurrences(value: object) -> dict[int, JsonObject]:
    result: dict[int, JsonObject] = {}
    previous = -1
    for item in legacy._array(value, "continuity occurrences"):
        row = legacy._array(item, "continuity occurrence")
        if len(row) != 2:
            raise QualifiedCountEvaluationError("continuity occurrence width changed")
        index = legacy._integer(row[0], "continuity sample index")
        if index <= previous:
            raise QualifiedCountEvaluationError(
                "continuity occurrences are not ordered"
            )
        result[index] = _continuity(row[1])
        previous = index
    return result


def _comparison_indices(value: object, sample_count: int) -> npt.NDArray[np.int64]:
    result: list[int] = []
    previous_end: int | None = None
    for item in legacy._array(value, "comparison ranges"):
        row = legacy._object(item, "comparison range")
        legacy._require_exact_fields(row, {"first_index", "count"}, "comparison range")
        first = legacy._integer(row.get("first_index"), "comparison first index")
        count = legacy._integer(row.get("count"), "comparison range count")
        if (
            first < 0
            or count <= 0
            or (previous_end is not None and first < previous_end)
        ):
            raise QualifiedCountEvaluationError("comparison ranges overlap or reverse")
        if first + count > sample_count:
            raise QualifiedCountEvaluationError("comparison range exceeds its frame")
        result.extend(range(first, first + count))
        previous_end = first + count
    return np.asarray(result, dtype=np.int64)


def _basis_catalog(
    value: object,
    fdsn: str,
    *,
    first_sample_anchor: bool = False,
    miniseed_parser_identity: str | None = None,
    required_unit: str | None = None,
) -> dict[str, JsonObject]:
    catalog: dict[str, JsonObject] = {}
    expected_fields = {
        "value_domain",
        "canonical_source",
        "network",
        "station",
        "location",
        "channel",
        "waveform_provider_id",
        "waveform_endpoint_id",
        "waveform_session_id",
        "metadata_snapshot_sha256",
        "metadata_epoch_sha256",
        "response_sha256",
        "declared_input_unit",
        "declared_output_unit",
        "sensitivity_value",
        "sensitivity_frequency_hz",
        "sensitivity_applied",
        "response_removed",
        "resampled",
        "orientation_applied",
        "causal",
        "lookahead_samples",
    }
    if first_sample_anchor:
        expected_fields.add("first_sample_anchor")
    for item in legacy._array(value, "input basis catalog"):
        entry = legacy._object(item, "input basis entry")
        legacy._require_exact_fields(
            entry, {"basis_sha256", "basis"}, "input basis entry"
        )
        identity = legacy._sha256(entry.get("basis_sha256"), "input basis SHA-256")
        basis = legacy._object(entry.get("basis"), "input basis")
        # Released bases omitted decoder lineage. Keep those readable without
        # inferring a decoder; new development exports bind it explicitly.
        fields = expected_fields | (
            {"miniseed_parser_identity"}
            if "miniseed_parser_identity" in basis
            else set()
        )
        legacy._require_exact_fields(basis, fields, "input basis")
        if "miniseed_parser_identity" in basis and basis[
            "miniseed_parser_identity"
        ] not in {
            "miniseed-rs/0.2.1+eew-preflight/1",
            "miniseed-rs/0.2.1+eew-preflight/2+eew-steim/1",
        }:
            raise QualifiedCountEvaluationError("unknown miniSEED parser identity")
        if (
            miniseed_parser_identity is not None
            and basis.get("miniseed_parser_identity") != miniseed_parser_identity
        ):
            raise QualifiedCountEvaluationError("miniSEED parser identity disagrees")
        if first_sample_anchor:
            anchor = legacy._object(
                basis.get("first_sample_anchor"), "first-sample anchor"
            )
            legacy._require_exact_fields(
                anchor,
                {
                    "identity",
                    "count",
                    "raw_record_sha256",
                    "source_index",
                    "sample_time_unix_nanos",
                },
                "first-sample anchor",
            )
            if (
                anchor.get("identity") != FIRST_SAMPLE_ANCHOR_IDENTITY
                or not -(2**31)
                <= legacy._integer(anchor.get("count"), "anchor count")
                < 2**31
                or legacy._integer(anchor.get("source_index"), "anchor source index")
                < 0
            ):
                raise QualifiedCountEvaluationError(
                    "first-sample anchor identity or count is invalid"
                )
            legacy._sha256(anchor.get("raw_record_sha256"), "anchor raw record")
            legacy._utc_nanos(
                anchor.get("sample_time_unix_nanos"), "anchor sample time"
            )
        location_value = basis.get("location")
        if not isinstance(location_value, str):
            raise QualifiedCountEvaluationError("basis location is not a string")
        location = location_value or "--"
        observed_fdsn = ".".join(
            (
                legacy._string(basis.get("network"), "basis network"),
                legacy._string(basis.get("station"), "basis station"),
                location,
                legacy._string(basis.get("channel"), "basis channel"),
            )
        )
        if (
            public._rust_ordered_domain_hash(INPUT_BASIS_HASH_DOMAIN, basis) != identity
            or observed_fdsn != fdsn
            or basis.get("value_domain") != "digital_counts"
            or basis.get("declared_input_unit")
            != (required_unit or REQUIRED_UNITS.get(fdsn))
            or basis.get("declared_output_unit") != "COUNTS"
            or basis.get("waveform_provider_id") != "scedc-pds"
            or basis.get("sensitivity_applied") is not False
            or basis.get("response_removed") is not False
            or basis.get("resampled") is not False
            or basis.get("orientation_applied") is not False
            or basis.get("causal") is not True
            or basis.get("lookahead_samples") != 0
            or not math.isfinite(
                legacy._number(basis.get("sensitivity_value"), "sensitivity value")
            )
            or legacy._number(basis.get("sensitivity_value"), "sensitivity value") <= 0
            or not math.isfinite(
                legacy._number(
                    basis.get("sensitivity_frequency_hz"), "sensitivity frequency"
                )
            )
            or legacy._number(
                basis.get("sensitivity_frequency_hz"), "sensitivity frequency"
            )
            <= 0
        ):
            raise QualifiedCountEvaluationError("EXP-0018 input basis changed")
        legacy._sha256(basis.get("metadata_snapshot_sha256"), "metadata snapshot")
        legacy._sha256(basis.get("metadata_epoch_sha256"), "metadata epoch")
        legacy._sha256(basis.get("response_sha256"), "response identity")
        if identity in catalog:
            raise QualifiedCountEvaluationError("EXP-0018 input basis repeats")
        catalog[identity] = basis
    if not catalog:
        raise QualifiedCountEvaluationError("EXP-0018 input basis catalog is empty")
    return catalog


def _validate_stationxml_basis(
    inventory: Inventory,
    fdsn: str,
    at_nanos: int,
    basis: JsonObject,
    required_units: dict[str, str] | None = None,
) -> None:
    sensitivity, frequency, unit = base._sensitivity(
        inventory,
        fdsn,
        at_nanos,
        replace(base.EXP0017_SPEC, registered_units=required_units)
        if required_units is not None
        else base.EXP0017_SPEC,
    )
    if (
        sensitivity != basis.get("sensitivity_value")
        or frequency != basis.get("sensitivity_frequency_hz")
        or unit != basis.get("declared_input_unit")
    ):
        raise QualifiedCountEvaluationError(
            "independently parsed StationXML disagrees with admitted provenance"
        )


def _configured_bounds(configuration: JsonObject) -> dict[str, tuple[int, int]]:
    result: dict[str, tuple[int, int]] = {}
    for value in legacy._array(configuration.get("intervals"), "configured intervals"):
        item = legacy._object(value, "configured interval")
        identity = legacy._string(item.get("interval_id"), "interval identity")
        start = legacy._utc_nanos(item.get("start_unix_nanos"), "interval start")
        end = legacy._utc_nanos(item.get("end_exclusive_unix_nanos"), "interval end")
        if identity in result or start >= end:
            raise QualifiedCountEvaluationError("configured interval is invalid")
        result[identity] = (start, end)
    return result


def _valid_from(samples_before: int, count: int) -> int | None:
    if samples_before + count <= WARMUP_SAMPLES:
        return None
    return max(0, WARMUP_SAMPLES - samples_before)


def _build_references(
    admitted: JsonObject,
    *,
    serialized: bytes,
    admitted_sha256: str,
    configuration: JsonObject,
    inventories: dict[str, Inventory],
    plan: JsonObject,
    configuration_sha256: str,
    profile_preflight_sha256: str,
    plan_sha256: str,
    coefficient_vector: FloatArray,
) -> ReferenceBundle:
    fields = {
        "schema_version",
        "artifact_kind",
        "reference_input_identity",
        "exp0018_registration_sha256",
        "configuration_sha256",
        "profile_preflight_sha256",
        "plan_sha256",
        "plan_record_rows_count",
        "plan_record_rows_sha256",
        "profile_rows_sha256",
        "value_domain",
        "owner_run_field_order",
        "product_frame_hash_row_field_order",
        "continuity_occurrence_field_order",
        "streams",
        "full_private_raw_decode_count",
        "production_filtered_values_present",
        "private_paths_present",
        "deterministic_summary_sha256",
    }
    legacy._require_exact_fields(admitted, fields, "EXP-0018 admitted integers")
    if (
        admitted.get("schema_version") != ADMITTED_SCHEMA
        or admitted.get("artifact_kind") != ADMITTED_KIND
        or admitted.get("reference_input_identity") != ADMITTED_IDENTITY
        or admitted.get("exp0018_registration_sha256") != REGISTRATION_SHA256
        or admitted.get("configuration_sha256") != configuration_sha256
        or admitted.get("profile_preflight_sha256") != profile_preflight_sha256
        or admitted.get("plan_sha256") != plan_sha256
        or admitted.get("plan_record_rows_count") != plan.get("record_rows_count")
        or admitted.get("plan_record_rows_sha256") != plan.get("record_rows_sha256")
        or admitted.get("profile_rows_sha256") != plan.get("profile_rows_sha256")
        or admitted.get("value_domain") != "digital_counts"
        or admitted.get("owner_run_field_order") != OWNER_RUN_FIELD_ORDER
        or admitted.get("product_frame_hash_row_field_order")
        != PRODUCT_FRAME_HASH_ROW_FIELD_ORDER
        or admitted.get("continuity_occurrence_field_order")
        != CONTINUITY_OCCURRENCE_FIELD_ORDER
        or admitted.get("full_private_raw_decode_count") != 1
        or admitted.get("production_filtered_values_present") is not False
        or admitted.get("private_paths_present") is not False
    ):
        raise QualifiedCountEvaluationError("EXP-0018 admitted lineage changed")
    _validate_serialized_summary(
        serialized,
        ADMITTED_HASH_DOMAIN,
        admitted.get("deterministic_summary_sha256"),
        "EXP-0018 admitted integers",
    )
    return reconstruct_references(
        admitted.get("streams"),
        admitted_sha256=admitted_sha256,
        configuration=configuration,
        inventories=inventories,
        plan=plan,
        coefficient_vector=coefficient_vector,
    )


def reconstruct_references(
    streams: object,
    *,
    admitted_sha256: str,
    configuration: JsonObject,
    inventories: dict[str, Inventory],
    plan: JsonObject,
    coefficient_vector: FloatArray,
    first_sample_anchor: bool = False,
    miniseed_parser_identity: str | None = None,
    required_units: dict[str, str] | None = None,
    required_profiles: set[str] | None = None,
) -> ReferenceBundle:
    """Reconstruct count values and ownership after caller-specific admission."""
    units = REQUIRED_UNITS if required_units is None else required_units
    if not units or any(unit not in {"M/S", "M/S**2"} for unit in units.values()):
        raise QualifiedCountEvaluationError("unsupported declared count-input units")
    bounds = _configured_bounds(configuration)
    sos = base._sections()
    reference_coefficient_vector = np.asarray(sos.reshape(-1), dtype=np.float64)
    freeze = hashlib.sha256(REFERENCE_FREEZE_HASH_DOMAIN)
    freeze.update(bytes.fromhex(admitted_sha256))
    for value in reference_coefficient_vector:
        freeze.update(struct.pack(">d", float(value)))
    references: dict[str, ReferenceStream] = {}
    record_fragments: dict[tuple[object, ...], tuple[list[object], set[int]]] = {}
    candidate_counts: Counter[str] = Counter()
    profile_counts: Counter[str] = Counter()
    for stream_value in legacy._array(streams, "admitted streams"):
        stream = legacy._object(stream_value, "admitted stream")
        legacy._require_exact_fields(
            stream,
            {
                "station_id",
                "fdsn",
                "value_domain",
                "input_bases",
                "frames",
                "valid_samples",
            },
            "admitted stream",
        )
        station_id = legacy._string(stream.get("station_id"), "admitted station")
        fdsn = legacy._string(stream.get("fdsn"), "admitted FDSN")
        if fdsn in references or fdsn not in units:
            raise QualifiedCountEvaluationError("EXP-0018 admitted stream set changed")
        if stream.get("value_domain") != "digital_counts":
            raise QualifiedCountEvaluationError(
                "EXP-0018 admitted value domain changed"
            )
        catalog = _basis_catalog(
            stream.get("input_bases"),
            fdsn,
            first_sample_anchor=first_sample_anchor,
            miniseed_parser_identity=miniseed_parser_identity,
            required_unit=units[fdsn],
        )
        used_bases: dict[str, int] = {}
        inventory = inventories.get(station_id)
        if inventory is None:
            raise QualifiedCountEvaluationError(
                "EXP-0018 StationXML inventory is absent"
            )
        state = np.zeros((sos.shape[0], 2), dtype=np.float64)
        processed = 0
        seen = False
        anchor: JsonObject | None = None
        reference_frames: list[ReferenceFrame] = []
        for expected_ordinal, frame_value in enumerate(
            legacy._array(stream.get("frames"), "admitted frames")
        ):
            frame = legacy._object(frame_value, "admitted frame")
            legacy._require_exact_fields(
                frame,
                {
                    "frame_ordinal",
                    "frame_topology_sha256",
                    "interval_id",
                    "window_index",
                    "window_start_unix_nanos",
                    "window_end_exclusive_unix_nanos",
                    "component_first_sample_index",
                    "owner_runs",
                    "comparison_ranges",
                    "continuity_occurrences",
                    "admitted_integer_values",
                },
                "admitted frame",
            )
            ordinal = legacy._integer(frame.get("frame_ordinal"), "frame ordinal")
            if ordinal != expected_ordinal:
                raise QualifiedCountEvaluationError("EXP-0018 frame order changed")
            interval_id = legacy._string(frame.get("interval_id"), "frame interval")
            interval_bounds = bounds.get(interval_id)
            if interval_bounds is None:
                raise QualifiedCountEvaluationError(
                    "EXP-0018 frame interval is unknown"
                )
            window_start = legacy._utc_nanos(
                frame.get("window_start_unix_nanos"), "window start"
            )
            window_end = legacy._utc_nanos(
                frame.get("window_end_exclusive_unix_nanos"), "window end"
            )
            if window_start >= window_end:
                raise QualifiedCountEvaluationError(
                    "EXP-0018 frame window bounds are invalid"
                )
            integers = np.asarray(
                [
                    legacy._integer(value, "admitted integer")
                    for value in legacy._array(
                        frame.get("admitted_integer_values"), "admitted integers"
                    )
                ],
                dtype=np.int64,
            )
            if (
                integers.size == 0
                or np.any(integers < np.iinfo(np.int32).min)
                or np.any(integers > np.iinfo(np.int32).max)
            ):
                raise QualifiedCountEvaluationError(
                    "EXP-0018 admitted integers changed"
                )
            integers32 = np.asarray(integers, dtype=np.int32)
            owner_values = legacy._array(frame.get("owner_runs"), "owner runs")
            owners = tuple(
                _owner_run(value, required_profiles) for value in owner_values
            )
            if not owners:
                raise QualifiedCountEvaluationError(
                    "EXP-0018 admitted frame has no owner"
                )
            first_expected = 0
            for owner in owners:
                if owner.frame_first_index != first_expected:
                    raise QualifiedCountEvaluationError(
                        "owner runs do not partition the frame"
                    )
                first_expected += owner.count
            if first_expected != integers32.size:
                raise QualifiedCountEvaluationError(
                    "owner runs and integer values disagree"
                )
            comparison = _comparison_indices(
                frame.get("comparison_ranges"), int(integers32.size)
            )
            component_first = legacy._integer(
                frame.get("component_first_sample_index"), "component first sample"
            )
            if component_first < 0:
                raise QualifiedCountEvaluationError("component first sample is invalid")
            topology_row = [
                interval_id,
                legacy._integer(frame.get("window_index"), "window index"),
                window_start,
                window_end,
                component_first,
                owner_values,
                legacy._array(frame.get("comparison_ranges"), "comparison ranges"),
            ]
            topology_sha = legacy._sha256(
                frame.get("frame_topology_sha256"), "frame topology SHA-256"
            )
            if (
                public._rust_ordered_domain_hash(
                    FRAME_TOPOLOGY_HASH_DOMAIN, topology_row
                )
                != topology_sha
            ):
                raise QualifiedCountEvaluationError(
                    "EXP-0018 frame topology hash disagrees"
                )
            occurrences = _continuity_occurrences(frame.get("continuity_occurrences"))
            if set(occurrences).difference(
                {component_first + owner.frame_first_index for owner in owners}
            ):
                raise QualifiedCountEvaluationError(
                    "continuity occurrence has no owner"
                )
            product_slices: list[ProductSliceReference] = []
            filtered_parts: list[FloatArray] = []
            expected_comparison: list[int] = []
            for owner in owners:
                absolute_first = component_first + owner.frame_first_index
                if (
                    owner.source_first_timestamp
                    != window_start + absolute_first * SAMPLE_PERIOD_NANOS
                ):
                    raise QualifiedCountEvaluationError(
                        "owner timestamp disagrees with the component grid"
                    )
                continuity = occurrences.get(absolute_first, {"state": "continuous"})
                continuity_state = legacy._string(
                    continuity.get("state"), "continuity state"
                )
                if continuity_state in {"first_observed", "reset"}:
                    state = np.zeros((sos.shape[0], 2), dtype=np.float64)
                    processed = 0
                elif not seen:
                    raise QualifiedCountEvaluationError(
                        "first product slice lacks first-observed continuity"
                    )
                seen = True
                start = owner.frame_first_index
                end = start + owner.count
                source = np.asarray(integers32[start:end], dtype=np.float64)
                if first_sample_anchor:
                    if continuity_state in {"first_observed", "reset"}:
                        anchor = {
                            "identity": FIRST_SAMPLE_ANCHOR_IDENTITY,
                            "count": int(integers32[start]),
                            "raw_record_sha256": owner.record_sha256,
                            "source_index": owner.source_first_index,
                            "sample_time_unix_nanos": owner.source_first_timestamp,
                        }
                        # Independent realization: filter the uncentered raw
                        # counts with SciPy's constant-prehistory SOS state.
                        state = signal.sosfilt_zi(sos) * float(source[0])
                    basis = catalog.get(owner.basis_sha256)
                    if (
                        anchor is None
                        or basis is None
                        or basis.get("first_sample_anchor") != anchor
                    ):
                        raise QualifiedCountEvaluationError(
                            "first-sample anchor disagrees with "
                            "independent raw ownership"
                        )
                filtered, state = signal.sosfilt(sos, source, zi=state)
                filtered = np.asarray(filtered, dtype=np.float64)
                if not np.isfinite(filtered).all():
                    raise QualifiedCountEvaluationError("SciPy reference is non-finite")
                valid_from = _valid_from(processed, owner.count)
                # serde_json::Value maps use lexical key order in the locked
                # Rust build; preserve that exact order for product-row hashes.
                validity: JsonObject = {
                    "required_warmup_samples": WARMUP_SAMPLES,
                    "samples_after_frame": processed + owner.count,
                    "samples_before_frame": processed,
                    "valid_from_sample_index": valid_from,
                }
                input_hash = public._input_hash(
                    np.asarray(integers32[start:end], dtype=np.int32)
                )
                row_without_output: tuple[object, ...] = (
                    absolute_first,
                    owner.count,
                    owner.profile_id,
                    owner.record_sha256,
                    owner.source_first_index,
                    owner.source_first_timestamp,
                    continuity,
                    validity,
                    owner.basis_sha256,
                    input_hash,
                )
                product_slices.append(
                    ProductSliceReference(
                        row_without_output_hash=row_without_output,
                        reference_values=filtered,
                    )
                )
                filtered_parts.append(filtered)
                if valid_from is not None:
                    for index in range(valid_from, owner.count):
                        timestamp = (
                            owner.source_first_timestamp + index * SAMPLE_PERIOD_NANOS
                        )
                        if interval_bounds[0] <= timestamp < interval_bounds[1]:
                            expected_comparison.append(start + index)
                processed += owner.count
                basis = catalog.get(owner.basis_sha256)
                if basis is None:
                    raise QualifiedCountEvaluationError(
                        "owner names an unknown input basis"
                    )
                used_bases.setdefault(owner.basis_sha256, owner.source_first_timestamp)
                record_start = (
                    owner.source_first_timestamp
                    - owner.source_first_index * SAMPLE_PERIOD_NANOS
                )
                segment_start = owner.segment_first_offset - owner.source_first_index
                record_key: tuple[object, ...] = (
                    station_id,
                    interval_id,
                    fdsn,
                    owner.object_sha256,
                    owner.archive_record_ordinal,
                    owner.record_sha256,
                )
                row_prefix: list[object] = [
                    station_id,
                    interval_id,
                    fdsn,
                    owner.object_sha256,
                    owner.archive_record_ordinal,
                    owner.record_sha256,
                    record_start,
                    owner.timing_basis,
                    owner.timing_quantum_nanos,
                    owner.segment_index,
                    segment_start,
                    owner.record_offset_bytes,
                    owner.profile_id,
                ]
                existing = record_fragments.get(record_key)
                if existing is None:
                    existing = (row_prefix, set())
                    record_fragments[record_key] = existing
                elif existing[0] != row_prefix:
                    raise QualifiedCountEvaluationError(
                        "record provenance changed across frames"
                    )
                indices = existing[1]
                for index in range(
                    owner.source_first_index, owner.source_first_index + owner.count
                ):
                    if index in indices:
                        raise QualifiedCountEvaluationError(
                            "record source ownership overlaps"
                        )
                    indices.add(index)
            observed_comparison = np.asarray(expected_comparison, dtype=np.int64)
            if not np.array_equal(comparison, observed_comparison):
                raise QualifiedCountEvaluationError(
                    "comparison ranges disagree with validity"
                )
            candidate_counts[fdsn] += int(comparison.size)
            filtered_frame = np.concatenate(filtered_parts)
            reference_rows = [
                [
                    *item.row_without_output_hash,
                    public._output_hash(
                        reference_coefficient_vector, item.reference_values
                    ),
                ]
                for item in product_slices
            ]
            reference_rows_sha = public._rust_ordered_domain_hash(
                PRODUCT_FRAME_ROWS_HASH_DOMAIN, reference_rows
            )
            freeze.update(fdsn.encode("ascii"))
            freeze.update(ordinal.to_bytes(8, "big"))
            freeze.update(bytes.fromhex(topology_sha))
            freeze.update(bytes.fromhex(reference_rows_sha))
            freeze.update(np.asarray(filtered_frame, dtype=">f8").tobytes())
            reference_frames.append(
                ReferenceFrame(
                    frame_ordinal=ordinal,
                    frame_topology_sha256=topology_sha,
                    interval_id=interval_id,
                    window_start_unix_nanos=window_start,
                    window_end_exclusive_unix_nanos=window_end,
                    component_first_sample_index=component_first,
                    owners=owners,
                    raw_counts=integers32,
                    product_slices=tuple(product_slices),
                    filtered=filtered_frame,
                    comparison_indices=comparison,
                    continuity_occurrences=tuple(
                        [index, value] for index, value in occurrences.items()
                    ),
                )
            )
        if set(catalog) != set(used_bases):
            raise QualifiedCountEvaluationError(
                "unused or missing EXP-0018 input basis"
            )
        for identity, at_nanos in used_bases.items():
            _validate_stationxml_basis(
                inventory, fdsn, at_nanos, catalog[identity], required_units
            )
        valid_samples = legacy._integer(
            stream.get("valid_samples"), "stream valid samples"
        )
        if valid_samples != candidate_counts[fdsn]:
            raise QualifiedCountEvaluationError("admitted stream valid count changed")
        references[fdsn] = ReferenceStream(
            station_id=station_id,
            fdsn=fdsn,
            frames=tuple(reference_frames),
            valid_samples=valid_samples,
        )
    if set(references) != set(units):
        raise QualifiedCountEvaluationError("EXP-0018 admitted stream coverage changed")
    rows: list[list[object]] = []
    for record_key in sorted(record_fragments):
        prefix, indices = record_fragments[record_key]
        if not indices or indices != set(range(max(indices) + 1)):
            raise QualifiedCountEvaluationError("record ownership is incomplete")
        sample_count = max(indices) + 1
        row = [*prefix[:7], sample_count, *prefix[7:]]
        rows.append(row)
        profile_counts[str(row[-1])] += 1
    if (
        len(rows) != plan.get("record_rows_count")
        or public._rust_ordered_domain_hash(RECORD_ROWS_HASH_DOMAIN, rows)
        != plan.get("record_rows_sha256")
        or dict(sorted(candidate_counts.items()))
        != plan.get("candidate_valid_samples_by_stream")
    ):
        raise QualifiedCountEvaluationError(
            "admitted provenance disagrees with compact plan"
        )
    return ReferenceBundle(
        streams=references,
        record_rows=tuple(rows),
        freeze_sha256=freeze.hexdigest(),
        coefficient_vector=coefficient_vector,
        profile_counts=dict(sorted(profile_counts.items())),
    )


def _pearson(left: FloatArray, right: FloatArray) -> float | None:
    if left.size < 2 or right.size != left.size:
        return None
    left_centered = left - np.mean(left)
    right_centered = right - np.mean(right)
    denominator = float(
        np.sqrt(
            np.dot(left_centered, left_centered)
            * np.dot(right_centered, right_centered)
        )
    )
    if not math.isfinite(denominator) or denominator <= 0.0:
        return None
    value = float(np.dot(left_centered, right_centered) / denominator)
    return max(-1.0, min(1.0, value))


def _lag_correlations(
    reference: FloatArray, candidate: FloatArray
) -> dict[int, float | None]:
    result: dict[int, float | None] = {}
    for lag in (-2, -1, 0, 1, 2):
        if lag < 0:
            left = reference[-lag:]
            right = candidate[:lag]
        elif lag > 0:
            left = reference[:-lag]
            right = candidate[lag:]
        else:
            left = reference
            right = candidate
        result[lag] = _pearson(left, right)
    return result


def _stream_metrics(
    fdsn: str,
    reference: FloatArray,
    candidate: FloatArray,
    coefficient_error: float,
) -> JsonObject:
    if reference.size != candidate.size or not np.isfinite(candidate).all():
        raise QualifiedCountEvaluationError("candidate comparison shape changed")
    errors = np.abs(candidate - reference)
    limits = OUTPUT_ABSOLUTE_TOLERANCE + OUTPUT_RELATIVE_TOLERANCE * np.abs(reference)
    violations = int(np.count_nonzero(errors > limits))
    maximum_error = float(np.max(errors)) if errors.size else 0.0
    reference_rms = (
        float(np.sqrt(np.mean(np.square(reference)))) if reference.size else 0.0
    )
    candidate_rms = (
        float(np.sqrt(np.mean(np.square(candidate)))) if candidate.size else 0.0
    )
    reference_peak = float(np.max(np.abs(reference))) if reference.size else 0.0
    candidate_peak = float(np.max(np.abs(candidate))) if candidate.size else 0.0
    rmse = (
        float(np.sqrt(np.mean(np.square(candidate - reference))))
        if reference.size
        else 0.0
    )
    nrmse = rmse / reference_rms if reference_rms > 0.0 else None
    rms_ratio = candidate_rms / reference_rms if reference_rms > 0.0 else None
    peak_ratio = candidate_peak / reference_peak if reference_peak > 0.0 else None
    pearson = _pearson(reference, candidate)
    lags = _lag_correlations(reference, candidate)
    finite_lags = {lag: value for lag, value in lags.items() if value is not None}
    best_lag = (
        max(finite_lags, key=lambda lag: (finite_lags[lag], -abs(lag), -lag))
        if finite_lags
        else None
    )
    insufficient: list[str] = []
    if reference.size < SAMPLE_FLOOR:
        insufficient.append("candidate_sample_floor")
    if reference_rms < REFERENCE_RMS_FLOOR:
        insufficient.append("reference_rms_floor")
    if pearson is None or best_lag is None:
        insufficient.append("correlation_variance_floor")
    failures: list[str] = []
    if coefficient_error > COEFFICIENT_TOLERANCE:
        failures.append("coefficient_tolerance")
    if violations:
        failures.append("samplewise_tolerance")
    if nrmse is not None and nrmse > NRMSE_MAXIMUM:
        failures.append("normalized_rmse")
    if rms_ratio is not None and not RATIO_MINIMUM <= rms_ratio <= RATIO_MAXIMUM:
        failures.append("rms_ratio")
    if peak_ratio is not None and not RATIO_MINIMUM <= peak_ratio <= RATIO_MAXIMUM:
        failures.append("absolute_peak_ratio")
    if pearson is not None and pearson < PEARSON_MINIMUM:
        failures.append("zero_lag_pearson")
    if best_lag is not None and best_lag != 0:
        failures.append("best_lag")
    verdict = (
        "fail" if failures else "insufficient_evidence" if insufficient else "pass"
    )
    return {
        "fdsn": fdsn,
        "value_domain": "digital_counts",
        "comparison_samples": int(reference.size),
        "coefficient_maximum_absolute_error": coefficient_error,
        "samplewise_tolerance_violations": violations,
        "maximum_absolute_error_counts": maximum_error,
        "reference_rms_counts": reference_rms,
        "candidate_rms_counts": candidate_rms,
        "normalized_rmse": nrmse,
        "rms_ratio": rms_ratio,
        "reference_absolute_peak_counts": reference_peak,
        "candidate_absolute_peak_counts": candidate_peak,
        "absolute_peak_ratio": peak_ratio,
        "zero_lag_pearson": pearson,
        "lag_correlations": {str(lag): value for lag, value in sorted(lags.items())},
        "best_lag_samples": best_lag,
        "failed_conditions": failures,
        "insufficient_evidence_reasons": insufficient,
        "verdict": verdict,
    }


def _validate_candidate(
    candidate: JsonObject,
    *,
    serialized: bytes,
    references: ReferenceBundle,
    configuration_sha256: str,
    profile_preflight_sha256: str,
    plan_sha256: str,
    plan: JsonObject,
    coefficient_error: float,
) -> CandidateEvaluation:
    fields = {
        "schema_version",
        "artifact_kind",
        "candidate_identity",
        "exp0018_registration_sha256",
        "configuration_sha256",
        "profile_preflight_sha256",
        "plan_sha256",
        "plan_record_rows_count",
        "plan_record_rows_sha256",
        "profile_rows_sha256",
        "value_domain",
        "product_frame_hash_row_field_order",
        "continuity_occurrence_field_order",
        "streams",
        "admitted_integer_values_present",
        "independent_reference_values_present",
        "sensitivity_applied",
        "response_removed",
        "resampled",
        "orientation_applied",
        "lookahead_samples",
        "deterministic_summary_sha256",
    }
    legacy._require_exact_fields(candidate, fields, "EXP-0018 candidate values")
    if (
        candidate.get("schema_version") != CANDIDATE_SCHEMA
        or candidate.get("artifact_kind") != CANDIDATE_KIND
        or candidate.get("candidate_identity") != CANDIDATE_IDENTITY
        or candidate.get("exp0018_registration_sha256") != REGISTRATION_SHA256
        or candidate.get("configuration_sha256") != configuration_sha256
        or candidate.get("profile_preflight_sha256") != profile_preflight_sha256
        or candidate.get("plan_sha256") != plan_sha256
        or candidate.get("plan_record_rows_count") != plan.get("record_rows_count")
        or candidate.get("plan_record_rows_sha256") != plan.get("record_rows_sha256")
        or candidate.get("profile_rows_sha256") != plan.get("profile_rows_sha256")
        or candidate.get("value_domain") != "digital_counts"
        or candidate.get("product_frame_hash_row_field_order")
        != PRODUCT_FRAME_HASH_ROW_FIELD_ORDER
        or candidate.get("continuity_occurrence_field_order")
        != CONTINUITY_OCCURRENCE_FIELD_ORDER
        or candidate.get("admitted_integer_values_present") is not False
        or candidate.get("independent_reference_values_present") is not False
        or candidate.get("sensitivity_applied") is not False
        or candidate.get("response_removed") is not False
        or candidate.get("resampled") is not False
        or candidate.get("orientation_applied") is not False
        or candidate.get("lookahead_samples") != 0
    ):
        raise QualifiedCountEvaluationError("EXP-0018 candidate lineage changed")
    _validate_serialized_summary(
        serialized,
        CANDIDATE_HASH_DOMAIN,
        candidate.get("deterministic_summary_sha256"),
        "EXP-0018 candidate values",
    )
    return compare_candidate_streams(
        candidate.get("streams"), references, coefficient_error
    )


def compare_candidate_streams(
    streams: object,
    references: ReferenceBundle,
    coefficient_error: float,
    *,
    first_sample_anchor: bool = False,
    required_streams: set[str] | None = None,
    pipeline_identity: str | None = None,
) -> CandidateEvaluation:
    """Compare product rows and numerical values after caller-specific admission."""
    metrics: dict[str, JsonObject] = {}
    frame_values_by_stream: dict[str, tuple[FloatArray, ...]] = {}
    for stream_value in legacy._array(streams, "candidate streams"):
        stream = legacy._object(stream_value, "candidate stream")
        legacy._require_exact_fields(
            stream,
            {
                "station_id",
                "fdsn",
                "value_domain",
                "frames",
                "valid_samples",
                "product_statistics",
            },
            "candidate stream",
        )
        fdsn = legacy._string(stream.get("fdsn"), "candidate FDSN")
        reference_stream = references.streams.get(fdsn)
        if reference_stream is None or fdsn in metrics:
            raise QualifiedCountEvaluationError("candidate stream set changed")
        if (
            stream.get("station_id") != reference_stream.station_id
            or stream.get("value_domain") != "digital_counts"
            or stream.get("valid_samples") != reference_stream.valid_samples
        ):
            raise QualifiedCountEvaluationError("candidate stream lineage changed")
        statistics = legacy._object(
            stream.get("product_statistics"), "product statistics"
        )
        if (
            statistics.get("schema_version")
            != "eew.qualified-count-detector-input.statistics/1"
            or statistics.get("pipeline_identity")
            != (
                pipeline_identity
                or (
                    "eew-core/qualified-count-detector-input/2"
                    if first_sample_anchor
                    else "eew-core/exp0018-qualified-count-detector-input/1"
                )
            )
            or statistics.get("unavailable_frames") != 0
            or statistics.get("overload_rejections") != 0
        ):
            raise QualifiedCountEvaluationError("candidate product statistics changed")
        frame_values = legacy._array(stream.get("frames"), "candidate frames")
        if len(frame_values) != len(reference_stream.frames):
            raise QualifiedCountEvaluationError("candidate frame count changed")
        valid_reference: list[FloatArray] = []
        valid_candidate: list[FloatArray] = []
        retained_frames: list[FloatArray] = []
        emitted_product_frames = 0
        expected_valid_samples = 0
        for frame_value, reference_frame in zip(
            frame_values, reference_stream.frames, strict=True
        ):
            frame = legacy._object(frame_value, "candidate frame")
            legacy._require_exact_fields(
                frame,
                {
                    "frame_ordinal",
                    "frame_topology_sha256",
                    "product_frame_count",
                    "product_frame_rows_sha256",
                    "continuity_occurrences",
                    "filtered_count_values",
                },
                "candidate frame",
            )
            if (
                frame.get("frame_ordinal") != reference_frame.frame_ordinal
                or frame.get("frame_topology_sha256")
                != reference_frame.frame_topology_sha256
                or frame.get("product_frame_count")
                != len(reference_frame.product_slices)
                or frame.get("continuity_occurrences")
                != [list(value) for value in reference_frame.continuity_occurrences]
            ):
                raise QualifiedCountEvaluationError("candidate frame topology changed")
            production = np.asarray(
                [
                    legacy._number(value, "candidate count value")
                    for value in legacy._array(
                        frame.get("filtered_count_values"), "candidate count values"
                    )
                ],
                dtype=np.float64,
            )
            if (
                production.shape != reference_frame.filtered.shape
                or not np.isfinite(production).all()
            ):
                raise QualifiedCountEvaluationError("candidate value shape changed")
            retained_frames.append(production)
            product_rows: list[list[object]] = []
            offset = 0
            for item in reference_frame.product_slices:
                count = legacy._integer(
                    item.row_without_output_hash[1], "product slice count"
                )
                # Production statistics count every warmed-up sample, including
                # archive padding outside the configured comparison interval.
                validity = legacy._object(
                    item.row_without_output_hash[7], "reference product validity"
                )
                valid_from = validity["valid_from_sample_index"]
                if valid_from is not None:
                    expected_valid_samples += count - legacy._integer(
                        valid_from, "reference valid-from index"
                    )
                values = np.asarray(
                    production[offset : offset + count], dtype=np.float64
                )
                if values.size != count:
                    raise QualifiedCountEvaluationError(
                        "candidate product slice is truncated"
                    )
                product_rows.append(
                    [
                        *item.row_without_output_hash,
                        public._output_hash(references.coefficient_vector, values),
                    ]
                )
                offset += count
            if offset != production.size or public._rust_ordered_domain_hash(
                PRODUCT_FRAME_ROWS_HASH_DOMAIN, product_rows
            ) != frame.get("product_frame_rows_sha256"):
                raise QualifiedCountEvaluationError(
                    "candidate product-frame hash disagrees"
                )
            emitted_product_frames += len(product_rows)
            indices = reference_frame.comparison_indices
            valid_reference.append(reference_frame.filtered[indices])
            valid_candidate.append(production[indices])
        if statistics.get("emitted_frames") != emitted_product_frames:
            raise QualifiedCountEvaluationError("candidate product frame count changed")
        expected_filtered_samples = sum(value.size for value in retained_frames)
        legacy._require_exact_fields(
            statistics,
            {
                "schema_version",
                "pipeline_identity",
                "emitted_frames",
                "available_frames",
                "unavailable_frames",
                "filtered_samples",
                "valid_samples",
                "state_resets",
                "explicit_resets",
                "overload_rejections",
                "tracked_streams",
            },
            "candidate product statistics",
        )
        if (
            statistics.get("available_frames") != emitted_product_frames
            or statistics.get("filtered_samples") != expected_filtered_samples
            or statistics.get("valid_samples") != expected_valid_samples
            or legacy._integer(statistics.get("state_resets"), "state resets") < 1
            or legacy._integer(statistics.get("explicit_resets"), "explicit resets") < 1
            or statistics.get("tracked_streams") != 0
        ):
            raise QualifiedCountEvaluationError(
                "candidate product statistics disagree with retained frames"
            )
        reference_values = np.concatenate(valid_reference)
        candidate_values = np.concatenate(valid_candidate)
        metrics[fdsn] = _stream_metrics(
            fdsn, reference_values, candidate_values, coefficient_error
        )
        frame_values_by_stream[fdsn] = tuple(retained_frames)
    if set(metrics) != (
        REQUIRED_STREAMS if required_streams is None else required_streams
    ):
        raise QualifiedCountEvaluationError("candidate omits a required stream")
    return CandidateEvaluation(
        metrics=metrics,
        frame_values=frame_values_by_stream,
    )


def _frame_timestamps(frame: ReferenceFrame) -> Int64Array:
    timestamps = np.empty(frame.raw_counts.size, dtype=np.int64)
    for owner in frame.owners:
        start = owner.frame_first_index
        end = start + owner.count
        timestamps[start:end] = (
            owner.source_first_timestamp
            + np.arange(owner.count, dtype=np.int64) * SAMPLE_PERIOD_NANOS
        )
    return timestamps


def _trimmed_reference_rms(values: FloatArray) -> float:
    if values.size != REVIEW_WINDOW_SAMPLES or not np.isfinite(values).all():
        raise QualifiedCountEvaluationError(
            "robust-RMS input is not one complete finite minute"
        )
    ordered = np.sort(np.square(values))
    trim = math.floor(ordered.size * 0.05)
    retained = ordered[trim : ordered.size - trim]
    if retained.size == 0:
        raise QualifiedCountEvaluationError("robust-RMS trim removed every value")
    return float(np.sqrt(np.mean(retained)))


def _valid_reference_arrays(
    stream: ReferenceStream, interval_id: str
) -> tuple[Int64Array, FloatArray]:
    timestamp_parts: list[Int64Array] = []
    reference_parts: list[FloatArray] = []
    for frame in stream.frames:
        if frame.interval_id != interval_id or frame.comparison_indices.size == 0:
            continue
        timestamps = _frame_timestamps(frame)[frame.comparison_indices]
        timestamp_parts.append(timestamps)
        reference_parts.append(frame.filtered[frame.comparison_indices])
    if not timestamp_parts:
        return np.asarray([], dtype=np.int64), np.asarray([], dtype=np.float64)
    timestamps = np.concatenate(timestamp_parts)
    references = np.concatenate(reference_parts)
    order = np.argsort(timestamps, kind="stable")
    return timestamps[order], references[order]


def _stream_sample_count(
    stream: ReferenceStream, interval_id: str, start: int, end: int
) -> int:
    total = 0
    for frame in stream.frames:
        if frame.interval_id != interval_id:
            continue
        timestamps = _frame_timestamps(frame)
        total += int(np.count_nonzero((timestamps >= start) & (timestamps < end)))
    return total


def _continuity_class(value: JsonObject) -> str:
    state = legacy._string(value.get("state"), "continuity state")
    if state == "first_observed":
        return state
    reasons = sorted(
        legacy._string(
            legacy._object(item, "reset reason").get("reason"),
            "reset reason",
        )
        for item in legacy._array(value.get("reasons"), "reset reasons")
    )
    return "reset:" + "+".join(reasons)


def _add_selection(
    selections: list[JsonObject],
    *,
    kind: str,
    stream: ReferenceStream,
    interval_id: str,
    start: int,
    end: int,
    availability: str,
    extra: JsonObject | None = None,
) -> JsonObject:
    selection: JsonObject = {
        "selection_ordinal": len(selections) + 1,
        "kind": kind,
        "station_id": stream.station_id,
        "fdsn": stream.fdsn,
        "interval_id": interval_id,
        "start_unix_nanos": start,
        "end_exclusive_unix_nanos": end,
        "availability": availability,
    }
    if extra:
        selection.update(extra)
    selections.append(selection)
    return selection


def _select_review_slices(
    review: JsonObject,
    configuration: JsonObject,
    references: ReferenceBundle,
    *,
    required_profiles: set[str] | None = None,
) -> JsonObject:
    """Freeze every diagnostic choice without reading candidate values."""
    profiles = (
        public.REQUIRED_PROFILES if required_profiles is None else required_profiles
    )
    bounds = _configured_bounds(configuration)
    non_catalog = {
        legacy._string(value, "non-catalog interval")
        for value in legacy._array(
            review.get("non_catalog_interval_ids"), "non-catalog intervals"
        )
    }
    if not non_catalog.issubset(bounds):
        raise QualifiedCountEvaluationError(
            "review criteria names an unknown non-catalog interval"
        )
    contexts = [
        legacy._object(value, "catalog context")
        for value in legacy._array(review.get("catalog_contexts"), "catalog contexts")
    ]
    selections: list[JsonObject] = []
    by_station: JsonObject = {}
    base_classes_available = True
    for stream in sorted(
        references.streams.values(), key=lambda item: (item.station_id, item.fdsn)
    ):
        windows: list[JsonObject] = []
        for interval_id in sorted(non_catalog):
            timestamps, values = _valid_reference_arrays(stream, interval_id)
            if timestamps.size == 0:
                continue
            minute_starts = timestamps - timestamps % REVIEW_WINDOW_NANOS
            for start_value in np.unique(minute_starts):
                start = int(start_value)
                indices = np.flatnonzero(minute_starts == start)
                if indices.size != REVIEW_WINDOW_SAMPLES:
                    continue
                # UTC bins choose the interval; the observed native phase sets
                # its sample grid. Do not round fractional-phase input times.
                expected = timestamps[indices[0]] + (
                    np.arange(REVIEW_WINDOW_SAMPLES, dtype=np.int64)
                    * SAMPLE_PERIOD_NANOS
                )
                if not np.array_equal(timestamps[indices], expected):
                    continue
                windows.append(
                    {
                        "interval_id": interval_id,
                        "start_unix_nanos": start,
                        "end_exclusive_unix_nanos": start + REVIEW_WINDOW_NANOS,
                        "trimmed_reference_output_rms_counts": (
                            _trimmed_reference_rms(values[indices])
                        ),
                    }
                )
        windows.sort(
            key=lambda item: (
                legacy._number(
                    item.get("trimmed_reference_output_rms_counts"),
                    "trimmed reference RMS",
                ),
                legacy._integer(item.get("start_unix_nanos"), "window start"),
            )
        )
        quiet: JsonObject | None = None
        noisy: JsonObject | None = None
        if len(windows) >= 2:
            quiet_window = windows[0]
            noisy_window = windows[-1]
            quiet = _add_selection(
                selections,
                kind="quiet",
                stream=stream,
                interval_id=legacy._string(
                    quiet_window.get("interval_id"), "quiet interval"
                ),
                start=legacy._integer(
                    quiet_window.get("start_unix_nanos"), "quiet start"
                ),
                end=legacy._integer(
                    quiet_window.get("end_exclusive_unix_nanos"), "quiet end"
                ),
                availability="available",
                extra={
                    "trimmed_reference_output_rms_counts": quiet_window[
                        "trimmed_reference_output_rms_counts"
                    ]
                },
            )
            noisy = _add_selection(
                selections,
                kind="noisy",
                stream=stream,
                interval_id=legacy._string(
                    noisy_window.get("interval_id"), "noisy interval"
                ),
                start=legacy._integer(
                    noisy_window.get("start_unix_nanos"), "noisy start"
                ),
                end=legacy._integer(
                    noisy_window.get("end_exclusive_unix_nanos"), "noisy end"
                ),
                availability="available",
                extra={
                    "trimmed_reference_output_rms_counts": noisy_window[
                        "trimmed_reference_output_rms_counts"
                    ]
                },
            )
        catalog: list[JsonObject] = []
        for ordinal, context in enumerate(contexts, start=1):
            interval_id = legacy._string(context.get("interval_id"), "catalog interval")
            interval_bounds = bounds.get(interval_id)
            if interval_bounds is None:
                raise QualifiedCountEvaluationError(
                    "catalog context names an unknown interval"
                )
            start, end = interval_bounds
            samples = _stream_sample_count(stream, interval_id, start, end)
            distances = legacy._object(
                context.get("distance_km_by_station"), "catalog distances"
            )
            item = _add_selection(
                selections,
                kind="catalog_context",
                stream=stream,
                interval_id=interval_id,
                start=start,
                end=end,
                availability="available" if samples else "unavailable",
                extra={
                    "catalog_ordinal": ordinal,
                    "event_id": legacy._string(
                        context.get("event_id"), "catalog event"
                    ),
                    "origin_utc": legacy._string(
                        context.get("origin_utc"), "catalog origin"
                    ),
                    "magnitude": legacy._number(
                        context.get("magnitude"), "catalog magnitude"
                    ),
                    "distance_km": legacy._number(
                        distances.get(stream.station_id), "catalog distance"
                    ),
                    "observed_samples": samples,
                    "catalog_supplies_phase_truth": False,
                },
            )
            catalog.append(item)
        quiet_noisy_available = quiet is not None and noisy is not None
        catalog_available = len(catalog) == 3 and all(
            item.get("availability") == "available" for item in catalog
        )
        base_classes_available &= quiet_noisy_available and catalog_available
        by_station[stream.station_id] = {
            "fdsn": stream.fdsn,
            "quiet_noisy_selection_identity": (
                "lowest-highest-five-percent-trimmed-reference-count-rms/1"
            ),
            "eligible_quiet_noisy_windows": len(windows),
            "quiet": quiet,
            "noisy": noisy,
            "all_predeclared_catalog_contexts": catalog,
            "quiet_noisy_status": (
                "available" if quiet_noisy_available else "insufficient_evidence"
            ),
            "catalog_context_status": (
                "available" if catalog_available else "insufficient_evidence"
            ),
        }

    profile_first: dict[str, tuple[ReferenceStream, ReferenceFrame, OwnerRun]] = {}
    for stream in sorted(references.streams.values(), key=lambda item: item.fdsn):
        for frame in stream.frames:
            for owner in frame.owners:
                profile_first.setdefault(owner.profile_id, (stream, frame, owner))
    profile_selections: JsonObject = {}
    for profile_id in sorted(profiles):
        found = profile_first.get(profile_id)
        if found is None:
            profile_selections[profile_id] = None
            continue
        stream, frame, owner = found
        interval_start, interval_end = bounds[frame.interval_id]
        start = max(interval_start, owner.source_first_timestamp)
        end = min(interval_end, start + REVIEW_WINDOW_NANOS)
        selection = _add_selection(
            selections,
            kind="profile_coverage",
            stream=stream,
            interval_id=frame.interval_id,
            start=start,
            end=end,
            availability="available" if start < end else "unavailable",
            extra={"qualified_profile_id": profile_id},
        )
        profile_selections[profile_id] = selection
    profile_status = (
        "available"
        if set(references.profile_counts) == profiles
        and all(value is not None for value in profile_selections.values())
        else "insufficient_evidence"
    )

    all_continuity_available = True
    for stream in sorted(references.streams.values(), key=lambda item: item.fdsn):
        occurrences: list[tuple[int, str, ReferenceFrame, JsonObject]] = []
        occurrence_rows: list[list[object]] = []
        for frame in stream.frames:
            owner_by_absolute = {
                frame.component_first_sample_index + owner.frame_first_index: owner
                for owner in frame.owners
            }
            for row in frame.continuity_occurrences:
                absolute = legacy._integer(row[0], "continuity occurrence index")
                value = legacy._object(row[1], "continuity occurrence")
                occurrence_owner = owner_by_absolute.get(absolute)
                if occurrence_owner is None:
                    raise QualifiedCountEvaluationError(
                        "review continuity occurrence has no owner"
                    )
                class_id = _continuity_class(value)
                occurrences.append(
                    (
                        occurrence_owner.source_first_timestamp,
                        class_id,
                        frame,
                        value,
                    )
                )
                occurrence_rows.append(
                    [
                        frame.frame_ordinal,
                        absolute,
                        value,
                        occurrence_owner.source_first_timestamp,
                    ]
                )
        occurrences.sort(key=lambda item: (item[0], item[1]))
        class_counts = Counter(item[1] for item in occurrences)
        representatives: dict[str, tuple[int, str, ReferenceFrame, JsonObject]] = {}
        for occurrence_item in occurrences:
            representatives.setdefault(occurrence_item[1], occurrence_item)
        selected_classes = sorted(
            representatives.values(), key=lambda item: (item[0], item[1])
        )[:8]
        reset_selections: list[JsonObject] = []
        recoveries_available = True
        valid_by_interval = {
            interval_id: _valid_reference_arrays(stream, interval_id)[0]
            for interval_id in bounds
        }
        for timestamp, class_id, frame, value in selected_classes:
            valid_timestamps = valid_by_interval[frame.interval_id]
            eligible = valid_timestamps[valid_timestamps >= timestamp]
            recovery = int(eligible[0]) if eligible.size else None
            interval_start, interval_end = bounds[frame.interval_id]
            start = max(interval_start, timestamp)
            desired_end = start + REVIEW_WINDOW_NANOS
            if recovery is not None:
                desired_end = max(desired_end, recovery + SAMPLE_PERIOD_NANOS)
            end = min(interval_end, desired_end)
            available = recovery is not None and start < end
            recoveries_available &= available
            reset_selections.append(
                _add_selection(
                    selections,
                    kind="continuity_reset_class",
                    stream=stream,
                    interval_id=frame.interval_id,
                    start=start,
                    end=end,
                    availability="available" if available else "unavailable",
                    extra={
                        "reset_class": class_id,
                        "representative_continuity": value,
                        "representative_unix_nanos": timestamp,
                        "first_post_warmup_recovery_unix_nanos": recovery,
                        "all_occurrences_in_class": class_counts[class_id],
                    },
                )
            )
        continuity_available = (
            bool(occurrences)
            and len(representatives) <= 8
            and len(reset_selections) == len(representatives)
            and recoveries_available
        )
        all_continuity_available &= continuity_available
        station = legacy._object(by_station.get(stream.station_id), "review station")
        station["continuity"] = {
            "all_occurrences_retained_in_machine_topology": True,
            "all_occurrence_count": len(occurrences),
            "all_occurrences_sha256": public._rust_ordered_domain_hash(
                REVIEW_SELECTION_HASH_DOMAIN, occurrence_rows
            ),
            "observed_reset_class_counts": dict(sorted(class_counts.items())),
            "observed_reset_classes": len(representatives),
            "maximum_observed_reset_classes": 8,
            "representative_and_first_recovery_selections": reset_selections,
            "status": (
                "available" if continuity_available else "insufficient_evidence"
            ),
        }

    if len(selections) > diagnostic.MAXIMUM_ARTIFACTS:
        raise QualifiedCountEvaluationError(
            "frozen review selection exceeds its artifact-count cap"
        )
    instruments_available = set(references.streams) == REQUIRED_STREAMS
    required_available = (
        instruments_available
        and base_classes_available
        and profile_status == "available"
        and all_continuity_available
    )
    core: JsonObject = {
        "selection_identity": (
            "independent-reference-predeclared-context-count-domain-selection/1"
        ),
        "selection_uses_candidate_values_coefficients_residuals_or_disagreement": (
            False
        ),
        "by_station": by_station,
        "profile_coverage": {
            "required_profile_ids": sorted(profiles),
            "observed_profile_counts": references.profile_counts,
            "plot_selections_by_profile": profile_selections,
            "status": profile_status,
        },
        "instrument_classes_status": (
            "available" if instruments_available else "insufficient_evidence"
        ),
        "required_selection_status": (
            "available" if required_available else "insufficient_evidence"
        ),
        "required_morphologies": ["impulsive", "emergent"],
        "morphology_status": (
            "pending_human_review"
            if base_classes_available
            else "insufficient_evidence"
        ),
        "catalog_supplies_phase_truth": False,
        "selections": selections,
        "selection_count": len(selections),
        "maximum_selection_count": diagnostic.MAXIMUM_ARTIFACTS,
    }
    return {
        **core,
        "selection_sha256": public._rust_ordered_domain_hash(
            REVIEW_SELECTION_HASH_DOMAIN, core
        ),
    }


def _review_arrays(
    stream: ReferenceStream,
    candidate_frames: tuple[FloatArray, ...],
    selection: JsonObject,
) -> tuple[Int64Array, FloatArray, FloatArray, FloatArray, Int64Array] | None:
    interval_id = legacy._string(selection.get("interval_id"), "review interval")
    start = legacy._integer(selection.get("start_unix_nanos"), "review start")
    end = legacy._integer(selection.get("end_exclusive_unix_nanos"), "review end")
    timestamps_parts: list[Int64Array] = []
    raw_parts: list[FloatArray] = []
    reference_parts: list[FloatArray] = []
    candidate_parts: list[FloatArray] = []
    valid_parts: list[Int64Array] = []
    for frame, candidate in zip(stream.frames, candidate_frames, strict=True):
        if frame.interval_id != interval_id:
            continue
        timestamps = _frame_timestamps(frame)
        indices = np.flatnonzero((timestamps >= start) & (timestamps < end))
        if indices.size == 0:
            continue
        valid = np.zeros(frame.raw_counts.size, dtype=np.int64)
        valid[frame.comparison_indices] = 1
        timestamps_parts.append(timestamps[indices])
        raw_parts.append(np.asarray(frame.raw_counts[indices], dtype=np.float64))
        reference_parts.append(frame.filtered[indices])
        candidate_parts.append(candidate[indices])
        valid_parts.append(valid[indices])
    if not timestamps_parts:
        return None
    timestamps = np.concatenate(timestamps_parts)
    order = np.argsort(timestamps, kind="stable")
    timestamps = timestamps[order]
    if timestamps.size > 1 and np.any(np.diff(timestamps) <= 0):
        raise QualifiedCountEvaluationError(
            "review selection contains overlapping sample timestamps"
        )
    return (
        timestamps,
        np.concatenate(raw_parts)[order],
        np.concatenate(reference_parts)[order],
        np.concatenate(candidate_parts)[order],
        np.concatenate(valid_parts)[order],
    )


def _write_review_plot(
    directory: Path,
    stream: ReferenceStream,
    candidate_frames: tuple[FloatArray, ...],
    selection: JsonObject,
    *,
    development: bool = False,
) -> JsonObject | None:
    import matplotlib.pyplot as plt

    arrays = _review_arrays(stream, candidate_frames, selection)
    if arrays is None:
        return None
    timestamps, raw, reference, candidate, valid = arrays
    start = legacy._integer(selection.get("start_unix_nanos"), "plot start")
    seconds = (timestamps - start).astype(np.float64) / 1.0e9
    gaps = np.flatnonzero(np.diff(timestamps) != SAMPLE_PERIOD_NANOS) + 1

    def broken(values: FloatArray) -> FloatArray:
        result = np.asarray(values, dtype=np.float64).copy()
        result[gaps] = np.nan
        return result

    figure, axes = plt.subplots(4, 1, figsize=(9.6, 7.2), dpi=100, sharex=True)
    try:
        axes[0].plot(seconds, broken(raw), linewidth=0.55, color="#4c566a")
        axes[0].set_ylabel("raw counts")
        axes[1].plot(
            seconds,
            broken(candidate),
            linewidth=0.7,
            label="Rust production" if development else "series A",
        )
        axes[1].plot(
            seconds,
            broken(reference),
            linewidth=0.6,
            alpha=0.8,
            label="SciPy reference" if development else "series B",
        )
        axes[1].set_ylabel("causal counts")
        axes[1].legend(loc="upper right")
        axes[2].plot(
            seconds,
            broken(candidate - reference),
            linewidth=0.65,
            color="#bf616a",
        )
        axes[2].set_ylabel("production minus reference" if development else "A minus B")
        axes[3].step(seconds, valid, linewidth=0.65, where="post")
        axes[3].set_ylabel("eligible")
        axes[3].set_ylim(-0.05, 1.05)
        axes[3].set_xlabel("seconds from selected native timestamp")
        kind = legacy._string(selection.get("kind"), "plot kind")
        review_kind = "development" if development else "blinded"
        figure.suptitle(
            f"Qualified count-domain {review_kind} review — {stream.fdsn} — {kind}"
        )
        figure.text(
            0.01,
            0.006,
            (
                "digital counts; sensitivity_applied=false; response_removed=false; "
                f"valid={int(np.count_nonzero(valid))}/{valid.size}"
            ),
            fontsize=7,
        )
        figure.tight_layout(rect=(0.0, 0.03, 1.0, 0.96))
        canvas = cast(Any, figure.canvas)
        rgba_bytes, (width, height) = canvas.print_to_buffer()
        rgba = np.frombuffer(rgba_bytes, dtype=np.uint8).reshape((height, width, 4))
    finally:
        plt.close(figure)
    indexed = (
        Image.fromarray(rgba)
        .convert("RGB")
        .quantize(
            colors=256,
            method=Image.Quantize.MEDIANCUT,
            dither=Image.Dither.NONE,
        )
    )
    ordinal = legacy._integer(selection.get("selection_ordinal"), "selection ordinal")
    safe_fdsn = stream.fdsn.replace(".", "_").replace("--", "empty")
    kind = legacy._string(selection.get("kind"), "plot kind")
    name = f"{ordinal:02d}-{safe_fdsn}-{kind}.png"
    path = directory / name
    with path.open("x+b") as handle:
        indexed.save(handle, format="PNG", optimize=False, compress_level=9)
        handle.flush()
        os.fsync(handle.fileno())
        handle.seek(0)
        payload = handle.read()
    with Image.open(path) as observed:
        observed.load()
        if (
            observed.size != (diagnostic.WIDTH, diagnostic.HEIGHT)
            or observed.mode != "P"
        ):
            raise QualifiedCountEvaluationError(
                "review PNG shape or indexed color model changed"
            )
    if len(payload) > diagnostic.MAXIMUM_BYTES_PER_ARTIFACT:
        raise QualifiedCountEvaluationError("review PNG exceeds its per-artifact cap")
    selection_fields: JsonObject = {
        key: selection[key]
        for key in (
            "selection_ordinal",
            "kind",
            "station_id",
            "fdsn",
            "interval_id",
            "start_unix_nanos",
            "end_exclusive_unix_nanos",
            "availability",
            "qualified_profile_id",
            "reset_class",
            "representative_unix_nanos",
            "first_post_warmup_recovery_unix_nanos",
        )
        if key in selection
    }
    return {
        **selection_fields,
        "source_samples": int(timestamps.size),
        "valid_samples": int(np.count_nonzero(valid)),
        "relative_file": name,
        "bytes": len(payload),
        "sha256": _sha256_bytes(payload),
        "width_pixels": diagnostic.WIDTH,
        "height_pixels": diagnostic.HEIGHT,
        "color_model": "indexed_256_color",
        "reviewer_plot_is_candidate_name_blinded": not development,
        "series_mapping_for_evidence_owner": (
            {
                "Rust production": "Rust production",
                "SciPy reference": "independent SciPy reference",
            }
            if development
            else {"A": "Rust production", "B": "independent SciPy reference"}
        ),
        "contains_provider_derived_values": True,
        "public_redistribution_authorized": False,
    }


def _write_review_aids(
    directory: Path,
    references: ReferenceBundle,
    candidate: CandidateEvaluation,
    frozen_selection: JsonObject,
    *,
    development: bool = False,
) -> JsonObject:
    """Atomically write bounded review PNGs with explicit development labels."""
    import matplotlib

    matplotlib.use("Agg")
    matplotlib.rcParams["path.simplify"] = False
    if (
        not directory.is_absolute()
        or directory.exists()
        or not directory.parent.is_dir()
        or directory.parent.is_symlink()
    ):
        raise QualifiedCountEvaluationError(
            "diagnostic directory must be new under one regular absolute parent"
        )
    temporary = Path(
        tempfile.mkdtemp(prefix=f".{directory.name}-", dir=directory.parent)
    )
    artifacts: list[JsonObject] = []
    try:
        for value in legacy._array(
            frozen_selection.get("selections"), "frozen review selections"
        ):
            selection = legacy._object(value, "frozen review selection")
            fdsn = legacy._string(selection.get("fdsn"), "selection FDSN")
            stream = references.streams.get(fdsn)
            frames = candidate.frame_values.get(fdsn)
            if stream is None or frames is None:
                raise QualifiedCountEvaluationError(
                    "frozen review selection names an absent stream"
                )
            artifact = _write_review_plot(
                temporary, stream, frames, selection, development=development
            )
            if artifact is not None:
                artifacts.append(artifact)
                if len(artifacts) > diagnostic.MAXIMUM_ARTIFACTS:
                    raise QualifiedCountEvaluationError(
                        "diagnostic artifact count exceeds its cap"
                    )
                if (
                    sum(
                        legacy._integer(item.get("bytes"), "diagnostic bytes")
                        for item in artifacts
                    )
                    > diagnostic.MAXIMUM_TOTAL_BYTES
                ):
                    raise QualifiedCountEvaluationError(
                        "diagnostic artifacts exceed their total byte cap"
                    )
        total = sum(
            legacy._integer(item.get("bytes"), "diagnostic bytes") for item in artifacts
        )
        temporary.replace(directory)
        return {
            **frozen_selection,
            **(
                {
                    "diagnostic_schema_version": (
                        "eew.qualified-count-development-diagnostic/1"
                    ),
                    "development_only": True,
                }
                if development
                else {**diagnostic.identity_fields(), **review_aid.identity_fields()}
            ),
            "artifacts": artifacts,
            "artifact_count": len(artifacts),
            "maximum_artifacts": diagnostic.MAXIMUM_ARTIFACTS,
            "maximum_bytes_per_artifact": diagnostic.MAXIMUM_BYTES_PER_ARTIFACT,
            "total_bytes": total,
            "maximum_total_bytes": diagnostic.MAXIMUM_TOTAL_BYTES,
            "all_artifacts_private": True,
            "partial_output_inspected": False,
        }
    except BaseException:
        shutil.rmtree(temporary, ignore_errors=True)
        raise


def _numerical_verdict(metrics: dict[str, JsonObject]) -> str:
    verdicts = {
        legacy._string(value.get("verdict"), "stream verdict")
        for value in metrics.values()
    }
    if "fail" in verdicts:
        return "fail"
    if verdicts == {"pass"}:
        return "pass"
    return "insufficient_evidence"


def _argument_path(value: str, label: str, *, existing: bool) -> Path:
    path = Path(value)
    if not path.is_absolute() or path.is_symlink():
        raise QualifiedCountEvaluationError(
            f"{label} must be an absolute non-symlink path"
        )
    resolved = path.resolve()
    if existing and not resolved.exists():
        raise QualifiedCountEvaluationError(f"{label} does not exist")
    return resolved


def _require_attempt_shape(
    profile_preflight_path: Path,
    plan_path: Path,
    manifest_path: Path,
    diagnostic_directory: Path,
    output_path: Path,
) -> None:
    if (
        manifest_path.name != "manifest.json"
        or not manifest_path.is_file()
        or manifest_path.is_symlink()
    ):
        raise QualifiedCountEvaluationError("EXP-0018 production manifest is not exact")
    production_directory = manifest_path.parent
    parent = production_directory.parent
    if (
        profile_preflight_path.parent != parent
        or plan_path.parent != parent
        or diagnostic_directory.parent != parent
        or output_path.parent != parent
    ):
        raise QualifiedCountEvaluationError(
            "EXP-0018 artifacts must share one attempt parent"
        )
    if parent.is_symlink() or production_directory.is_symlink():
        raise QualifiedCountEvaluationError("EXP-0018 attempt contains a symlink")
    actual = {path.resolve() for path in parent.iterdir()}
    expected = {
        profile_preflight_path.resolve(),
        plan_path.resolve(),
        production_directory.resolve(),
    }
    if actual != expected:
        raise QualifiedCountEvaluationError(
            "EXP-0018 evaluator parent must initially contain only preflight, "
            "plan, and production"
        )
    expected_production_names = {
        "manifest.json",
        "admitted-integers.json",
        "candidate-values.json",
    }
    if {path.name for path in production_directory.iterdir()} != (
        expected_production_names
    ) or any(
        not path.is_file() or path.is_symlink()
        for path in production_directory.iterdir()
    ):
        raise QualifiedCountEvaluationError(
            "EXP-0018 production directory contents changed"
        )


def _encode_sized_result(result: JsonObject, committed_bytes: int) -> bytes:
    budget = legacy._object(result.get("artifact_budget"), "artifact budget")
    result_bytes = 0
    for _ in range(8):
        budget["result_bytes"] = result_bytes
        budget["all_private_outputs_bytes"] = committed_bytes + result_bytes
        core = dict(result)
        core.pop("deterministic_summary_sha256", None)
        result["deterministic_summary_sha256"] = public._rust_ordered_domain_hash(
            RESULT_HASH_DOMAIN, core
        )
        encoded = (
            json.dumps(
                result,
                indent=2,
                sort_keys=True,
                ensure_ascii=False,
                allow_nan=False,
            ).encode("utf-8")
            + b"\n"
        )
        if len(encoded) == result_bytes:
            return encoded
        result_bytes = len(encoded)
    raise QualifiedCountEvaluationError("result byte accounting did not converge")


def evaluate_run(args: argparse.Namespace) -> JsonObject:
    """Run one exact-bound independent EXP-0018 count-domain comparison."""
    object_root = _argument_path(args.object_root, "object root", existing=True)
    receipt_path = _argument_path(args.receipt, "receipt", existing=True)
    configuration_path = _argument_path(
        args.configuration, "configuration", existing=True
    )
    registration_path = _argument_path(
        args.registration, "EXP-0018 registration", existing=True
    )
    review_criteria_path = _argument_path(
        args.review_criteria, "EXP-0018 review criteria", existing=True
    )
    if not args.profile_preflight or not args.profile_preflight_sha256:
        raise QualifiedCountEvaluationError(
            "EXP-0018 evaluation requires its profile preflight"
        )
    profile_preflight_path = _argument_path(
        args.profile_preflight, "EXP-0018 profile preflight", existing=True
    )
    plan_path = _argument_path(args.plan, "EXP-0018 plan", existing=True)
    manifest_path = _argument_path(
        args.production_export, "EXP-0018 production manifest", existing=True
    )
    diagnostic_directory = _argument_path(
        args.diagnostic_directory, "EXP-0018 diagnostics", existing=False
    )
    output_path = _argument_path(args.output, "EXP-0018 result", existing=False)
    for path, label in (
        (object_root, "object root"),
        (receipt_path, "receipt"),
        (profile_preflight_path, "EXP-0018 profile preflight"),
        (plan_path, "EXP-0018 plan"),
        (manifest_path, "EXP-0018 production manifest"),
    ):
        legacy._require_private_path(path, label, existing=True)
    legacy._require_private_path(output_path, "EXP-0018 result", existing=False)
    legacy._require_private_path(
        diagnostic_directory, "EXP-0018 diagnostics", existing=False
    )
    if output_path.exists() or diagnostic_directory.exists():
        raise QualifiedCountEvaluationError(
            "EXP-0018 outputs must be fresh and no-clobber"
        )
    _require_attempt_shape(
        profile_preflight_path,
        plan_path,
        manifest_path,
        diagnostic_directory,
        output_path,
    )
    if args.registration_sha256 != REGISTRATION_SHA256:
        raise QualifiedCountEvaluationError("EXP-0018 registration hash is not frozen")
    if args.review_criteria_sha256 != REVIEW_CRITERIA_SHA256:
        raise QualifiedCountEvaluationError(
            "EXP-0018 review-criteria hash is not frozen"
        )
    base._require_registered_corpus_hashes(
        args.receipt_sha256, args.configuration_sha256
    )

    _, receipt = _read_bound_json(
        receipt_path,
        args.receipt_sha256,
        MAXIMUM_PRODUCTION_BYTES,
        "receipt",
    )
    _, configuration = _read_bound_json(
        configuration_path,
        args.configuration_sha256,
        MAXIMUM_PRODUCTION_BYTES,
        "configuration",
    )
    _, registration = _read_bound_json(
        registration_path,
        args.registration_sha256,
        MAXIMUM_RESULT_BYTES,
        "EXP-0018 registration",
    )
    _, criteria = _read_bound_json(
        review_criteria_path,
        args.review_criteria_sha256,
        MAXIMUM_RESULT_BYTES,
        "EXP-0018 review criteria",
    )
    preflight_serialized, _profile_preflight = _read_bound_json(
        profile_preflight_path,
        args.profile_preflight_sha256,
        MAXIMUM_PREFLIGHT_AND_PLAN_BYTES,
        "EXP-0018 profile preflight",
    )
    plan_serialized, plan = _read_bound_json(
        plan_path,
        args.plan_sha256,
        MAXIMUM_PREFLIGHT_AND_PLAN_BYTES,
        "EXP-0018 plan",
    )
    manifest_serialized, manifest = _read_bound_json(
        manifest_path,
        args.production_export_sha256,
        MAXIMUM_PRODUCTION_BYTES,
        "EXP-0018 production manifest",
    )
    if (
        len(preflight_serialized) + len(plan_serialized)
        > MAXIMUM_PREFLIGHT_AND_PLAN_BYTES
    ):
        raise QualifiedCountEvaluationError(
            "EXP-0018 preflight and plan exceed their combined cap"
        )
    pair = plan_contract.validate_pair(profile_preflight_path, plan_path)
    if (
        pair.get("profile_preflight_sha256") != args.profile_preflight_sha256
        or pair.get("value_free_plan_sha256") != args.plan_sha256
    ):
        raise QualifiedCountEvaluationError(
            "EXP-0018 strict plan validation changed its input binding"
        )
    _validate_registration(registration)
    review = _validate_review_criteria(criteria)
    descriptors, production_coefficients, coefficient_error = _validate_manifest(
        manifest,
        serialized=manifest_serialized,
        configuration=configuration,
        configuration_sha256=args.configuration_sha256,
        receipt_sha256=args.receipt_sha256,
        profile_preflight_sha256=args.profile_preflight_sha256,
        plan_sha256=args.plan_sha256,
        plan=plan,
    )
    production_directory = manifest_path.parent
    production_bytes = sum(
        path.stat().st_size for path in production_directory.iterdir()
    )
    if production_bytes > MAXIMUM_PRODUCTION_BYTES:
        raise QualifiedCountEvaluationError(
            "EXP-0018 production directory exceeds its byte cap"
        )

    # This is the only sidecar opened before the independent reference freeze.
    admitted_serialized, admitted, admitted_sha256 = _read_sidecar(
        production_directory,
        descriptors["admitted-integers.json"],
        "EXP-0018 admitted integers",
    )
    inventories = base._read_inventories(object_root, receipt, configuration)
    references = _build_references(
        admitted,
        serialized=admitted_serialized,
        admitted_sha256=admitted_sha256,
        configuration=configuration,
        inventories=inventories,
        plan=plan,
        configuration_sha256=args.configuration_sha256,
        profile_preflight_sha256=args.profile_preflight_sha256,
        plan_sha256=args.plan_sha256,
        coefficient_vector=production_coefficients,
    )
    frozen_selection = _select_review_slices(review, configuration, references)
    del admitted, admitted_serialized

    # Candidate values are deliberately unopened until both the numerical
    # reference and every visual-review selection are independently frozen.
    candidate_serialized, candidate, candidate_sha256 = _read_sidecar(
        production_directory,
        descriptors["candidate-values.json"],
        "EXP-0018 candidate values",
    )
    candidate_evaluation = _validate_candidate(
        candidate,
        serialized=candidate_serialized,
        references=references,
        configuration_sha256=args.configuration_sha256,
        profile_preflight_sha256=args.profile_preflight_sha256,
        plan_sha256=args.plan_sha256,
        plan=plan,
        coefficient_error=coefficient_error,
    )
    del candidate, candidate_serialized
    numerical_verdict = _numerical_verdict(candidate_evaluation.metrics)
    diagnostics = _write_review_aids(
        diagnostic_directory,
        references,
        candidate_evaluation,
        frozen_selection,
    )
    selection_status = legacy._string(
        diagnostics.get("required_selection_status"), "review selection status"
    )
    physical_review_status = (
        "pending_human_review"
        if selection_status == "available"
        else "insufficient_evidence_missing_review_class"
    )
    scientific_gate_c1 = (
        "fail_registered_numerical_threshold"
        if numerical_verdict == "fail"
        else "insufficient_evidence_numerical_or_sample_floor"
        if numerical_verdict == "insufficient_evidence"
        else "insufficient_evidence_missing_review_class"
        if selection_status != "available"
        else "insufficient_evidence_pending_human_review"
    )
    claim_limits: JsonObject = {
        "universal_miniSEED_equivalence": False,
        "FDSN_conformance_of_nonzero_reserved_octet": False,
        "physical_amplitude_or_response_accuracy": False,
        "acceleration_velocity_or_cross_instrument_amplitude_equivalence": False,
        "ground_motion_magnitude_or_intensity": False,
        "detector_threshold_tuning": False,
        "detector_or_picker_selection": False,
        "association_source_or_decision_performance": False,
        "regional_transfer_or_protected_performance": False,
        "captured_or_modeled_latency": False,
        "warning_time_or_warning_capability": False,
        "public_candidate_or_operational_qualification": False,
        "official_alert_equivalence": False,
    }
    preflight_and_plan_bytes = len(preflight_serialized) + len(plan_serialized)
    diagnostic_bytes = legacy._integer(
        diagnostics.get("total_bytes"), "diagnostic bytes"
    )
    committed_without_result = (
        preflight_and_plan_bytes + production_bytes + diagnostic_bytes
    )
    result: JsonObject = {
        "schema_version": RESULT_SCHEMA,
        "evaluator_identity": EVALUATOR_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "qualification": (
            "registered product-reachable qualified digital-count causal-passband "
            "comparison; not physical amplitude, detector performance, latency, "
            "warning, protected, public-candidate, or operational qualification"
        ),
        "input_sha256": {
            "receipt": args.receipt_sha256,
            "configuration": args.configuration_sha256,
            "exp0018_registration": args.registration_sha256,
            "review_criteria": args.review_criteria_sha256,
            "profile_preflight": args.profile_preflight_sha256,
            "value_free_plan": args.plan_sha256,
            "production_manifest": args.production_export_sha256,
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
            "record_rows": len(references.record_rows),
            "record_rows_emitted_by_plan": False,
            "record_rows_reconstructed_from_admitted_provenance": True,
            "record_rows_sha256": plan["record_rows_sha256"],
            "candidate_valid_samples_by_stream": plan[
                "candidate_valid_samples_by_stream"
            ],
            "profile_rows_sha256": plan["profile_rows_sha256"],
            "profile_classification_before_amplitudes": True,
            "qualified_header_preflight_and_full_decode_topology_equal": True,
            "waveform_amplitudes_used_to_build_plan": False,
            "evaluator_reopened_waveform_payloads": False,
        },
        "reference_freeze": {
            "reference_identity": INDEPENDENT_REFERENCE_IDENTITY,
            "reference_freeze_sha256": references.freeze_sha256,
            "frozen_before_candidate_open": True,
            "review_selection_frozen_before_candidate_open": True,
            "review_selection_sha256": frozen_selection["selection_sha256"],
            "candidate_file_opened_before_freeze": False,
            "private_miniSEED_decode_count": 0,
            "StationXML_sensitivity_used_numerically": False,
        },
        "reference_order": {
            "admitted_integers_and_input_bases_opened_first": True,
            "independent_stationxml_and_scipy_reference_frozen_next": True,
            "review_selection_frozen_before_candidate_open": True,
            "candidate_values_opened_last": True,
            "candidate_file_contains_no_reference_input": True,
            "production_full_private_raw_decode_count": 1,
            "independent_private_raw_decode_performed": False,
        },
        "filter_contract": {
            "identity": "scipy.signal.butter+sosfilt/1.18.0",
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "high_pass_order": 2,
            "high_pass_hz": 0.5,
            "low_pass_order": 2,
            "low_pass_hz": 20.0,
            "section_order": ["high_pass", "low_pass"],
            "state_form": "direct_form_II_transposed",
            "initial_state": "zero_per_exact_continuity_reset",
            "warmup_samples": WARMUP_SAMPLES,
            "lookahead_samples": 0,
            "value_domain": "digital_counts",
            "sensitivity_applied": False,
            "response_removed": False,
            "resampled": False,
            "orientation_applied": False,
        },
        "profile_coverage": {
            "observed_profile_counts_in_compared_records": references.profile_counts,
            "registered_profile_ids": sorted(public.REQUIRED_PROFILES),
            "all_observed_records_qualified": True,
            "unqualified_profile_count": 0,
            "nonzero_reserved_octet_interpreted_semantically": False,
            "nonzero_reserved_octet_FDSN_conformance_claimed": False,
        },
        "natural_record_comparisons": candidate_evaluation.metrics,
        "reference_warning_counts": {},
        "review_selection": diagnostics,
        "stage_two_numerical_verdict": numerical_verdict,
        "physical_review_status": physical_review_status,
        "scientific_gate_c1": scientific_gate_c1,
        "detector_or_picker_selection_authorized": False,
        "artifact_budget": {
            "profile_preflight_and_plan_bytes": preflight_and_plan_bytes,
            "maximum_profile_preflight_and_plan_bytes": (
                MAXIMUM_PREFLIGHT_AND_PLAN_BYTES
            ),
            "production_directory_bytes": production_bytes,
            "maximum_production_directory_bytes": MAXIMUM_PRODUCTION_BYTES,
            "diagnostic_bytes": diagnostic_bytes,
            "maximum_diagnostic_bytes": MAXIMUM_DIAGNOSTIC_BYTES,
            "result_bytes": 0,
            "maximum_result_bytes": MAXIMUM_RESULT_BYTES,
            "all_private_outputs_bytes": 0,
            "maximum_all_private_outputs_bytes": MAXIMUM_ALL_PRIVATE_OUTPUTS_BYTES,
        },
        "claim_limits": claim_limits,
    }
    try:
        encoded = _encode_sized_result(result, committed_without_result)
        if len(encoded) > MAXIMUM_RESULT_BYTES:
            raise QualifiedCountEvaluationError("EXP-0018 result exceeds its byte cap")
        total = committed_without_result + len(encoded)
        if total > MAXIMUM_ALL_PRIVATE_OUTPUTS_BYTES:
            raise QualifiedCountEvaluationError(
                "EXP-0018 output set exceeds its total byte cap"
            )
        legacy._atomic_write_new(output_path, encoded)
    except BaseException:
        shutil.rmtree(diagnostic_directory, ignore_errors=True)
        raise
    return result


def main() -> int:
    """Run the frozen EXP-0018 independent comparison command."""
    try:
        result = evaluate_run(base.build_parser(__doc__).parse_args())
    except (
        OSError,
        ValueError,
        QualifiedCountEvaluationError,
        plan_contract.QualifiedCountPlanError,
        diagnostic.DiagnosticContractError,
        base.NativePassbandError,
        legacy.StageTwoError,
    ) as error:
        print(f"EXP-0018 comparison failed: {error}", file=sys.stderr)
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
