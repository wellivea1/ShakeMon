"""Frozen EXP-0010 raw-record/source-sample Gate-A reference evaluator.

The alignment plan hashes and header-decodes each exact miniSEED record before
decoded amplitude arrays are available. Production and reference pair only by
interval, FDSN stream, raw-record SHA-256, and source sample index. A coalesced
whole-object trace start is never used as a later record's timestamp identity.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import platform
import shutil
import sys
import warnings
from collections import Counter
from collections.abc import Callable
from dataclasses import asdict, dataclass, replace
from io import BytesIO
from itertools import pairwise
from pathlib import Path
from typing import Any, Final

import numpy as np
from obspy import UTCDateTime, read, read_inventory  # type: ignore[import-untyped]

from eew_reference import gate_a_stage_two as legacy

JsonObject = legacy.JsonObject
FloatArray = legacy.FloatArray
StageTwoError = legacy.StageTwoError
ReferenceProcessor = Callable[[Any, Any, str, float], tuple[FloatArray, list[str]]]

RESULT_SCHEMA: Final = "eew.gate-a-event-rich-stage-2-evaluation/9"
EVALUATOR_IDENTITY: Final = "eew-reference/exp0010-record-sample-gate-a-stage-2/1"
PRODUCTION_SCHEMA: Final = "eew.gate-a-event-rich-stage-2-production/9"
PRODUCTION_EXPORTER_IDENTITY: Final = (
    "eew-core/exp0010-record-sample-gate-a-stage-2-production-export/1"
)
REGISTRATION_SCHEMA: Final = "eew.exp0010-record-sample-reference-registration/1"
REGISTRATION_CORRECTION_SCHEMA: Final = (
    "eew.exp0010-record-sample-reference-registration-correction/1"
)
ALIGNMENT_IDENTITY: Final = "raw-record-content-sample-projection/1"
TIMING_SCHEMA: Final = "eew.gate-a-semantic-alignment-timing/1"
SEGMENT_IDENTITY: Final = "record-aware-precision-bounded-uninterrupted-segment/1"
MISSING_REASON: Final = "raw_record_source_sample_mapping_unavailable"
PLAN_HASH_DOMAIN: Final = b"eew-exp0010-record-sample-alignment-plan-v1\0"
RESULT_HASH_DOMAIN: Final = b"eew-gate-a-exp0010-record-sample-evaluation-v1\0"
MAPPING_ROWS_HASH_DOMAIN: Final = b"eew-exp0010-record-sample-mapping-rows-v1\0"
SEGMENT_HASH_DOMAIN: Final = b"eew-exp0010-reference-record-segment-v1\0"
PUBLIC_FIXTURE_RESULT_HASH_DOMAIN: Final = b"eew-exp0010-public-fixture-result-v1\0"
PUBLIC_FIXTURE_SCHEMA: Final = "eew.exp0010-public-cross-language-production/1"
PUBLIC_EXPECTED_SCHEMA: Final = "eew.exp0010-public-cross-language-expected/1"
PUBLIC_MANIFEST_SCHEMA: Final = "eew.exp0010-public-cross-language-manifest/1"
PUBLIC_RESULT_SCHEMA: Final = "eew.exp0010-public-cross-language-evaluation/1"
PUBLIC_GENERATOR_IDENTITY: Final = "eew-core/exp0010-public-cross-language-fixture/1"
PUBLIC_EVALUATOR_IDENTITY: Final = (
    "eew-reference/exp0010-public-cross-language-evaluator/1"
)
NATIVE_PERIOD_NANOS: Final = 10_000_000
OUTPUT_PERIOD_NANOS: Final = 20_000_000
WINDOW_NANOS: Final = 1_000_000_000
RESAMPLING_FACTOR: Final = 2
HALF_NATIVE_PERIOD_NANOS: Final = NATIVE_PERIOD_NANOS // 2
MAX_OBJECT_BYTES: Final = 256 * 1_048_576
MAX_PUBLIC_JSON_BYTES: Final = 8 * 1_048_576
MAX_RECORDS_PER_OBJECT: Final = 1_000_000
EXACT_CORPUS_RECORD_BYTES: Final = 512
SUPPORTED_ENCODING_CODES: Final = frozenset({1, 3, 4, 5, 10, 11})

PRECISION_QUANTA: Final = {
    "mini_seed2_fixed_header": 100_000,
    "mini_seed2_blockette1001": 1_000,
}


@dataclass(frozen=True)
class RecordTarget:
    """One production target and its exact exported source owner."""

    station_id: str
    interval_id: str
    fdsn: str
    window_index: int
    output_index: int
    native_index: int
    production_timestamp: int
    capture_record_id: str | None
    source_sample_index: int | None
    expected_record_start_nanos: int | None
    expected_record_precision_basis: str | None
    expected_record_quantum_nanos: int | None
    expected_reference_timestamp: int | None
    signed_owner_residual_nanos: int | None
    allowed_residual_nanos: int | None
    precondition_failure: str | None


@dataclass(frozen=True)
class ReferenceRecord:
    """Value-free independently hashed and header-decoded miniSEED record."""

    interval_id: str
    fdsn: str
    object_identity: str
    ordinal: int
    raw_offset: int
    record_length: int
    record_sha256: str
    start_nanos: int
    sample_count: int
    sample_period_nanos: int
    timing_precision_basis: str
    timing_quantum_nanos: int
    encoding_code: int
    byte_order_code: int
    segment_id: str
    segment_sample_offset: int

    @property
    def expected_next_nanos(self) -> int:
        """Return the next sample time on this record's encoded grid."""
        return self.start_nanos + self.sample_count * self.sample_period_nanos


@dataclass(frozen=True)
class ReferenceSegment:
    """One explicit uninterrupted processing segment."""

    segment_id: str
    interval_id: str
    fdsn: str
    object_identity: str
    record_sha256: tuple[str, ...]
    start_nanos: int
    sample_count: int


@dataclass(frozen=True)
class RecordTopology:
    """Header-only record and segment plan for one object."""

    records: tuple[ReferenceRecord, ...]
    segments: tuple[ReferenceSegment, ...]
    warnings: tuple[str, ...]


@dataclass(frozen=True)
class RecordAlignmentEntry:
    """One target's record/sample mapping result without an amplitude."""

    station_id: str
    interval_id: str
    fdsn: str
    window_index: int
    output_index: int
    native_index: int
    production_timestamp: int
    status: str
    capture_record_id: str | None
    source_sample_index: int | None
    reference_segment_id: str | None
    reference_segment_index: int | None
    reference_timestamp: int | None
    signed_residual_nanos: int | None
    allowed_residual_nanos: int | None


@dataclass(frozen=True)
class _RecordObjectBinding:
    waveform_path: Path
    fdsn: str
    interval_id: str
    object_identity: str
    topology: RecordTopology


@dataclass
class _RecordStreamPlan:
    station_id: str
    fdsn: str
    inventory: Any
    output_unit: str
    residual_delay_seconds: float
    direction_zne: tuple[float, float, float]
    bindings: list[_RecordObjectBinding]
    entries: list[RecordAlignmentEntry]
    report: JsonObject


def _require_exact_fields(value: JsonObject, fields: set[str], label: str) -> None:
    legacy._require_exact_fields(value, fields, label)


def _lower_hex(value: object, length: int, label: str) -> str:
    text = legacy._string(value, label)
    if len(text) != length or any(
        character not in "0123456789abcdef" for character in text
    ):
        raise StageTwoError(f"{label} must be {length}-character lowercase hex")
    return text


def _exact_object(value: object, expected: JsonObject, label: str) -> JsonObject:
    result = legacy._object(value, label)
    _require_exact_fields(result, set(expected), label)
    if result != expected:
        raise StageTwoError(f"{label} changed")
    return result


def _exact_false_claims(value: object, label: str) -> JsonObject:
    expected = {
        "detector_threshold_tuning": False,
        "detector_or_picker_selection": False,
        "protected_comparison": False,
        "captured_or_modeled_latency": False,
        "warning_time": False,
        "warning_capability": False,
        "operational_qualification": False,
        "official_alert_equivalence": False,
    }
    return _exact_object(value, expected, label)


def validate_registration(registration: JsonObject) -> None:
    """Reject any change to the registered pre-access EXP-0010 boundary."""
    _require_exact_fields(
        registration,
        {
            "schema_version",
            "experiment_id",
            "date_registered",
            "status",
            "durable_decision",
            "predecessor",
            "registration_state",
            "public_counterexample",
            "evidence_class",
            "data_and_splits",
            "production_candidate",
            "reference_alignment",
            "reference_segment_topology",
            "independent_reference_processing",
            "public_cross_language_gate",
            "response_grid_limits",
            "natural_record_limits",
            "review_plan",
            "verdict_rules",
            "resource_and_execution_boundary",
            "continue_and_kill_rules",
            "claim_limits",
        },
        "EXP-0010 registration",
    )
    if (
        registration.get("schema_version") != REGISTRATION_SCHEMA
        or registration.get("experiment_id") != "EXP-0010"
        or registration.get("date_registered") != "2026-08-25"
        or registration.get("status")
        != "registered_before_implementation_or_private_reaccess"
        or registration.get("durable_decision") != "ADR-0048"
    ):
        raise StageTwoError("EXP-0010 registration identity changed")

    _exact_object(
        registration.get("predecessor"),
        {
            "experiment_id": "EXP-0009",
            "disposition": (
                "complete_insufficient_evidence_under_frozen_semantic_window_reference"
            ),
            "machine_report_sha256": (
                "bd83a2c6d1ec56a42d66ebb58f8b5dd0b6277e726d90f6c4c78111639239a805"
            ),
            "aggregate_sha256": (
                "867c633da6e6283da801e84167b194f77bfbf4762487fb7419a852dd795db9cf"
            ),
            "deterministic_summary_sha256": (
                "4af07a2883189a01d04843fce6f8ad77f6af34d39d798a281cfc6e705bc07880"
            ),
            "candidate_targets": 346_800,
            "sole_mapping_status": "outside_representational_precision",
            "constant_signed_residual_nanos": -93_000,
            "frozen_allowed_residual_nanos": 2_001,
            "same_lineage_retry_authorized": False,
            "sealed_artifact_reuse_authorized": False,
            "result_reinterpretation_authorized": False,
        },
        "EXP-0010 predecessor",
    )
    _exact_object(
        registration.get("registration_state"),
        {
            "public_commit": "cf37a1df5f55a22473aa1a5d52aec181ed0141c0",
            "public_tree": "65dbe28d650d688647d6a69a2c720951fab55ea4",
            "internal_commit_before_registration": (
                "a58479320f708d57167cfa35ffc6882a6242c192"
            ),
            "internal_tree_before_registration": (
                "46e6039705932b9f03fe421903184041a23826d5"
            ),
            "allowed_design_evidence": (
                "public_source_tests_standards_accepted_records_and_non_"
                "reconstructive_EXP_0009_aggregate_only"
            ),
            "excluded_design_evidence": (
                "private_waveform_values_sealed_exports_reference_values_plots_"
                "paths_partial_outputs_detector_outputs_and_protected_outcomes"
            ),
            "private_artifact_reopened_after_exp0009": False,
            "new_provider_request_or_listing_after_exp0009": False,
            "protected_access": False,
        },
        "EXP-0010 registration state",
    )

    counterexample = legacy._object(
        registration.get("public_counterexample"), "public counterexample"
    )
    _require_exact_fields(
        counterexample,
        {
            "evidence_class",
            "machine_report",
            "machine_report_sha256",
            "human_report",
            "human_report_sha256",
            "base_fixture",
            "base_fixture_sha256",
            "mutation_is_header_only",
            "record_a",
            "record_b",
            "record_b_minus_record_a_expected_next_nanos",
            "precision_allowance_nanos",
            "inside_precision_allowance",
            "obspy_read_details",
            "obspy_headonly_trace_count",
            "obspy_full_decode_trace_count",
            "coalesced_trace_start_unix_nanos",
            "coalesced_trace_sample_count",
            "obspy_details_true_trace_count_diagnostic",
            "value_arrays_used_to_observe_topology",
            "locked_packages",
            "primary_sources",
        },
        "EXP-0010 public counterexample",
    )
    if (
        counterexample.get("evidence_class")
        != "registered_project_authored_synthetic_fault_injection"
        or counterexample.get("machine_report")
        != (
            "evidence/reports/2026-08-25-public-miniseed-record-coalescing-"
            "counterexample.json"
        )
        or counterexample.get("machine_report_sha256")
        != "0ee13a0a3cddfae0e75c468614b04135be098d2f6f57a758dcf63a1c45bb83ae"
        or counterexample.get("human_report")
        != (
            "evidence/reports/2026-08-25-public-miniseed-record-coalescing-"
            "counterexample.md"
        )
        or counterexample.get("human_report_sha256")
        != "9617892ac4700bb21a32d438c4e3069ff5f8873b5d790d6f5fcbadc82754cacf"
        or counterexample.get("base_fixture")
        != (
            "tests/fixtures/miniseed-differential/v1/records/"
            "v2-int32-little-corrected.mseed"
        )
        or counterexample.get("base_fixture_sha256")
        != "79a1d6f7d6ce26e682f135009f6a48663923c0c232bd35f65057cf188a1621b9"
        or counterexample.get("mutation_is_header_only") is not True
        or counterexample.get("record_b_minus_record_a_expected_next_nanos") != 93_000
        or counterexample.get("precision_allowance_nanos") != 101_001
        or counterexample.get("inside_precision_allowance") is not True
        or counterexample.get("obspy_read_details") is not False
        or counterexample.get("obspy_headonly_trace_count") != 1
        or counterexample.get("obspy_full_decode_trace_count") != 1
        or counterexample.get("coalesced_trace_start_unix_nanos")
        != 1_786_669_323_400_000_000
        or counterexample.get("coalesced_trace_sample_count") != 12
        or counterexample.get("obspy_details_true_trace_count_diagnostic") != 2
        or counterexample.get("value_arrays_used_to_observe_topology") is not False
        or counterexample.get("locked_packages")
        != {
            "python": "3.14",
            "obspy": "1.5.0",
            "numpy": "2.5.2",
            "scipy": "1.18.0",
        }
        or counterexample.get("primary_sources")
        != [
            (
                "https://docs.fdsn.org/projects/miniseed3/en/latest/"
                "appendix.html#blockette-1001-data-extension"
            ),
            "https://github.com/obspy/obspy/blob/1.5.0/obspy/io/mseed/core.py",
            "https://github.com/EarthScope/libmseed",
        ]
    ):
        raise StageTwoError("EXP-0010 public counterexample changed")
    _exact_object(
        counterexample.get("record_a"),
        {
            "sha256": (
                "446dccf6d4808e9459b863971508a511313d28c047d50c8c78c0cba5871d7c8f"
            ),
            "decoded_start_unix_nanos": 1_786_669_323_400_000_000,
            "sample_count": 6,
            "sample_rate_hz": 100,
            "blockette_count": 1,
            "timing_precision_basis": "mini_seed2_fixed_header",
            "timing_quantum_nanos": 100_000,
            "fixed_time_correction_units": 0,
            "blockette_1001_present": False,
        },
        "EXP-0010 public record A",
    )
    _exact_object(
        counterexample.get("record_b"),
        {
            "sha256": (
                "79b07ea78e6c48f290b15053e552c878b500cb0c71a342ee56318f8563a3cb15"
            ),
            "decoded_start_unix_nanos": 1_786_669_323_460_093_000,
            "sample_count": 6,
            "sample_rate_hz": 100,
            "blockette_count": 2,
            "timing_precision_basis": "mini_seed2_blockette1001",
            "timing_quantum_nanos": 1_000,
            "fixed_time_correction_units": 0,
            "blockette_1001_present": True,
            "blockette_1001_microsecond_offset": 93,
        },
        "EXP-0010 public record B",
    )

    _exact_object(
        registration.get("evidence_class"),
        {
            "scientific_execution": legacy.EVIDENCE_CLASS,
            "pre_execution": "registered_synthetic_fault_injection_and_component_only",
            "captured_or_modeled_latency": False,
        },
        "EXP-0010 evidence class",
    )
    data = _exact_object(
        registration.get("data_and_splits"),
        {
            "corpus_identity": (
                "EXP_0008_exact_two_station_five_interval_development_corpus"
            ),
            "receipt_sha256": (
                "8322683c85aacc2711308d1e5b23e0e3cfa9ab43148f0264b0276bbdede89185"
            ),
            "receipt_binding_sha256": (
                "d69b3125b1edba179777bd8965f7b999922aff57024bf696fcc53390d6e03125"
            ),
            "run_configuration_sha256": (
                "6edd782110e7a11f3ea6b54f84838f897eb4cd6ce3f91bf61399824d886687cd"
            ),
            "object_count": 33,
            "waveform_object_count": 30,
            "stationxml_object_count": 2,
            "catalog_object_count": 1,
            "verified_object_bytes": 325_935_849,
            "station_count": 2,
            "interval_count": 5,
            "native_sample_rate_hz": 100,
            "target_sample_rate_hz": 50,
            "split_role": (
                "development_only_reused_after_observed_EXP_0008_and_EXP_0009_results"
            ),
            "protected_holdout": False,
            "new_object_listing_download_substitution_or_expansion_authorized": False,
            "local_reuse_requires_every_receipt_hash_size_and_placement_check": True,
            "frozen_edge_rule": legacy.EDGE_RULE,
        },
        "EXP-0010 data and splits",
    )
    for name in (
        "receipt_sha256",
        "receipt_binding_sha256",
        "run_configuration_sha256",
    ):
        legacy._sha256(data.get(name), f"EXP-0010 data {name}")

    _exact_object(
        registration.get("production_candidate"),
        {
            "scientific_chain_changed": False,
            "coverage_watermark_staging": "ADR-0041",
            "component_timing_basis": "ADR-0036",
            "response_correction": "ADR-0038",
            "station_local_integer_resampling": "ADR-0039",
            "native_sample_period_nanos": NATIVE_PERIOD_NANOS,
            "output_sample_period_nanos": OUTPUT_PERIOD_NANOS,
            "resampling_factor": RESAMPLING_FACTOR,
            "allowed_changes_before_execution": (
                "unreleased_private_export_identity_evidence_fields_and_offline_"
                "reference_only"
            ),
            "disallowed_changes": (
                "waveform_admission_component_assembly_response_correction_filter_"
                "resampling_orientation_validity_timestamp_semantics_corpus_"
                "interval_floor_edge_threshold_or_review_class"
            ),
        },
        "EXP-0010 production candidate",
    )
    _exact_object(
        registration.get("reference_alignment"),
        {
            "identity": ALIGNMENT_IDENTITY,
            "target_identity": (
                "interval_fdsn_window_output_index_then_unique_exported_raw_record_"
                "and_source_sample_owner"
            ),
            "reference_identity": (
                "interval_fdsn_independently_hashed_raw_record_and_source_sample_index"
            ),
            "output_to_native_index_factor": RESAMPLING_FACTOR,
            "owner_source_index_rule": (
                "source_first_index_plus_native_index_minus_window_first_index"
            ),
            "header_only_plan_before_amplitude_access": True,
            "record_sha256_recomputed_from_exact_bytes": True,
            "coalesced_trace_start_is_sample_identity": False,
            "independent_record_fields": [
                "record_length",
                "fdsn",
                "sample_rate",
                "sample_count",
                "corrected_start_time",
                "expected_next_time",
                "timing_precision_basis",
                "timing_quantum_nanos",
            ],
            "timestamp_validation": (
                "independent_record_sample_timestamp_must_reproduce_exported_owner_"
                "observation_and_ADR_0036_residual"
            ),
            "allowed_residual": (
                "selected_quantum_plus_owner_observed_quantum_plus_one_nanosecond"
            ),
            "strictly_less_than_half_native_period": True,
            "one_to_one_mapping_required_for_every_candidate": True,
            "full_decode_must_reproduce_header_only_topology": True,
            "whole_record_processing_reset": False,
            "waveform_interpolation": False,
            "fractional_grid_shift": False,
            "fitted_shift": False,
            "timestamp_relabeling": False,
            "outcome_selected_exclusion": False,
            "added_reference_signal_delay_nanos": 0,
            "physical_clock_truth_claim": False,
        },
        "EXP-0010 reference alignment",
    )
    _exact_object(
        registration.get("reference_segment_topology"),
        {
            "identity": SEGMENT_IDENTITY,
            "ordering": (
                "object_byte_order_then_exact_record_ordinal_with_non_decreasing_"
                "decoded_time_required"
            ),
            "continuous_boundary": (
                "same_fdsn_rate_and_supported_encoding_with_signed_next_start_"
                "residual_inside_both_timestamp_quanta_plus_one_nanosecond_and_"
                "below_half_period"
            ),
            "gap_overlap_duplicate_rate_or_malformed_behavior": (
                "typed_split_or_refusal_never_silent_bridge"
            ),
            "transport_record_boundary_resets_signal_state": False,
            "identity_to_processed_segment_index_table_hashed_before_amplitude_"
            "access": True,
            "amplitude_mutation_changes_plan_hash": False,
        },
        "EXP-0010 reference segment topology",
    )
    _exact_object(
        registration.get("independent_reference_processing"),
        {
            "remove_response_identity": "ObsPy-1.5.0-Trace.remove_response/evalresp",
            "output_unit_by_station": {"GSC": "ACC", "PASC": "VEL"},
            "water_level": None,
            "pre_filt_hz": [0.25, 0.4, 22.0, 25.0],
            "zero_mean": True,
            "taper": True,
            "taper_fraction": 0.05,
            "high_pass_order": 4,
            "high_pass_hz": 0.5,
            "low_pass_order": 4,
            "low_pass_hz": 20.0,
            "known_residual_delay_source": "production_declared_no_fit",
            "known_residual_fractional_delay_identity": (
                "zero-padded-rfft-phase-shift/1"
            ),
            "anti_alias_taps": 65,
            "anti_alias_window": "hamming",
            "anti_alias_cutoff_hz": 20.0,
            "causal_filter_application": True,
            "orientation_identity": "StationXML-azimuth-dip-direction-rows-only/1",
        },
        "EXP-0010 independent reference processing",
    )

    public_gate = legacy._object(
        registration.get("public_cross_language_gate"), "public cross-language gate"
    )
    _require_exact_fields(
        public_gate,
        {
            "must_pass_before_private_reaccess",
            "uses_actual_rust_exporter",
            "uses_actual_python_evaluator",
            "provider_data",
            "required_shape",
            "required_faults",
            "required_invariants",
            "required_public_gates",
        },
        "EXP-0010 public cross-language gate",
    )
    if (
        public_gate.get("must_pass_before_private_reaccess") is not True
        or public_gate.get("uses_actual_rust_exporter") is not True
        or public_gate.get("uses_actual_python_evaluator") is not True
        or public_gate.get("provider_data") is not False
        or public_gate.get("required_shape")
        != {
            "stations": 2,
            "minimum_intervals": 2,
            "components_per_station": 3,
            "different_station_and_interval_phases": True,
            "nonzero_warmup_valid_suffix": True,
            "boundary_overlap": True,
            "positive_93000_nanosecond_record_boundary": True,
        }
        or set(legacy._array(public_gate.get("required_faults"), "required faults"))
        != {
            "gap",
            "duplicate_or_overlap",
            "wrong_owner",
            "wrong_source_index",
            "wrong_record_hash",
            "wrong_rate",
            "malformed_record",
            "header_full_topology_mismatch",
            "atomic_no_clobber",
            "artifact_cap",
        }
        or set(
            legacy._array(public_gate.get("required_invariants"), "required invariants")
        )
        != {
            "exact_rust_json",
            "expected_record_sample_owners",
            "complete_python_aggregate_json",
            "header_only_and_full_decode_topology_equal",
            "packetization_invariance",
            "station_and_input_permutation_invariance",
            "amplitude_mutation_plan_invariance",
            "deterministic_hashes",
        }
        or set(
            legacy._array(
                public_gate.get("required_public_gates"), "required public gates"
            )
        )
        != {
            "focused_rust_exporter_tests",
            "focused_python_reference_tests",
            "ruff_format_and_check",
            "strict_mypy",
            "cargo_xtask_ci",
            "completion_status_expected_nonzero_until_software_complete",
        }
    ):
        raise StageTwoError("EXP-0010 public cross-language gate changed")

    _exact_object(
        registration.get("response_grid_limits"),
        {
            "fine_points": 20_001,
            "coarse_points": 5_001,
            "low_hz": legacy.FREQUENCY_LOW_HZ,
            "high_hz": legacy.FREQUENCY_HIGH_HZ,
            "maximum_magnitude_difference": legacy.ENGINE_MAX_MAGNITUDE_DIFFERENCE,
            "rms_magnitude_difference": legacy.ENGINE_RMS_MAGNITUDE_DIFFERENCE,
            "absolute_mean_group_delay_difference_seconds": (
                legacy.ENGINE_MEAN_DELAY_DIFFERENCE_SECONDS
            ),
            "group_delay_difference_spread_seconds": (
                legacy.ENGINE_DELAY_SPREAD_SECONDS
            ),
            "corrected_transfer_maximum_magnitude_error": (
                legacy.TRANSFER_MAX_MAGNITUDE_ERROR
            ),
            "corrected_transfer_rms_magnitude_error": (
                legacy.TRANSFER_RMS_MAGNITUDE_ERROR
            ),
            "corrected_transfer_absolute_mean_delay_error_seconds": (
                legacy.TRANSFER_MEAN_DELAY_ERROR_SECONDS
            ),
            "corrected_transfer_delay_spread_seconds": (
                legacy.TRANSFER_DELAY_SPREAD_SECONDS
            ),
        },
        "EXP-0010 response-grid limits",
    )
    _exact_object(
        registration.get("natural_record_limits"),
        {
            "all_candidate_targets_must_map_exactly_once": True,
            "candidate_samples_per_station": legacy.NATURAL_SAMPLE_FLOOR,
            "reference_rms_floor": legacy.REFERENCE_RMS_FLOOR,
            "normalized_rmse_maximum": legacy.NATURAL_NRMSE_MAX,
            "rms_ratio": list(legacy.NATURAL_RMS_RATIO),
            "absolute_peak_ratio": list(legacy.NATURAL_PEAK_RATIO),
            "zero_lag_pearson_minimum": legacy.NATURAL_CORRELATION_MIN,
            "cross_correlation_lags": [-2, -1, 0, 1, 2],
            "best_lag": 0,
            "finite_values_required": True,
            "canonical_station_metric_identity": ("three-component-vector-time-lag/1"),
            "unchanged_from_exp0009_except_reference_identity": True,
        },
        "EXP-0010 natural-record limits",
    )
    _exact_object(
        registration.get("review_plan"),
        {
            "quiet_noisy": (
                "unchanged_lowest_and_highest_five_percent_trimmed_vector_RMS_"
                "eligible_60_second_interval_per_station"
            ),
            "catalog_context": (
                "all_three_predeclared_EXP_0008_event_intervals_at_both_stations"
            ),
            "morphology": (
                "at_least_one_observed_impulsive_and_one_observed_emergent_"
                "example_or_insufficient_evidence"
            ),
            "instrument_classes": (
                "GSC_strong_motion_and_PASC_broadband_both_required"
            ),
            "continuity": "every_reset_plus_first_recovery",
            "catalog_supplies_phase_truth": False,
            "blind_to_candidate_name": True,
        },
        "EXP-0010 review plan",
    )
    _exact_object(
        registration.get("verdict_rules"),
        {
            "contract_or_atomicity_violation": (
                "invalid_attempt_or_engineering_failure_not_scientific_result"
            ),
            "missing_duplicate_ambiguous_owner_topology_or_timing_evidence": (
                "insufficient_evidence"
            ),
            "insufficient_sample_count_reference_energy_or_review_class": (
                "insufficient_evidence"
            ),
            "sufficient_mapping_with_any_numeric_threshold_miss": "fail",
            "gate_a_pass": (
                "all_public_invariants_response_grids_record_sample_mappings_"
                "channel_and_canonical_metrics_and_required_physical_review_"
                "classes_pass"
            ),
            "detector_or_picker_selection_authorized_by_gate_a_alone": False,
        },
        "EXP-0010 verdict rules",
    )
    _exact_object(
        registration.get("resource_and_execution_boundary"),
        {
            "implementation_before_private_access": True,
            "public_implementation_and_cross_language_fixture_must_merge_before_"
            "binding": True,
            "exact_commit_tree_source_lock_package_schema_command_and_cap_binding_"
            "required": True,
            "fresh_verified_empty_no_clobber_parent_required": True,
            "production_export_invocations_per_bound_attempt": 1,
            "offline_evaluator_invocations_per_bound_attempt": 1,
            "partial_output_inspection": False,
            "network_access_during_scientific_execution": False,
            "maximum_total_private_artifact_bytes": legacy.MAX_OUTPUT_BYTES,
            "private_outputs_outside_every_git_worktree": True,
            "provider_payload_or_reconstructive_derivative_in_git": False,
            "old_exp0008_or_exp0009_artifact_reuse": False,
        },
        "EXP-0010 resource and execution boundary",
    )
    _exact_object(
        registration.get("continue_and_kill_rules"),
        {
            "continue_only_for": (
                "specific_implementation_serialization_or_orchestration_defect_"
                "without_changing_record_sample_identity_production_science_"
                "corpus_intervals_floors_edges_limits_review_evidence_or_claim_"
                "boundary"
            ),
            "additive_rebinding_required_after_code_change": True,
            "kill_on": [
                "value_or_outcome_selected_identity_topology_shift_or_exclusion",
                "interpolation_fractional_shift_timestamp_relabeling_or_hidden_"
                "residual",
                "per_transport_record_signal_reset",
                "changed_production_timing_DSP_floor_edge_threshold_interval_or_"
                "review_class",
                "new_or_substituted_provider_object",
                "protected_access",
                "EXP_0008_or_EXP_0009_sealed_artifact_reuse_or_reinterpretation",
                "future_sample_or_silent_gap_bridge",
                "unbounded_partial_or_overwritten_output",
                "private_payload_value_path_plot_or_reconstructive_derivative_in_git",
                "captured_latency_warning_time_warning_capability_or_operational_"
                "relabeling",
            ],
        },
        "EXP-0010 continue and kill rules",
    )
    _exact_false_claims(registration.get("claim_limits"), "EXP-0010 claim limits")


def validate_registration_correction(correction: JsonObject) -> None:
    """Require the narrow ADR-0049 correction alongside the original record."""
    _require_exact_fields(
        correction,
        {
            "schema_version",
            "experiment_id",
            "date_registered",
            "status",
            "durable_decision",
            "source_registration",
            "contradiction",
            "pre_access_state",
            "controlling_evidence",
            "execution_rule",
            "claim_limits",
        },
        "EXP-0010 registration correction",
    )
    if (
        correction.get("schema_version") != REGISTRATION_CORRECTION_SCHEMA
        or correction.get("experiment_id") != "EXP-0010"
        or correction.get("date_registered") != "2026-08-25"
        or correction.get("status")
        != "registered_before_implementation_completion_or_private_reaccess"
        or correction.get("durable_decision") != "ADR-0049"
    ):
        raise StageTwoError("EXP-0010 registration correction identity changed")
    _exact_object(
        correction.get("source_registration"),
        {
            "schema_version": REGISTRATION_SCHEMA,
            "sha256": (
                "696d15cdc04d4210573bfd783e6eff3d6c61153b2c77694b15de837ccef4b260"
            ),
            "immutable": True,
        },
        "EXP-0010 corrected source registration",
    )
    _exact_object(
        correction.get("contradiction"),
        {
            "field_paths": [
                "response_grid_limits.fine_points",
                "response_grid_limits.coarse_points",
            ],
            "original_values": {"fine_points": 20_001, "coarse_points": 5_001},
            "effective_values": {
                "fine_points": legacy.FINE_POINTS,
                "coarse_points": legacy.COARSE_POINTS,
            },
            "reason": (
                "restore_the_explicitly_unchanged_EXP_0008_and_EXP_0009_"
                "response_grid_cardinalities"
            ),
            "thresholds_changed": False,
            "production_science_changed": False,
            "corpus_or_slice_changed": False,
            "reference_identity_changed": False,
        },
        "EXP-0010 corrected contradiction",
    )
    _exact_object(
        correction.get("pre_access_state"),
        {
            "public_implementation_complete": False,
            "public_cross_language_gate_completed": False,
            "private_exp0010_artifact_access": False,
            "old_exp0008_or_exp0009_artifact_reuse": False,
            "provider_listing_request_download_or_substitution": False,
            "protected_access": False,
            "allowed_evidence": (
                "committed_public_source_frozen_EXP_0008_criteria_EXP_0009_"
                "registration_and_EXP_0010_registration_only"
            ),
        },
        "EXP-0010 corrected pre-access state",
    )
    _exact_object(
        correction.get("controlling_evidence"),
        {
            "exp0008_criteria_sha256": (
                "3bf06360566b723ab6a5c6c57451b25338c02c68b4c7887cdac7ad7708908a59"
            ),
            "exp0009_registration_sha256": (
                "34bea8e8bb074b8976b7a5fab36095ed7dd2f489c108db1b77ea29cb12670f2b"
            ),
            "public_commit": "cf37a1df5f55a22473aa1a5d52aec181ed0141c0",
            "public_tree": "65dbe28d650d688647d6a69a2c720951fab55ea4",
            "rust_fine_points": legacy.FINE_POINTS,
            "rust_coarse_points": legacy.COARSE_POINTS,
            "python_fine_points": legacy.FINE_POINTS,
            "python_coarse_points": legacy.COARSE_POINTS,
        },
        "EXP-0010 corrected controlling evidence",
    )
    _exact_object(
        correction.get("execution_rule"),
        {
            "original_registration_and_correction_both_required": True,
            "exact_hash_binding_required": True,
            "unlisted_field_change_authorized": False,
            "private_access_before_public_merge_and_binding": False,
            "same_exp0010_identity_retained": True,
        },
        "EXP-0010 corrected execution rule",
    )
    _exact_object(
        correction.get("claim_limits"),
        {
            "scientific_result": False,
            "detector_threshold_tuning": False,
            "detector_or_picker_selection": False,
            "protected_comparison": False,
            "captured_or_modeled_latency": False,
            "warning_time": False,
            "warning_capability": False,
            "operational_qualification": False,
            "official_alert_equivalence": False,
        },
        "EXP-0010 corrected claim limits",
    )


def _sha256_bytes(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def _canonical_json(value: object) -> bytes:
    return json.dumps(
        value, sort_keys=True, separators=(",", ":"), allow_nan=False
    ).encode()


def _domain_hash(domain: bytes, value: object) -> str:
    return _sha256_bytes(domain + _canonical_json(value))


def _precision_quantum(value: object, label: str) -> int:
    basis = legacy._string(value, label)
    quantum = PRECISION_QUANTA.get(basis)
    if quantum is None:
        raise StageTwoError(f"{label} is unsupported by EXP-0010")
    return quantum


def _expected_alignment(residual: int, allowed: int) -> str:
    if residual == 0:
        return "exact"
    if abs(residual) > allowed:
        return "rejected_outside_representational_precision"
    if abs(residual) * 2 >= NATIVE_PERIOD_NANOS:
        return "rejected_ambiguous_sample_index"
    return "within_representational_precision"


def _u16_be(data: bytes, offset: int, label: str) -> int:
    end = offset + 2
    if offset < 0 or end > len(data):
        raise StageTwoError(f"{label} is truncated")
    return int.from_bytes(data[offset:end], "big")


def _record_layout(data: bytes, offset: int) -> tuple[int, str, int, int, int]:
    """Return exact miniSEED-2 record layout and timing precision."""
    if offset < 0 or offset + 48 > len(data):
        raise StageTwoError("miniSEED record header is truncated")
    header = data[offset : offset + 48]
    if not header[:6].isdigit() or header[6:7] not in {b"D", b"R", b"Q", b"M"}:
        raise StageTwoError(
            "EXP-0010 reference accepts exact miniSEED 2 data records only"
        )
    blockette_count = header[39]
    data_offset = _u16_be(data, offset + 44, "miniSEED data offset")
    next_offset = _u16_be(data, offset + 46, "miniSEED first blockette offset")
    if blockette_count == 0 or blockette_count > 64:
        raise StageTwoError("miniSEED blockette count is outside the reference bound")
    if not 48 <= next_offset < data_offset:
        raise StageTwoError("miniSEED first blockette offset is invalid")
    record_length: int | None = None
    encoding_code: int | None = None
    byte_order_code: int | None = None
    has_blockette_1001 = False
    visited: set[int] = set()
    for index in range(blockette_count):
        if next_offset in visited:
            raise StageTwoError("miniSEED blockette chain is cyclic")
        visited.add(next_offset)
        blockette = offset + next_offset
        blockette_type = _u16_be(data, blockette, "miniSEED blockette type")
        following = _u16_be(data, blockette + 2, "miniSEED blockette link")
        if blockette_type == 1000:
            if blockette + 8 > len(data) or blockette + 8 > offset + data_offset:
                raise StageTwoError("miniSEED Blockette 1000 is truncated")
            if record_length is not None:
                raise StageTwoError("miniSEED Blockette 1000 repeats")
            power = data[blockette + 6]
            encoding_code = data[blockette + 4]
            byte_order_code = data[blockette + 5]
            if power < 8 or power > 20:
                raise StageTwoError("miniSEED record-length exponent is unsupported")
            record_length = 1 << power
        elif blockette_type == 1001:
            if blockette + 8 > len(data) or blockette + 8 > offset + data_offset:
                raise StageTwoError("miniSEED Blockette 1001 is truncated")
            if has_blockette_1001:
                raise StageTwoError("miniSEED Blockette 1001 repeats")
            has_blockette_1001 = True
        last = index + 1 == blockette_count
        if last:
            if following != 0:
                raise StageTwoError("final miniSEED blockette has a nonzero link")
        elif following <= next_offset or not 48 <= following < data_offset:
            raise StageTwoError("miniSEED blockette chain is backward or truncated")
        next_offset = following
    if record_length is None:
        raise StageTwoError("miniSEED record omits Blockette 1000")
    if record_length != EXACT_CORPUS_RECORD_BYTES:
        raise StageTwoError("EXP-0010 exact stream class requires 512-byte records")
    if data_offset >= record_length:
        raise StageTwoError("miniSEED data offset is outside its record")
    if encoding_code not in SUPPORTED_ENCODING_CODES or byte_order_code not in {0, 1}:
        raise StageTwoError("miniSEED encoding or byte order is unsupported")
    if offset + record_length > len(data):
        raise StageTwoError("miniSEED record body is truncated")
    basis = (
        "mini_seed2_blockette1001" if has_blockette_1001 else "mini_seed2_fixed_header"
    )
    return (
        record_length,
        basis,
        PRECISION_QUANTA[basis],
        encoding_code,
        byte_order_code,
    )


def _trace_fdsn(trace: Any) -> str:
    fields = str(trace.id).split(".")
    if len(fields) != 4:
        raise StageTwoError("independent miniSEED trace identity is malformed")
    location = fields[2] if fields[2] else "--"
    return ".".join((fields[0], fields[1], location, fields[3]))


def _decode_record_header(
    record: bytes,
    expected_fdsn: str,
    basis: str,
    quantum: int,
    *,
    headonly: bool,
) -> tuple[Any, int, int, tuple[str, ...]]:
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        stream = read(BytesIO(record), format="MSEED", headonly=headonly, details=True)
    if len(stream) != 1:
        raise StageTwoError("one exact miniSEED record did not decode to one trace")
    trace = stream[0]
    if _trace_fdsn(trace) != expected_fdsn:
        raise StageTwoError("independent record FDSN disagrees with registration")
    if float(trace.stats.sampling_rate) != 100.0:
        raise StageTwoError("independent record is not exactly 100 Hz")
    count = int(trace.stats.npts)
    if count <= 0:
        raise StageTwoError("independent record has no samples")
    start = int(trace.stats.starttime.ns)
    if quantum != PRECISION_QUANTA.get(basis):
        raise StageTwoError("independent record timing quantum is inconsistent")
    return trace, start, count, tuple(str(item.message) for item in caught)


def _read_bounded_bytes(path: Path, label: str) -> bytes:
    size = path.stat().st_size
    if size <= 0 or size > MAX_OBJECT_BYTES:
        raise StageTwoError(f"{label} size is outside the EXP-0010 bound")
    value = path.read_bytes()
    if len(value) != size:
        raise StageTwoError(f"{label} changed while being read")
    return value


def _build_record_topology(
    data: bytes,
    *,
    interval_id: str,
    fdsn: str,
    object_identity: str,
    selection_start_nanos: int,
    selection_end_nanos: int,
) -> RecordTopology:
    if selection_end_nanos <= selection_start_nanos:
        raise StageTwoError("reference record selection interval is empty")
    preliminary: list[JsonObject] = []
    observed_warnings: list[str] = []
    offset = 0
    ordinal = 0
    while offset < len(data):
        if ordinal >= MAX_RECORDS_PER_OBJECT:
            raise StageTwoError("reference object exceeds the record-count bound")
        record_length, basis, quantum, encoding_code, byte_order_code = _record_layout(
            data, offset
        )
        raw = data[offset : offset + record_length]
        _, start, count, record_warnings = _decode_record_header(
            raw, fdsn, basis, quantum, headonly=True
        )
        end = start + count * NATIVE_PERIOD_NANOS
        if start < selection_end_nanos and end > selection_start_nanos:
            preliminary.append(
                {
                    "ordinal": ordinal,
                    "raw_offset": offset,
                    "record_length": record_length,
                    "record_sha256": _sha256_bytes(raw),
                    "start_nanos": start,
                    "sample_count": count,
                    "timing_precision_basis": basis,
                    "timing_quantum_nanos": quantum,
                    "encoding_code": encoding_code,
                    "byte_order_code": byte_order_code,
                }
            )
            observed_warnings.extend(record_warnings)
        offset += record_length
        ordinal += 1
    if offset != len(data):
        raise StageTwoError("reference object has trailing partial bytes")
    if not preliminary:
        raise StageTwoError(f"reference object has no selected records for {fdsn}")
    record_hash_counts = Counter(
        legacy._string(record["record_sha256"], "record hash") for record in preliminary
    )
    if any(count > 1 for count in record_hash_counts.values()):
        raise StageTwoError("reference object repeats a raw-record identity")

    groups: list[list[JsonObject]] = []
    current: list[JsonObject] = []
    previous: JsonObject | None = None
    for record in preliminary:
        if previous is not None:
            previous_start = legacy._integer(
                previous["start_nanos"], "previous record start"
            )
            current_start = legacy._integer(record["start_nanos"], "record start")
            if current_start < previous_start:
                raise StageTwoError(
                    "miniSEED records are not in non-decreasing time order"
                )
            previous_end = legacy._integer(previous["start_nanos"], "record start") + (
                legacy._integer(previous["sample_count"], "record count")
                * NATIVE_PERIOD_NANOS
            )
            residual = (
                legacy._integer(record["start_nanos"], "record start") - previous_end
            )
            allowed = (
                legacy._integer(previous["timing_quantum_nanos"], "record quantum")
                + legacy._integer(record["timing_quantum_nanos"], "record quantum")
                + 1
            )
            continuous = (
                abs(residual) <= allowed
                and abs(residual) * 2 < NATIVE_PERIOD_NANOS
                and previous["encoding_code"] == record["encoding_code"]
                and previous["byte_order_code"] == record["byte_order_code"]
            )
            if not continuous:
                groups.append(current)
                current = []
        current.append(record)
        previous = record
    if current:
        groups.append(current)

    records: list[ReferenceRecord] = []
    segments: list[ReferenceSegment] = []
    for group in groups:
        segment_payload = [
            [
                record["record_sha256"],
                record["start_nanos"],
                record["sample_count"],
                record["timing_precision_basis"],
                record["timing_quantum_nanos"],
                record["encoding_code"],
                record["byte_order_code"],
            ]
            for record in group
        ]
        segment_id = _domain_hash(
            SEGMENT_HASH_DOMAIN,
            [interval_id, fdsn, object_identity, segment_payload],
        )
        segment_offset = 0
        segment_records: list[str] = []
        for record in group:
            record_sha256 = legacy._string(record["record_sha256"], "record hash")
            count = legacy._integer(record["sample_count"], "record count")
            records.append(
                ReferenceRecord(
                    interval_id=interval_id,
                    fdsn=fdsn,
                    object_identity=object_identity,
                    ordinal=legacy._integer(record["ordinal"], "record ordinal"),
                    raw_offset=legacy._integer(record["raw_offset"], "record offset"),
                    record_length=legacy._integer(
                        record["record_length"], "record length"
                    ),
                    record_sha256=record_sha256,
                    start_nanos=legacy._integer(record["start_nanos"], "record start"),
                    sample_count=count,
                    sample_period_nanos=NATIVE_PERIOD_NANOS,
                    timing_precision_basis=legacy._string(
                        record["timing_precision_basis"], "record timing basis"
                    ),
                    timing_quantum_nanos=legacy._integer(
                        record["timing_quantum_nanos"], "record timing quantum"
                    ),
                    encoding_code=legacy._integer(
                        record["encoding_code"], "record encoding"
                    ),
                    byte_order_code=legacy._integer(
                        record["byte_order_code"], "record byte order"
                    ),
                    segment_id=segment_id,
                    segment_sample_offset=segment_offset,
                )
            )
            segment_records.append(record_sha256)
            segment_offset += count
        first = records[-len(group)]
        segments.append(
            ReferenceSegment(
                segment_id=segment_id,
                interval_id=interval_id,
                fdsn=fdsn,
                object_identity=object_identity,
                record_sha256=tuple(segment_records),
                start_nanos=first.start_nanos,
                sample_count=segment_offset,
            )
        )
    return RecordTopology(
        records=tuple(records),
        segments=tuple(segments),
        warnings=tuple(observed_warnings),
    )


def _record_target(
    frame: JsonObject,
    channel: JsonObject,
    station_id: str,
    interval_id: str,
    output_index: int,
    *,
    required_native_sample_count: int,
) -> RecordTarget:
    fdsn = legacy._string(channel.get("fdsn"), "record target FDSN")
    window_index = legacy._integer(frame.get("window_index"), "frame window index")
    timing = legacy._object(
        channel.get("semantic_alignment_timing"), "record timing evidence"
    )
    _require_exact_fields(
        timing,
        {
            "schema_version",
            "alignment_identity",
            "output_to_native_index_factor",
            "native_sample_count",
            "input_timing_basis",
            "input_slice_timing",
        },
        "record timing evidence",
    )
    if (
        timing.get("schema_version") != TIMING_SCHEMA
        or timing.get("alignment_identity") != ALIGNMENT_IDENTITY
        or timing.get("output_to_native_index_factor") != RESAMPLING_FACTOR
        or timing.get("native_sample_count") != required_native_sample_count
    ):
        raise StageTwoError(f"record timing identity changed for {fdsn}")
    basis = legacy._object(timing.get("input_timing_basis"), "input timing basis")
    _require_exact_fields(
        basis,
        {
            "reference_capture_record_id",
            "window_index",
            "window_start_utc",
            "window_end_exclusive_utc",
            "sample_rate_hz",
            "sample_period_nanos",
            "phase_nanos",
            "timing_precision_basis",
            "timing_quantum_nanos",
            "selection_identity",
        },
        "input timing basis",
    )
    selected_start = legacy._utc_nanos(
        basis.get("window_start_utc"), "selected window start"
    )
    selected_end = legacy._utc_nanos(
        basis.get("window_end_exclusive_utc"), "selected window end"
    )
    selected_quantum = legacy._integer(
        basis.get("timing_quantum_nanos"), "selected timing quantum"
    )
    selected_phase = legacy._integer(basis.get("phase_nanos"), "selected phase")
    _lower_hex(
        basis.get("reference_capture_record_id"),
        64,
        "reference capture record ID",
    )
    if (
        basis.get("window_index") != window_index
        or basis.get("sample_rate_hz") != 100
        or basis.get("sample_period_nanos") != NATIVE_PERIOD_NANOS
        or selected_end - selected_start
        != required_native_sample_count * NATIVE_PERIOD_NANOS
        or selected_start != window_index * WINDOW_NANOS + selected_phase
        or not 0 <= selected_phase < NATIVE_PERIOD_NANOS
        or selected_quantum
        != _precision_quantum(
            basis.get("timing_precision_basis"), "selected timing precision"
        )
        or basis.get("selection_identity")
        != (
            "per_channel_first_record_modal_rate_then_finest_precision_then_"
            "earliest_window_start_then_capture_id_v1"
        )
    ):
        raise StageTwoError(f"record input timing basis changed for {fdsn}")
    output_start = legacy._utc_nanos(
        channel.get("output_start_utc"), "record output start"
    )
    if output_start != selected_start:
        raise StageTwoError(f"record output and selected starts disagree for {fdsn}")
    native_index = output_index * RESAMPLING_FACTOR
    if not 0 <= native_index < required_native_sample_count:
        raise StageTwoError(f"record native index is outside its frame for {fdsn}")
    production_timestamp = output_start + output_index * OUTPUT_PERIOD_NANOS

    owners: list[tuple[JsonObject, int, int, int, str, int]] = []
    for value in legacy._array(timing.get("input_slice_timing"), "slice timing"):
        observation = legacy._object(value, "slice timing observation")
        _require_exact_fields(
            observation,
            {
                "capture_record_id",
                "source_first_index",
                "window_first_index",
                "count",
                "observed_window_start_utc",
                "observed_phase_nanos",
                "timing_precision_basis",
                "timing_quantum_nanos",
                "residual_nanos",
                "allowed_residual_nanos",
                "alignment",
            },
            "slice timing observation",
        )
        first = legacy._integer(
            observation.get("window_first_index"), "slice window first index"
        )
        count = legacy._integer(observation.get("count"), "slice count")
        source_first = legacy._integer(
            observation.get("source_first_index"), "slice source first index"
        )
        if (
            first < 0
            or count <= 0
            or source_first < 0
            or first + count > required_native_sample_count
        ):
            raise StageTwoError(f"slice timing range is invalid for {fdsn}")
        observed_start = legacy._utc_nanos(
            observation.get("observed_window_start_utc"), "observed window start"
        )
        observed_phase = legacy._integer(
            observation.get("observed_phase_nanos"), "observed phase"
        )
        observed_basis = legacy._string(
            observation.get("timing_precision_basis"), "observed timing basis"
        )
        observed_quantum = legacy._integer(
            observation.get("timing_quantum_nanos"), "observed timing quantum"
        )
        _lower_hex(observation.get("capture_record_id"), 64, "capture record ID")
        allowed = selected_quantum + observed_quantum + 1
        residual = observed_start - selected_start
        if (
            not 0 <= observed_phase < NATIVE_PERIOD_NANOS
            or observed_phase != observed_start % NATIVE_PERIOD_NANOS
            or observed_start != window_index * WINDOW_NANOS + observed_phase
            or observed_quantum != PRECISION_QUANTA.get(observed_basis)
            or observation.get("allowed_residual_nanos") != allowed
            or observation.get("residual_nanos") != residual
            or observation.get("alignment") != _expected_alignment(residual, allowed)
        ):
            raise StageTwoError(f"slice timing arithmetic disagrees for {fdsn}")
        if first <= native_index < first + count:
            source_index = source_first + native_index - first
            expected_record_start = (
                observed_start + (first - source_first) * NATIVE_PERIOD_NANOS
            )
            owners.append(
                (
                    observation,
                    allowed,
                    source_index,
                    expected_record_start,
                    observed_basis,
                    observed_quantum,
                )
            )

    if len(owners) != 1:
        return RecordTarget(
            station_id,
            interval_id,
            fdsn,
            window_index,
            output_index,
            native_index,
            production_timestamp,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            "missing_source_owner" if not owners else "duplicate_source_owner",
        )
    owner, allowed, source_index, record_start, observed_basis, observed_quantum = (
        owners[0]
    )
    alignment = legacy._string(owner.get("alignment"), "owner timing alignment")
    precondition = None
    if alignment not in {"exact", "within_representational_precision"}:
        precondition = f"source_timing_{alignment}"
    owner_residual = legacy._integer(owner.get("residual_nanos"), "owner residual")
    return RecordTarget(
        station_id=station_id,
        interval_id=interval_id,
        fdsn=fdsn,
        window_index=window_index,
        output_index=output_index,
        native_index=native_index,
        production_timestamp=production_timestamp,
        capture_record_id=legacy._string(owner.get("capture_record_id"), "owner ID"),
        source_sample_index=source_index,
        expected_record_start_nanos=record_start,
        expected_record_precision_basis=observed_basis,
        expected_record_quantum_nanos=observed_quantum,
        expected_reference_timestamp=(
            record_start + source_index * NATIVE_PERIOD_NANOS
        ),
        signed_owner_residual_nanos=owner_residual,
        allowed_residual_nanos=allowed,
        precondition_failure=precondition,
    )


def _alignment_result(
    target: RecordTarget,
    *,
    status: str,
    record: ReferenceRecord | None = None,
    reference_timestamp: int | None = None,
    signed_residual_nanos: int | None = None,
) -> RecordAlignmentEntry:
    segment_index = None
    if record is not None and target.source_sample_index is not None:
        segment_index = record.segment_sample_offset + target.source_sample_index
    return RecordAlignmentEntry(
        station_id=target.station_id,
        interval_id=target.interval_id,
        fdsn=target.fdsn,
        window_index=target.window_index,
        output_index=target.output_index,
        native_index=target.native_index,
        production_timestamp=target.production_timestamp,
        status=status,
        capture_record_id=target.capture_record_id,
        source_sample_index=target.source_sample_index,
        reference_segment_id=record.segment_id if record is not None else None,
        reference_segment_index=segment_index,
        reference_timestamp=reference_timestamp,
        signed_residual_nanos=signed_residual_nanos,
        allowed_residual_nanos=target.allowed_residual_nanos,
    )


def build_record_alignment_plan(
    targets: list[RecordTarget], records: list[ReferenceRecord]
) -> tuple[list[RecordAlignmentEntry], JsonObject]:
    """Build a deterministic record/sample plan without waveform amplitudes."""
    ordered_targets = sorted(
        targets,
        key=lambda value: (
            value.interval_id,
            value.fdsn,
            value.window_index,
            value.output_index,
            value.production_timestamp,
        ),
    )
    lookup: dict[tuple[str, str, str], list[ReferenceRecord]] = {}
    for record in records:
        lookup.setdefault(
            (record.interval_id, record.fdsn, record.record_sha256), []
        ).append(record)
    entries: list[RecordAlignmentEntry] = []
    for target in ordered_targets:
        if target.precondition_failure is not None:
            entries.append(
                _alignment_result(target, status=target.precondition_failure)
            )
            continue
        if target.capture_record_id is None or target.source_sample_index is None:
            entries.append(_alignment_result(target, status="missing_source_owner"))
            continue
        candidates = lookup.get(
            (target.interval_id, target.fdsn, target.capture_record_id), []
        )
        if not candidates:
            entries.append(_alignment_result(target, status="missing_reference_record"))
            continue
        if len(candidates) != 1:
            entries.append(
                _alignment_result(target, status="duplicate_reference_record")
            )
            continue
        record = candidates[0]
        if not 0 <= target.source_sample_index < record.sample_count:
            entries.append(
                _alignment_result(target, status="source_sample_index_out_of_range")
            )
            continue
        if (
            record.start_nanos != target.expected_record_start_nanos
            or record.timing_precision_basis != target.expected_record_precision_basis
            or record.timing_quantum_nanos != target.expected_record_quantum_nanos
        ):
            entries.append(_alignment_result(target, status="record_header_mismatch"))
            continue
        reference_timestamp = (
            record.start_nanos + target.source_sample_index * record.sample_period_nanos
        )
        residual = reference_timestamp - target.production_timestamp
        allowed = target.allowed_residual_nanos
        if (
            reference_timestamp != target.expected_reference_timestamp
            or residual != target.signed_owner_residual_nanos
        ):
            status = "owner_timestamp_mismatch"
        elif allowed is None:
            status = "missing_residual_allowance"
        elif abs(residual) * 2 >= NATIVE_PERIOD_NANOS:
            status = "half_period_ambiguous"
        elif abs(residual) > allowed:
            status = "outside_representational_precision"
        else:
            status = "mapped"
        entries.append(
            _alignment_result(
                target,
                status=status,
                record=record,
                reference_timestamp=reference_timestamp,
                signed_residual_nanos=residual,
            )
        )

    uses = Counter(
        (
            entry.interval_id,
            entry.fdsn,
            entry.capture_record_id,
            entry.source_sample_index,
        )
        for entry in entries
        if entry.status == "mapped"
    )
    duplicates = {identity for identity, count in uses.items() if count > 1}
    if duplicates:
        entries = [
            replace(entry, status="duplicate_reference_reuse")
            if (
                entry.interval_id,
                entry.fdsn,
                entry.capture_record_id,
                entry.source_sample_index,
            )
            in duplicates
            else entry
            for entry in entries
        ]
    rows = [asdict(entry) for entry in entries]
    counts = Counter(entry.status for entry in entries)
    residuals = [
        entry.signed_residual_nanos
        for entry in entries
        if entry.signed_residual_nanos is not None
    ]
    allowances = [
        entry.allowed_residual_nanos
        for entry in entries
        if entry.allowed_residual_nanos is not None
    ]
    by_interval: JsonObject = {}
    for interval_id in sorted({entry.interval_id for entry in entries}):
        interval_counts = Counter(
            entry.status for entry in entries if entry.interval_id == interval_id
        )
        by_interval[interval_id] = {
            "candidate_targets": sum(interval_counts.values()),
            "status_counts": dict(sorted(interval_counts.items())),
        }
    report: JsonObject = {
        "alignment_identity": ALIGNMENT_IDENTITY,
        "segment_identity": SEGMENT_IDENTITY,
        "plan_sha256": _domain_hash(PLAN_HASH_DOMAIN, rows),
        "mapping_rows_sha256": _domain_hash(MAPPING_ROWS_HASH_DOMAIN, rows),
        "candidate_targets": len(entries),
        "status_counts": dict(sorted(counts.items())),
        "counts_by_interval": by_interval,
        "all_targets_mapped_once": counts.get("mapped", 0) == len(entries),
        "minimum_signed_residual_nanos": min(residuals) if residuals else None,
        "maximum_signed_residual_nanos": max(residuals) if residuals else None,
        "maximum_absolute_residual_nanos": (
            max(abs(value) for value in residuals) if residuals else None
        ),
        "minimum_allowed_residual_nanos": min(allowances) if allowances else None,
        "maximum_allowed_residual_nanos": max(allowances) if allowances else None,
        "native_index_step": RESAMPLING_FACTOR,
        "waveform_amplitudes_used_to_build_plan": False,
        "coalesced_trace_start_used_as_sample_identity": False,
        "per_transport_record_signal_reset": False,
        "waveform_interpolation_used": False,
        "fractional_grid_shift_used": False,
        "fitted_shift_used": False,
        "timestamp_relabeling_used": False,
        "outcome_selected_exclusion_used": False,
        "added_reference_signal_delay_nanos": 0,
    }
    return entries, report


def _valid_output_indices(channel: JsonObject, output_count: int) -> range:
    if output_count < 0:
        raise StageTwoError("production channel output count is negative")
    validity = legacy._object(channel.get("validity"), "channel validity")
    valid_from_value = validity.get("valid_from_output_sample_index")
    valid_from = (
        output_count
        if valid_from_value is None
        else legacy._integer(valid_from_value, "channel valid-from index")
    )
    if not 0 <= valid_from <= output_count:
        raise StageTwoError("channel valid-from index is outside its values")
    return range(valid_from, output_count)


def _group_targets_by_frame(
    targets: list[RecordTarget],
) -> dict[tuple[str, str, int], list[RecordTarget]]:
    result: dict[tuple[str, str, int], list[RecordTarget]] = {}
    for target in targets:
        result.setdefault(
            (target.interval_id, target.fdsn, target.window_index), []
        ).append(target)
    for values in result.values():
        values.sort(key=lambda value: value.output_index)
    return result


def record_targets(
    production_export: JsonObject,
    configuration: JsonObject,
    production: dict[str, legacy.ProductionStation],
) -> dict[str, list[RecordTarget]]:
    """Extract every frozen candidate before a reference amplitude is decoded."""
    station_by_stream: dict[str, str] = {}
    for station_value in legacy._array(configuration.get("stations"), "stations"):
        station = legacy._object(station_value, "station")
        station_id = legacy._string(station.get("station_id"), "station ID")
        if station_id not in production:
            raise StageTwoError(f"production data omit station {station_id}")
        for stream_value in legacy._array(station.get("streams"), "streams"):
            stream = legacy._object(stream_value, "configured stream")
            fdsn = legacy._string(stream.get("fdsn"), "stream FDSN")
            if fdsn in station_by_stream:
                raise StageTwoError(f"configured stream repeats {fdsn}")
            station_by_stream[fdsn] = station_id
    targets: dict[str, list[RecordTarget]] = {fdsn: [] for fdsn in station_by_stream}
    for interval_value in legacy._array(
        production_export.get("intervals"), "intervals"
    ):
        interval = legacy._object(interval_value, "production interval")
        interval_id = legacy._string(interval.get("interval_id"), "interval ID")
        for frame_value in legacy._array(interval.get("frames"), "frames"):
            frame = legacy._object(frame_value, "production frame")
            for channel_value in legacy._array(frame.get("channels"), "frame channels"):
                channel = legacy._object(channel_value, "production channel")
                fdsn = legacy._string(channel.get("fdsn"), "production FDSN")
                target_station_id = station_by_stream.get(fdsn)
                if target_station_id is None:
                    raise StageTwoError(f"record target has unregistered stream {fdsn}")
                values_value = channel.get("values")
                if values_value is None:
                    continue
                values = legacy._array(values_value, "production channel values")
                start = legacy._utc_nanos(
                    channel.get("output_start_utc"), "production channel start"
                )
                candidate_timestamps = set(production[target_station_id].timestamps)
                for output_index in _valid_output_indices(channel, len(values)):
                    timestamp = start + output_index * OUTPUT_PERIOD_NANOS
                    if timestamp not in candidate_timestamps:
                        continue
                    targets[fdsn].append(
                        _record_target(
                            frame,
                            channel,
                            target_station_id,
                            interval_id,
                            output_index,
                            required_native_sample_count=100,
                        )
                    )
    for fdsn, values in targets.items():
        station_id = station_by_stream[fdsn]
        values.sort(key=lambda value: value.production_timestamp)
        observed = [value.production_timestamp for value in values]
        expected = production[station_id].timestamps
        if observed != expected or len(set(observed)) != len(observed):
            raise StageTwoError(
                f"record target set disagrees with candidate timestamps for {fdsn}"
            )
        for group in _group_targets_by_frame(values).values():
            for left, right in pairwise(group):
                if (
                    right.output_index != left.output_index + 1
                    or right.native_index != left.native_index + RESAMPLING_FACTOR
                    or right.production_timestamp
                    != left.production_timestamp + OUTPUT_PERIOD_NANOS
                ):
                    raise StageTwoError("record target indices are not consecutive")
    return targets


def _mapping_evidence(entries: list[RecordAlignmentEntry]) -> JsonObject:
    station_id = entries[0].station_id if entries else None
    fdsn = entries[0].fdsn if entries else None
    if entries and any(
        entry.station_id != station_id or entry.fdsn != fdsn for entry in entries
    ):
        raise StageTwoError("record mapping evidence mixes stream identities")
    interval_ids = sorted({entry.interval_id for entry in entries})
    record_ids = sorted(
        {
            entry.capture_record_id
            for entry in entries
            if entry.capture_record_id is not None
        }
    )
    segment_ids = sorted(
        {
            entry.reference_segment_id
            for entry in entries
            if entry.reference_segment_id is not None
        }
    )
    statuses = sorted({entry.status for entry in entries})
    interval_index = {value: index for index, value in enumerate(interval_ids)}
    record_index = {value: index for index, value in enumerate(record_ids)}
    segment_index = {value: index for index, value in enumerate(segment_ids)}
    status_index = {value: index for index, value in enumerate(statuses)}
    rows = [
        [
            interval_index[entry.interval_id],
            entry.window_index,
            entry.output_index,
            entry.native_index,
            entry.production_timestamp,
            (
                record_index[entry.capture_record_id]
                if entry.capture_record_id is not None
                else None
            ),
            entry.source_sample_index,
            (
                segment_index[entry.reference_segment_id]
                if entry.reference_segment_id is not None
                else None
            ),
            entry.reference_segment_index,
            entry.reference_timestamp,
            entry.signed_residual_nanos,
            entry.allowed_residual_nanos,
            status_index[entry.status],
        ]
        for entry in entries
    ]
    rows_canonical_json = json.dumps(rows, separators=(",", ":"), allow_nan=False)
    return {
        "schema_version": "eew.exp0010.record-sample-mapping-evidence/1",
        "station_id": station_id,
        "fdsn": fdsn,
        "row_fields": [
            "interval_id_dictionary_index",
            "window_index",
            "output_index",
            "native_index",
            "production_timestamp",
            "raw_record_sha256_dictionary_index",
            "source_sample_index",
            "reference_segment_id_dictionary_index",
            "reference_segment_index",
            "reference_timestamp",
            "signed_residual_nanos",
            "allowed_residual_nanos",
            "status_dictionary_index",
        ],
        "interval_id_dictionary": interval_ids,
        "raw_record_sha256_dictionary": record_ids,
        "reference_segment_id_dictionary": segment_ids,
        "status_dictionary": statuses,
        "row_count": len(rows),
        "row_encoding": "canonical-json-array-string/1",
        "rows_sha256": _domain_hash(MAPPING_ROWS_HASH_DOMAIN, rows),
        "rows_canonical_json": rows_canonical_json,
    }


def _topology_evidence(bindings: list[_RecordObjectBinding]) -> JsonObject:
    records = [record for binding in bindings for record in binding.topology.records]
    segments = [
        segment for binding in bindings for segment in binding.topology.segments
    ]
    rows: JsonObject = {
        "records": [asdict(record) for record in records],
        "segments": [asdict(segment) for segment in segments],
    }
    return {
        "segment_identity": SEGMENT_IDENTITY,
        "topology_sha256": _domain_hash(SEGMENT_HASH_DOMAIN, rows),
        "object_count": len(bindings),
        "record_count": len(records),
        "segment_count": len(segments),
        "transport_record_boundaries": len(records) - len(bindings),
        "header_warning_count": sum(
            len(binding.topology.warnings) for binding in bindings
        ),
        "signal_state_resets_at_transport_boundaries": 0,
        "header_only_and_full_decode_topology_equal": None,
    }


def _decoded_segments(
    binding: _RecordObjectBinding,
    inventory: Any,
    output_unit: str,
    residual_delay_seconds: float,
    reference_processor: ReferenceProcessor | None = None,
) -> tuple[dict[str, FloatArray], list[str]]:
    if reference_processor is None:
        reference_processor = legacy._process_reference_trace
    data = _read_bounded_bytes(binding.waveform_path, "reference waveform object")
    if _sha256_bytes(data) != binding.object_identity:
        raise StageTwoError("reference object changed after topology planning")
    decoded: dict[str, tuple[Any, FloatArray]] = {}
    observed_warnings: list[str] = []
    for record in binding.topology.records:
        raw = data[record.raw_offset : record.raw_offset + record.record_length]
        if _sha256_bytes(raw) != record.record_sha256:
            raise StageTwoError("full decode record hash changed after planning")
        layout = _record_layout(data, record.raw_offset)
        if layout != (
            record.record_length,
            record.timing_precision_basis,
            record.timing_quantum_nanos,
            record.encoding_code,
            record.byte_order_code,
        ):
            raise StageTwoError("full decode record layout changed after planning")
        trace, start, count, warnings_for_record = _decode_record_header(
            raw,
            record.fdsn,
            record.timing_precision_basis,
            record.timing_quantum_nanos,
            headonly=False,
        )
        observed_warnings.extend(warnings_for_record)
        if start != record.start_nanos or count != record.sample_count:
            raise StageTwoError("full decode record header changed after planning")
        values = np.asarray(trace.data, dtype=np.float64)
        if values.size != count or values.ndim != 1 or not np.isfinite(values).all():
            raise StageTwoError("full decode record amplitudes are invalid")
        if record.record_sha256 in decoded:
            raise StageTwoError("full decode repeats a raw-record identity")
        decoded[record.record_sha256] = (trace, values)

    processed: dict[str, FloatArray] = {}
    for segment in binding.topology.segments:
        segment_records = [
            record
            for record in binding.topology.records
            if record.segment_id == segment.segment_id
        ]
        if (
            tuple(record.record_sha256 for record in segment_records)
            != segment.record_sha256
            or sum(record.sample_count for record in segment_records)
            != segment.sample_count
            or not segment_records
        ):
            raise StageTwoError("full decode segment topology changed after planning")
        first_trace = decoded[segment_records[0].record_sha256][0].copy()
        first_trace.data = np.concatenate(
            [decoded[record.record_sha256][1] for record in segment_records]
        )
        first_trace.stats.starttime = UTCDateTime(ns=segment.start_nanos)
        if (
            int(first_trace.stats.starttime.ns) != segment.start_nanos
            or int(first_trace.stats.npts) != segment.sample_count
        ):
            raise StageTwoError("full decode segment shape changed after planning")
        values, processing_warnings = reference_processor(
            first_trace,
            inventory,
            output_unit,
            residual_delay_seconds,
        )
        if values.size != segment.sample_count:
            raise StageTwoError("processed record segment count changed")
        if segment.segment_id in processed:
            raise StageTwoError("processed record segment identity repeats")
        processed[segment.segment_id] = values
        observed_warnings.extend(processing_warnings)
    return processed, observed_warnings


def record_reference_streams(
    production_export: JsonObject,
    configuration: JsonObject,
    receipt: JsonObject,
    object_root: Path,
    production: dict[str, legacy.ProductionStation],
    reference_processor: ReferenceProcessor | None = None,
) -> tuple[dict[str, legacy.ReferenceStream], JsonObject]:
    """Plan exact owners globally, then decode and process uninterrupted segments."""
    targets_by_fdsn = record_targets(production_export, configuration, production)
    receipt_objects = legacy._receipt_objects(receipt)
    verified: set[str] = set()
    designs: dict[str, JsonObject] = {}
    for value in legacy._array(
        production_export.get("stream_designs"), "stream designs"
    ):
        design = legacy._object(value, "stream design")
        fdsn = legacy._string(design.get("fdsn"), "design FDSN")
        if fdsn in designs:
            raise StageTwoError(f"production stream design repeats {fdsn}")
        designs[fdsn] = design
    intervals: dict[str, JsonObject] = {}
    for value in legacy._array(production_export.get("intervals"), "intervals"):
        interval = legacy._object(value, "interval")
        interval_id = legacy._string(interval.get("interval_id"), "interval ID")
        if interval_id in intervals:
            raise StageTwoError(f"production interval repeats {interval_id}")
        intervals[interval_id] = interval

    plans: list[_RecordStreamPlan] = []
    alignment_by_station: JsonObject = {}
    output_units = {"GSC": "ACC", "PASC": "VEL"}
    for station_value in legacy._array(configuration.get("stations"), "stations"):
        station = legacy._object(station_value, "station")
        station_id = legacy._string(station.get("station_id"), "station ID")
        output_unit = output_units.get(station_id)
        if output_unit is None:
            raise StageTwoError(f"EXP-0010 has no output unit for {station_id}")
        stationxml_path = legacy._verified_object_path(
            object_root,
            receipt_objects,
            legacy._string(station.get("stationxml_key"), "StationXML key"),
            legacy._string(station.get("stationxml_sha256"), "StationXML hash"),
            verified,
        )
        inventory = read_inventory(str(stationxml_path), format="STATIONXML")
        station_alignment: JsonObject = {}
        for stream_value in legacy._array(station.get("streams"), "streams"):
            configured_stream = legacy._object(stream_value, "configured stream")
            fdsn = legacy._string(configured_stream.get("fdsn"), "stream FDSN")
            configured_design = designs.get(fdsn)
            if configured_design is None:
                raise StageTwoError(f"production design is absent for {fdsn}")
            correction, _ = legacy._full_response_design(configured_design)
            residual_delay = legacy._number(
                correction.get("known_residual_delay_seconds"),
                "known residual delay",
            )
            bindings: list[_RecordObjectBinding] = []
            records: list[ReferenceRecord] = []
            direction: tuple[float, float, float] | None = None
            for object_value in legacy._array(
                configured_stream.get("objects"), "waveform objects"
            ):
                object_binding = legacy._object(object_value, "waveform object")
                interval_id = legacy._string(
                    object_binding.get("interval_id"), "interval ID"
                )
                production_interval = intervals.get(interval_id)
                if production_interval is None:
                    raise StageTwoError(
                        f"production export omits interval {interval_id}"
                    )
                stage_one = legacy._object(
                    production_interval.get("stage_one_summary"),
                    "interval Stage-1 summary",
                )
                summaries: dict[str, JsonObject] = {}
                for item in legacy._array(
                    stage_one.get("object_inputs"), "object inputs"
                ):
                    summary = legacy._object(item, "object input")
                    object_key = legacy._string(summary.get("object_key"), "object key")
                    if object_key in summaries:
                        raise StageTwoError(
                            f"production object summary repeats {object_key}"
                        )
                    summaries[object_key] = summary
                key = legacy._string(object_binding.get("key"), "waveform object key")
                object_summary = summaries.get(key)
                if object_summary is None:
                    raise StageTwoError(f"production summary omits object {key}")
                object_identity = legacy._string(
                    object_binding.get("content_sha256"), "waveform hash"
                )
                waveform_path = legacy._verified_object_path(
                    object_root,
                    receipt_objects,
                    key,
                    object_identity,
                    verified,
                )
                selected_start = legacy._utc_nanos(
                    object_summary.get("earliest_selected_record_start_utc"),
                    "selected record start",
                )
                selected_end = legacy._utc_nanos(
                    object_summary.get(
                        "latest_selected_complete_record_availability_utc"
                    ),
                    "selected record end",
                )
                data = _read_bounded_bytes(waveform_path, "reference waveform object")
                if _sha256_bytes(data) != object_identity:
                    raise StageTwoError("verified waveform object hash changed")
                topology = _build_record_topology(
                    data,
                    interval_id=interval_id,
                    fdsn=fdsn,
                    object_identity=object_identity,
                    selection_start_nanos=selected_start,
                    selection_end_nanos=selected_end,
                )
                binding = _RecordObjectBinding(
                    waveform_path,
                    fdsn,
                    interval_id,
                    object_identity,
                    topology,
                )
                bindings.append(binding)
                records.extend(topology.records)
                interval_start = legacy._utc_nanos(
                    stage_one.get("start_utc"), "interval observation time"
                )
                observed_direction = legacy._direction_row(
                    inventory, fdsn, interval_start
                )
                if direction is not None and direction != observed_direction:
                    raise StageTwoError(f"StationXML direction changes for {fdsn}")
                direction = observed_direction
            if direction is None or not records:
                raise StageTwoError(f"reference stream {fdsn} is incomplete")
            stream_record_counts = Counter(
                (record.interval_id, record.fdsn, record.record_sha256)
                for record in records
            )
            if any(count > 1 for count in stream_record_counts.values()):
                raise StageTwoError(
                    f"reference stream {fdsn} repeats a raw-record identity"
                )
            stream_targets = targets_by_fdsn.get(fdsn)
            if stream_targets is None:
                raise StageTwoError(f"target plan is absent for {fdsn}")
            entries, report = build_record_alignment_plan(stream_targets, records)
            report["mapping_evidence"] = _mapping_evidence(entries)
            report["record_topology"] = _topology_evidence(bindings)
            plans.append(
                _RecordStreamPlan(
                    station_id=station_id,
                    fdsn=fdsn,
                    inventory=inventory,
                    output_unit=output_unit,
                    residual_delay_seconds=residual_delay,
                    direction_zne=direction,
                    bindings=bindings,
                    entries=entries,
                    report=report,
                )
            )
            station_alignment[fdsn] = report
        alignment_by_station[station_id] = station_alignment

    # This is the only decoded-amplitude boundary. Every raw-record owner,
    # topology row, segment index, and plan hash above already exists.
    reference: dict[str, legacy.ReferenceStream] = {}
    for plan in plans:
        processed: dict[str, FloatArray] = {}
        observed_warnings: list[str] = []
        for binding in plan.bindings:
            segment_values, binding_warnings = _decoded_segments(
                binding,
                plan.inventory,
                plan.output_unit,
                plan.residual_delay_seconds,
                reference_processor,
            )
            overlap = processed.keys() & segment_values.keys()
            if overlap:
                raise StageTwoError("processed segment identity repeats across objects")
            processed.update(segment_values)
            observed_warnings.extend(binding_warnings)
        topology_report = legacy._object(
            plan.report.get("record_topology"), "record topology report"
        )
        topology_report["header_only_and_full_decode_topology_equal"] = True
        mapped: dict[int, float] = {}
        for entry in plan.entries:
            if entry.status != "mapped":
                continue
            if (
                entry.reference_segment_id is None
                or entry.reference_segment_index is None
            ):
                raise StageTwoError("mapped record entry is incomplete")
            segment = processed.get(entry.reference_segment_id)
            if segment is None:
                raise StageTwoError("mapped record segment was not decoded")
            value = float(segment[entry.reference_segment_index])
            if not math.isfinite(value) or entry.production_timestamp in mapped:
                raise StageTwoError("mapped record reference value is invalid")
            mapped[entry.production_timestamp] = value
        reference[plan.fdsn] = legacy.ReferenceStream(
            values=mapped,
            direction_zne=plan.direction_zne,
            warnings=observed_warnings,
        )

    aggregate_counts: Counter[str] = Counter()
    all_mapped = True
    total_records = 0
    total_segments = 0
    total_boundaries = 0
    topology_equal = True
    for station_value in alignment_by_station.values():
        station = legacy._object(station_value, "station alignment")
        for stream_value in station.values():
            stream = legacy._object(stream_value, "stream alignment")
            aggregate_counts.update(
                {
                    name: legacy._integer(count, "alignment status count")
                    for name, count in legacy._object(
                        stream.get("status_counts"), "alignment status counts"
                    ).items()
                }
            )
            all_mapped = all_mapped and stream.get("all_targets_mapped_once") is True
            stream_topology = legacy._object(
                stream.get("record_topology"), "stream record topology"
            )
            total_records += legacy._integer(
                stream_topology.get("record_count"), "records"
            )
            total_segments += legacy._integer(
                stream_topology.get("segment_count"), "segments"
            )
            total_boundaries += legacy._integer(
                stream_topology.get("transport_record_boundaries"),
                "record boundaries",
            )
            topology_equal = (
                topology_equal
                and stream_topology.get("header_only_and_full_decode_topology_equal")
                is True
            )
    return reference, {
        "alignment_identity": ALIGNMENT_IDENTITY,
        "segment_identity": SEGMENT_IDENTITY,
        "stations": alignment_by_station,
        "aggregate_status_counts": dict(sorted(aggregate_counts.items())),
        "all_targets_mapped_once": all_mapped,
        "record_count": total_records,
        "segment_count": total_segments,
        "transport_record_boundaries": total_boundaries,
        "signal_state_resets_at_transport_boundaries": 0,
        "header_only_and_full_decode_topology_equal": topology_equal,
        "waveform_amplitudes_used_to_build_plan": False,
        "coalesced_trace_start_used_as_sample_identity": False,
        "waveform_interpolation_used": False,
        "fractional_grid_shift_used": False,
        "fitted_shift_used": False,
        "timestamp_relabeling_used": False,
        "outcome_selected_exclusion_used": False,
        "added_reference_signal_delay_nanos": 0,
    }


def _read_json(path: Path, maximum: int, label: str) -> tuple[JsonObject, bytes]:
    size = path.stat().st_size
    if size <= 0 or size > maximum:
        raise StageTwoError(f"{label} size is outside its bound")
    encoded = path.read_bytes()
    if len(encoded) != size:
        raise StageTwoError(f"{label} changed while being read")

    def reject_constant(value: str) -> None:
        raise ValueError(f"non-finite JSON constant {value}")

    def unique_object(pairs: list[tuple[str, Any]]) -> JsonObject:
        result: JsonObject = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"duplicate JSON field {key}")
            result[key] = value
        return result

    try:
        value = json.loads(
            encoded.decode("utf-8"),
            object_pairs_hook=unique_object,
            parse_constant=reject_constant,
        )
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
        raise StageTwoError(f"{label} is not strict UTF-8 JSON") from error
    return legacy._object(value, label), encoded


def _fixture_path(root: Path, relative: object, label: str) -> Path:
    text = legacy._string(relative, label)
    candidate = (root / text).resolve()
    try:
        candidate.relative_to(root)
    except ValueError as error:
        raise StageTwoError(f"{label} escapes the fixture root") from error
    if not candidate.is_file():
        raise StageTwoError(f"{label} is not a file")
    return candidate


def _validate_public_manifest_objects(
    root: Path, manifest: JsonObject
) -> dict[str, str]:
    objects: dict[str, str] = {}
    for value in legacy._array(manifest.get("objects"), "fixture manifest objects"):
        item = legacy._object(value, "fixture manifest object")
        _require_exact_fields(
            item,
            {"relative_path", "bytes", "sha256", "record_sha256"},
            "fixture manifest object",
        )
        relative = legacy._string(item.get("relative_path"), "fixture object path")
        if relative in objects:
            raise StageTwoError("fixture manifest object path repeats")
        path = _fixture_path(root, relative, "fixture manifest object path")
        data = _read_bounded_bytes(path, "fixture manifest object")
        object_hash = _lower_hex(item.get("sha256"), 64, "fixture object hash")
        record_hashes = [
            _lower_hex(value, 64, "fixture record hash")
            for value in legacy._array(
                item.get("record_sha256"), "fixture record hashes"
            )
        ]
        if (
            item.get("bytes") != 2 * EXACT_CORPUS_RECORD_BYTES
            or len(data) != item.get("bytes")
            or _sha256_bytes(data) != object_hash
            or record_hashes
            != [
                _sha256_bytes(data[:EXACT_CORPUS_RECORD_BYTES]),
                _sha256_bytes(data[EXACT_CORPUS_RECORD_BYTES:]),
            ]
        ):
            raise StageTwoError("fixture manifest object evidence disagrees")
        objects[relative] = object_hash
    if len(objects) != 12:
        raise StageTwoError("fixture manifest does not contain twelve unique objects")
    return objects


def _public_fixture_targets(
    production: JsonObject,
) -> tuple[
    list[RecordTarget], list[_RecordObjectBinding], dict[tuple[str, str], list[float]]
]:
    targets: list[RecordTarget] = []
    bindings: list[_RecordObjectBinding] = []
    values: dict[tuple[str, str], list[float]] = {}
    fixture_root = Path(legacy._string(production.pop("_fixture_root"), "fixture root"))
    for interval_value in legacy._array(
        production.get("intervals"), "fixture intervals"
    ):
        interval = legacy._object(interval_value, "fixture interval")
        _require_exact_fields(interval, {"interval_id", "frames"}, "fixture interval")
        interval_id = legacy._string(interval.get("interval_id"), "fixture interval ID")
        for frame_value in legacy._array(interval.get("frames"), "fixture frames"):
            frame = legacy._object(frame_value, "fixture frame")
            _require_exact_fields(
                frame,
                {"station_id", "window_index", "channels"},
                "fixture frame",
            )
            station_id = legacy._string(frame.get("station_id"), "fixture station ID")
            for channel_value in legacy._array(
                frame.get("channels"), "fixture channels"
            ):
                channel = legacy._object(channel_value, "fixture channel")
                _require_exact_fields(
                    channel,
                    {
                        "fdsn",
                        "waveform_object_relative_path",
                        "waveform_object_sha256",
                        "selection_start_utc",
                        "selection_end_exclusive_utc",
                        "output_start_utc",
                        "validity",
                        "semantic_alignment_timing",
                        "values",
                    },
                    "fixture channel",
                )
                fdsn = legacy._string(channel.get("fdsn"), "fixture FDSN")
                path = _fixture_path(
                    fixture_root,
                    channel.get("waveform_object_relative_path"),
                    "fixture waveform object",
                )
                object_identity = _lower_hex(
                    channel.get("waveform_object_sha256"), 64, "fixture object hash"
                )
                data = _read_bounded_bytes(path, "fixture waveform object")
                if _sha256_bytes(data) != object_identity:
                    raise StageTwoError("fixture waveform object hash disagrees")
                topology = _build_record_topology(
                    data,
                    interval_id=interval_id,
                    fdsn=fdsn,
                    object_identity=object_identity,
                    selection_start_nanos=legacy._utc_nanos(
                        channel.get("selection_start_utc"), "fixture selection start"
                    ),
                    selection_end_nanos=legacy._utc_nanos(
                        channel.get("selection_end_exclusive_utc"),
                        "fixture selection end",
                    ),
                )
                bindings.append(
                    _RecordObjectBinding(
                        path, fdsn, interval_id, object_identity, topology
                    )
                )
                channel_values = [
                    legacy._number(value, "fixture production value")
                    for value in legacy._array(channel.get("values"), "fixture values")
                ]
                valid_from = legacy._integer(
                    legacy._object(channel.get("validity"), "fixture validity").get(
                        "valid_from_output_sample_index"
                    ),
                    "fixture valid-from index",
                )
                if not 0 < valid_from < len(channel_values):
                    raise StageTwoError(
                        "fixture warm-up suffix is not nonzero and bounded"
                    )
                value_key = (interval_id, fdsn)
                if value_key in values:
                    raise StageTwoError("fixture interval/stream values repeat")
                values[value_key] = channel_values
                for output_index in range(valid_from, len(channel_values)):
                    targets.append(
                        _record_target(
                            frame,
                            channel,
                            station_id,
                            interval_id,
                            output_index,
                            required_native_sample_count=12,
                        )
                    )
    return targets, bindings, values


def _decoded_values_for_bindings(
    bindings: list[_RecordObjectBinding],
) -> tuple[dict[tuple[str, str, str, int], float], JsonObject]:
    result: dict[tuple[str, str, str, int], float] = {}
    header_full_equal = True
    observed_warnings: list[str] = []
    segment_count = 0
    record_count = 0
    for binding in bindings:
        data = _read_bounded_bytes(binding.waveform_path, "fixture waveform object")
        segment_count += len(binding.topology.segments)
        record_count += len(binding.topology.records)
        for record in binding.topology.records:
            raw = data[record.raw_offset : record.raw_offset + record.record_length]
            trace, start, count, decode_warnings = _decode_record_header(
                raw,
                record.fdsn,
                record.timing_precision_basis,
                record.timing_quantum_nanos,
                headonly=False,
            )
            observed_warnings.extend(decode_warnings)
            if start != record.start_nanos or count != record.sample_count:
                header_full_equal = False
            decoded = np.asarray(trace.data, dtype=np.float64)
            if decoded.size != record.sample_count or not np.isfinite(decoded).all():
                raise StageTwoError("fixture full record decode is invalid")
            for source_index, value in enumerate(decoded):
                key = (
                    record.interval_id,
                    record.fdsn,
                    record.record_sha256,
                    source_index,
                )
                if key in result:
                    raise StageTwoError(
                        "fixture decoded record/sample identity repeats"
                    )
                result[key] = float(value)
    return result, {
        "record_count": record_count,
        "segment_count": segment_count,
        "transport_record_boundaries": record_count - len(bindings),
        "per_transport_record_signal_resets": 0,
        "header_only_and_full_decode_topology_equal": header_full_equal,
        "warning_count": len(observed_warnings),
    }


def evaluate_public_fixture(fixture_root: Path) -> JsonObject:
    """Evaluate the actual Rust-generated public EXP-0010 contract fixture."""
    root = fixture_root.resolve()
    if not root.is_dir():
        raise StageTwoError("EXP-0010 public fixture root is not a directory")
    manifest, manifest_bytes = _read_json(
        root / "manifest.json", MAX_PUBLIC_JSON_BYTES, "fixture manifest"
    )
    production, production_bytes = _read_json(
        root / "production.json", MAX_PUBLIC_JSON_BYTES, "fixture production"
    )
    expected, expected_bytes = _read_json(
        root / "expected.json", MAX_PUBLIC_JSON_BYTES, "fixture expected"
    )
    _require_exact_fields(
        manifest,
        {
            "schema_version",
            "generator_identity",
            "production_file",
            "production_sha256",
            "expected_file",
            "expected_sha256",
            "object_count",
            "objects",
            "provider_data",
        },
        "fixture manifest",
    )
    _require_exact_fields(
        production,
        {
            "schema_version",
            "generator_identity",
            "production_schema",
            "production_exporter_identity",
            "alignment_identity",
            "timing_schema",
            "evidence_class",
            "native_sample_rate_hz",
            "target_sample_rate_hz",
            "output_to_native_index_factor",
            "intervals",
            "claim_limits",
            "deterministic_summary_sha256",
        },
        "fixture production",
    )
    expected_shape_fields = {
        "station_count",
        "interval_count",
        "unique_stream_count",
        "frame_count",
        "channel_count",
        "candidate_target_count",
        "nonzero_warmup_channels",
        "left_boundary_overlap_objects",
        "right_boundary_overlap_objects",
        "representation_residual_nanos",
    }
    _require_exact_fields(
        expected,
        {"schema_version", "generator_identity", "targets"} | expected_shape_fields,
        "fixture expected",
    )
    if (
        manifest.get("schema_version") != PUBLIC_MANIFEST_SCHEMA
        or manifest.get("generator_identity") != PUBLIC_GENERATOR_IDENTITY
        or production.get("schema_version") != PUBLIC_FIXTURE_SCHEMA
        or production.get("generator_identity") != PUBLIC_GENERATOR_IDENTITY
        or production.get("production_schema") != PRODUCTION_SCHEMA
        or production.get("production_exporter_identity")
        != PRODUCTION_EXPORTER_IDENTITY
        or production.get("alignment_identity") != ALIGNMENT_IDENTITY
        or production.get("timing_schema") != TIMING_SCHEMA
        or expected.get("schema_version") != PUBLIC_EXPECTED_SCHEMA
        or expected.get("generator_identity") != PUBLIC_GENERATOR_IDENTITY
        or production.get("evidence_class")
        != "registered_project_authored_synthetic_fault_injection"
        or production.get("native_sample_rate_hz") != 100
        or production.get("target_sample_rate_hz") != 50
        or production.get("output_to_native_index_factor") != RESAMPLING_FACTOR
    ):
        raise StageTwoError("EXP-0010 public fixture identity changed")
    if (
        manifest.get("production_file") != "production.json"
        or manifest.get("expected_file") != "expected.json"
        or manifest.get("production_sha256") != _sha256_bytes(production_bytes)
        or manifest.get("expected_sha256") != _sha256_bytes(expected_bytes)
        or manifest.get("object_count") != 12
        or manifest.get("provider_data") is not False
    ):
        raise StageTwoError("EXP-0010 public fixture manifest disagrees")
    manifest_objects = _validate_public_manifest_objects(root, manifest)
    production_core = dict(production)
    production_summary = _lower_hex(
        production_core.pop("deterministic_summary_sha256"),
        64,
        "fixture production deterministic summary",
    )
    production_core_bytes = json.dumps(
        production_core, separators=(",", ":"), allow_nan=False
    ).encode()
    if _sha256_bytes(production_core_bytes) != production_summary:
        raise StageTwoError("fixture production deterministic summary disagrees")
    claims = legacy._object(production.get("claim_limits"), "fixture claim limits")
    if not claims or any(value is not False for value in claims.values()):
        raise StageTwoError("EXP-0010 public fixture enables a prohibited claim")

    production["_fixture_root"] = str(root)
    targets, bindings, production_values = _public_fixture_targets(production)
    bound_objects = {
        binding.waveform_path.relative_to(root).as_posix(): binding.object_identity
        for binding in bindings
    }
    if bound_objects != manifest_objects:
        raise StageTwoError("fixture production and manifest objects disagree")
    records = [record for binding in bindings for record in binding.topology.records]
    entries, alignment = build_record_alignment_plan(targets, records)
    decoded, topology = _decoded_values_for_bindings(bindings)
    actual_rows: list[JsonObject] = []
    value_mismatches = 0
    for entry in entries:
        if (
            entry.status != "mapped"
            or entry.capture_record_id is None
            or entry.source_sample_index is None
        ):
            continue
        key = (
            entry.interval_id,
            entry.fdsn,
            entry.capture_record_id,
            entry.source_sample_index,
        )
        reference_value = decoded.get(key)
        output_values = production_values[(entry.interval_id, entry.fdsn)]
        production_value = output_values[entry.output_index]
        if reference_value is None or reference_value != production_value:
            value_mismatches += 1
        actual_rows.append(
            {
                "interval_id": entry.interval_id,
                "station_id": entry.station_id,
                "fdsn": entry.fdsn,
                "output_index": entry.output_index,
                "native_index": entry.native_index,
                "capture_record_id": entry.capture_record_id,
                "source_sample_index": entry.source_sample_index,
                "production_timestamp": entry.production_timestamp,
                "reference_timestamp": entry.reference_timestamp,
                "signed_residual_nanos": entry.signed_residual_nanos,
                "value": reference_value,
            }
        )
    actual_rows.sort(
        key=lambda row: (
            str(row["interval_id"]),
            str(row["station_id"]),
            str(row["fdsn"]),
            int(row["output_index"]),
        )
    )
    expected_rows = legacy._array(expected.get("targets"), "fixture expected targets")
    expected_shape: JsonObject = {
        "station_count": 2,
        "interval_count": 2,
        "unique_stream_count": 6,
        "frame_count": 4,
        "channel_count": 12,
        "candidate_target_count": 60,
        "nonzero_warmup_channels": 12,
        "left_boundary_overlap_objects": 12,
        "right_boundary_overlap_objects": 12,
        "representation_residual_nanos": 93_000,
    }
    shape_pass = all(
        expected.get(name) == value for name, value in expected_shape.items()
    )
    rows_pass = actual_rows == expected_rows
    all_pass = (
        alignment.get("all_targets_mapped_once") is True
        and topology.get("header_only_and_full_decode_topology_equal") is True
        and topology.get("segment_count") == 12
        and topology.get("transport_record_boundaries") == 12
        and topology.get("per_transport_record_signal_resets") == 0
        and value_mismatches == 0
        and shape_pass
        and rows_pass
    )
    result: JsonObject = {
        "schema_version": PUBLIC_RESULT_SCHEMA,
        "evaluator_identity": PUBLIC_EVALUATOR_IDENTITY,
        "evidence_class": "registered_project_authored_synthetic_fault_injection",
        "qualification": (
            "public cross-language record/sample contract only; no scientific, "
            "detector, latency, warning, or operational result"
        ),
        "input_sha256": {
            "manifest": _sha256_bytes(manifest_bytes),
            "production": _sha256_bytes(production_bytes),
            "expected": _sha256_bytes(expected_bytes),
        },
        "alignment": alignment,
        "topology": topology,
        "expected_shape_pass": shape_pass,
        "expected_rows_pass": rows_pass,
        "value_mismatches": value_mismatches,
        "all_registered_public_invariants_pass": all_pass,
        "claim_limits": {
            "scientific_gate_result": False,
            "detector_or_picker_selection": False,
            "captured_or_modeled_latency": False,
            "warning_capability": False,
            "operational_qualification": False,
        },
    }
    result["deterministic_summary_sha256"] = _domain_hash(
        PUBLIC_FIXTURE_RESULT_HASH_DOMAIN, result
    )
    return result


def build_public_fixture_parser() -> argparse.ArgumentParser:
    """Build the no-clobber public cross-language fixture command line."""
    parser = argparse.ArgumentParser(
        description="Evaluate the Rust-generated public EXP-0010 contract fixture."
    )
    parser.add_argument("--fixture-root", required=True)
    parser.add_argument("--output", required=True)
    return parser


def public_fixture_main() -> int:
    """CLI entry point for the public cross-language gate."""
    args = build_public_fixture_parser().parse_args()
    try:
        root = Path(args.fixture_root)
        output = Path(args.output)
        if not root.is_absolute() or not output.is_absolute():
            raise StageTwoError("public fixture paths must be absolute")
        if output.exists():
            raise StageTwoError("public fixture result must be new and no-clobber")
        result = evaluate_public_fixture(root)
        encoded = json.dumps(result, indent=2, sort_keys=True, allow_nan=False).encode()
        encoded += b"\n"
        legacy._atomic_write_new(output, encoded)
    except (OSError, StageTwoError, ValueError) as error:
        print(f"EXP-0010 public fixture evaluation failed: {error}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "schema_version": result["schema_version"],
                "evaluator_identity": result["evaluator_identity"],
                "all_registered_public_invariants_pass": result[
                    "all_registered_public_invariants_pass"
                ],
                "deterministic_summary_sha256": result["deterministic_summary_sha256"],
                "warning_capability": False,
            },
            sort_keys=True,
        )
    )
    return 0


def _validate_lineage(
    production: JsonObject,
    configuration: JsonObject,
    configuration_sha256: str,
    receipt: JsonObject,
    receipt_sha256: str,
    evaluation: JsonObject,
    evaluation_sha256: str,
    registration: JsonObject,
) -> None:
    if (
        production.get("schema_version") != PRODUCTION_SCHEMA
        or production.get("exporter_identity") != PRODUCTION_EXPORTER_IDENTITY
    ):
        raise StageTwoError("EXP-0010 production export identity is unsupported")
    legacy_production = dict(production)
    legacy_production["schema_version"] = legacy.PRODUCTION_SCHEMA
    legacy_production["exporter_identity"] = legacy.PRODUCTION_EXPORTER_IDENTITY
    legacy._validate_lineage(
        legacy_production,
        configuration,
        configuration_sha256,
        receipt,
        receipt_sha256,
        evaluation,
        evaluation_sha256,
    )
    data = legacy._object(registration.get("data_and_splits"), "registration data")
    if (
        data.get("receipt_sha256") != receipt_sha256
        or data.get("run_configuration_sha256") != configuration_sha256
    ):
        raise StageTwoError("EXP-0010 registration input lineage disagrees")
    for interval_value in legacy._array(production.get("intervals"), "intervals"):
        interval = legacy._object(interval_value, "interval")
        for frame_value in legacy._array(interval.get("frames"), "frames"):
            frame = legacy._object(frame_value, "frame")
            for channel_value in legacy._array(frame.get("channels"), "channels"):
                channel = legacy._object(channel_value, "channel")
                timing = legacy._object(
                    channel.get("semantic_alignment_timing"),
                    "EXP-0010 channel timing evidence",
                )
                if timing.get("alignment_identity") != ALIGNMENT_IDENTITY:
                    raise StageTwoError(
                        "EXP-0010 channel omits record/sample timing identity"
                    )
    legacy._sha256(
        production.get("deterministic_summary_sha256"),
        "EXP-0010 production deterministic summary",
    )


def _scientific_verdict(
    response: JsonObject, natural: JsonObject, alignment: JsonObject
) -> str:
    if (
        alignment.get("all_targets_mapped_once") is not True
        or alignment.get("header_only_and_full_decode_topology_equal") is not True
    ):
        return "insufficient_evidence"
    return legacy._scientific_verdict(response, natural)


def run(args: argparse.Namespace) -> JsonObject:
    """Execute one exact-bound, fresh, offline EXP-0010 comparison."""
    object_root = legacy._absolute_argument_path(args.object_root, "object root")
    receipt_path = legacy._absolute_argument_path(args.receipt, "receipt")
    configuration_path = legacy._absolute_argument_path(
        args.configuration, "configuration"
    )
    evaluation_path = legacy._absolute_argument_path(
        args.stage_one_evaluation, "Stage-1 evaluation"
    )
    production_path = legacy._absolute_argument_path(
        args.production_export, "production export"
    )
    criteria_path = legacy._absolute_argument_path(args.criteria, "EXP-0008 criteria")
    registration_path = legacy._absolute_argument_path(
        args.registration, "EXP-0010 registration"
    )
    correction_path = legacy._absolute_argument_path(
        args.registration_correction, "EXP-0010 registration correction"
    )
    output_path = legacy._absolute_argument_path(args.output, "EXP-0010 output")
    diagnostic_directory = legacy._absolute_argument_path(
        args.diagnostic_directory, "EXP-0010 diagnostic directory"
    )
    for path, label in (
        (object_root, "object root"),
        (receipt_path, "receipt"),
        (evaluation_path, "Stage-1 evaluation"),
        (production_path, "production export"),
    ):
        legacy._require_private_path(path, label, existing=True)
    legacy._require_private_path(output_path, "EXP-0010 output", existing=False)
    legacy._require_private_path(
        diagnostic_directory, "EXP-0010 diagnostic directory", existing=False
    )
    if output_path.exists() or diagnostic_directory.exists():
        raise StageTwoError("EXP-0010 output targets must be new and no-clobber")

    configuration = legacy._read_bound_json(
        configuration_path, args.configuration_sha256, "configuration"
    )
    receipt = legacy._read_bound_json(receipt_path, args.receipt_sha256, "receipt")
    evaluation = legacy._read_bound_json(
        evaluation_path,
        args.stage_one_evaluation_sha256,
        "Stage-1 evaluation",
    )
    production_export = legacy._read_bound_json(
        production_path,
        args.production_export_sha256,
        "production export",
    )
    criteria = legacy._read_bound_json(
        criteria_path, args.criteria_sha256, "EXP-0008 criteria"
    )
    registration = legacy._read_bound_json(
        registration_path,
        args.registration_sha256,
        "EXP-0010 registration",
    )
    correction = legacy._read_bound_json(
        correction_path,
        args.registration_correction_sha256,
        "EXP-0010 registration correction",
    )
    legacy.validate_criteria(criteria)
    validate_registration(registration)
    validate_registration_correction(correction)
    _validate_lineage(
        production_export,
        configuration,
        args.configuration_sha256,
        receipt,
        args.receipt_sha256,
        evaluation,
        args.stage_one_evaluation_sha256,
        registration,
    )
    for design_value in legacy._array(
        production_export.get("stream_designs"), "stream designs"
    ):
        legacy._validate_stream_design(legacy._object(design_value, "stream design"))

    production = legacy.production_station_data(production_export, configuration)
    reference, alignment = record_reference_streams(
        production_export, configuration, receipt, object_root, production
    )
    response = legacy.response_comparisons(
        production_export, configuration, receipt, object_root
    )
    natural, canonical_reference = legacy.natural_comparisons(
        configuration,
        production,
        reference,
        missing_reason=MISSING_REASON,
        missing_count_field="missing_record_sample_mappings",
    )
    review = legacy.select_review_slices(criteria, configuration, production)
    plots = legacy.write_review_plots(
        diagnostic_directory,
        review,
        production,
        reference,
        canonical_reference,
        experiment_label="EXP-0010",
        evaluator_identity=EVALUATOR_IDENTITY,
        missing_reason=MISSING_REASON,
    )
    try:
        numerical_verdict = _scientific_verdict(response, natural, alignment)
        scientific_gate_c1 = (
            "fail_stage_two_numerical_threshold"
            if numerical_verdict == "fail"
            else "insufficient_evidence_stage_two_numerical_mapping_or_topology"
            if numerical_verdict == "insufficient_evidence"
            else "insufficient_evidence_pending_physical_review"
        )
        result: JsonObject = {
            "schema_version": RESULT_SCHEMA,
            "evaluator_identity": EVALUATOR_IDENTITY,
            "evidence_class": legacy.EVIDENCE_CLASS,
            "qualification": (
                "registered offline raw-record/source-sample response and natural-"
                "record comparison; no detector accuracy, latency, warning, "
                "protected, or operational qualification"
            ),
            "input_sha256": {
                "configuration": args.configuration_sha256,
                "receipt": args.receipt_sha256,
                "stage_one_evaluation": args.stage_one_evaluation_sha256,
                "production_export": args.production_export_sha256,
                "exp0008_criteria": args.criteria_sha256,
                "exp0010_registration": args.registration_sha256,
                "exp0010_registration_correction": (
                    args.registration_correction_sha256
                ),
            },
            "runtime": {
                **legacy._runtime_versions(),
                "platform": platform.platform(),
                "network_access_used": False,
            },
            "record_sample_alignment": alignment,
            "response_comparisons": response,
            "natural_record_comparisons": natural,
            "review_selection": review,
            "private_review_artifacts": plots,
            "stage_two_numerical_verdict": numerical_verdict,
            "physical_review_status": "pending",
            "scientific_gate_c1": scientific_gate_c1,
            "detector_or_picker_selection_authorized": False,
            "warning_capability": False,
            "claim_limits": {
                "detector_threshold_tuning": False,
                "detector_or_picker_selection": False,
                "protected_comparison": False,
                "captured_or_modeled_latency": False,
                "warning_time": False,
                "warning_capability": False,
                "operational_qualification": False,
                "official_alert_equivalence": False,
            },
        }
        encoded = legacy._encode_result_with_budget(
            result,
            production_path.stat().st_size,
            legacy._integer(
                plots.get("total_private_plot_bytes"), "private plot bytes"
            ),
            deterministic_hash_domain=RESULT_HASH_DOMAIN,
        )
        legacy._atomic_write_new(output_path, encoded)
    except BaseException:
        shutil.rmtree(diagnostic_directory, ignore_errors=True)
        raise
    return result


def build_parser() -> argparse.ArgumentParser:
    """Build the strict hash-bound EXP-0010 scientific command line."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--object-root", required=True)
    parser.add_argument("--receipt", required=True)
    parser.add_argument("--receipt-sha256", required=True)
    parser.add_argument("--configuration", required=True)
    parser.add_argument("--configuration-sha256", required=True)
    parser.add_argument("--stage-one-evaluation", required=True)
    parser.add_argument("--stage-one-evaluation-sha256", required=True)
    parser.add_argument("--production-export", required=True)
    parser.add_argument("--production-export-sha256", required=True)
    parser.add_argument("--criteria", required=True)
    parser.add_argument("--criteria-sha256", required=True)
    parser.add_argument("--registration", required=True)
    parser.add_argument("--registration-sha256", required=True)
    parser.add_argument("--registration-correction", required=True)
    parser.add_argument("--registration-correction-sha256", required=True)
    parser.add_argument("--diagnostic-directory", required=True)
    parser.add_argument("--output", required=True)
    return parser


def main() -> int:
    """CLI entry point for one frozen EXP-0010 scientific attempt."""
    try:
        result = run(build_parser().parse_args())
    except (OSError, StageTwoError, ValueError) as error:
        print(f"EXP-0010 comparison failed: {error}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "schema_version": result["schema_version"],
                "evaluator_identity": result["evaluator_identity"],
                "stage_two_numerical_verdict": result["stage_two_numerical_verdict"],
                "scientific_gate_c1": result["scientific_gate_c1"],
                "deterministic_summary_sha256": result["deterministic_summary_sha256"],
                "warning_capability": False,
            },
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
