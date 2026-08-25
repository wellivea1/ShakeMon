"""Frozen EXP-0009 semantic-sample Gate-A reference evaluator.

The alignment plan is built from identities, integer sample positions, exact
timestamps, and retained timing precision before processed amplitude arrays are
made available to it.  It never fits a lag, interpolates a value, or relabels a
timestamp.
"""

from __future__ import annotations

import argparse
import json
import math
import platform
import shutil
import sys
from collections import Counter
from dataclasses import asdict, dataclass, replace
from itertools import pairwise
from pathlib import Path
from typing import Any, Final

from obspy import (  # type: ignore[import-untyped]
    UTCDateTime,
    read,
    read_inventory,
)

from eew_reference import gate_a_stage_two as legacy

JsonObject = legacy.JsonObject
FloatArray = legacy.FloatArray
StageTwoError = legacy.StageTwoError

RESULT_SCHEMA: Final = "eew.gate-a-event-rich-stage-2-evaluation/8"
EVALUATOR_IDENTITY: Final = "eew-reference/exp0009-semantic-gate-a-stage-2/1"
PRODUCTION_SCHEMA: Final = "eew.gate-a-event-rich-stage-2-production/8"
PRODUCTION_EXPORTER_IDENTITY: Final = (
    "eew-core/exp0009-semantic-gate-a-stage-2-production-export/1"
)
REGISTRATION_SCHEMA: Final = (
    "eew.exp0009.metadata-derived-semantic-reference-registration/1"
)
ALIGNMENT_IDENTITY: Final = "metadata-derived-semantic-sample-projection/1"
TIMING_SCHEMA: Final = "eew.gate-a-semantic-alignment-timing/1"
MISSING_REASON: Final = "semantic_sample_mapping_unavailable"
PLAN_HASH_DOMAIN: Final = b"eew-exp0009-semantic-alignment-plan-v1\0"
RESULT_HASH_DOMAIN: Final = b"eew-gate-a-exp0009-semantic-evaluation-v1\0"
MAPPING_ROWS_HASH_DOMAIN: Final = b"eew-exp0009-semantic-mapping-rows-v1\0"
NATIVE_PERIOD_NANOS: Final = 10_000_000
OUTPUT_PERIOD_NANOS: Final = 20_000_000
WINDOW_NANOS: Final = 1_000_000_000
RESAMPLING_FACTOR: Final = 2
HALF_NATIVE_PERIOD_NANOS: Final = NATIVE_PERIOD_NANOS // 2

PRECISION_QUANTA: Final = {
    "mini_seed2_fixed_header": 100_000,
    "mini_seed2_blockette1001": 1_000,
    "mini_seed3_nanosecond": 1,
}


@dataclass(frozen=True)
class SemanticTarget:
    """One production target and its value-free timing admission evidence."""

    station_id: str
    interval_id: str
    fdsn: str
    window_index: int
    output_index: int
    native_index: int
    production_timestamp: int
    allowed_residual_nanos: int | None
    precondition_failure: str | None


@dataclass(frozen=True)
class ReferenceGridSegment:
    """Value-free independently decoded reference-grid metadata."""

    segment_id: str
    interval_id: str
    fdsn: str
    start_nanos: int
    sample_count: int
    sample_period_nanos: int = NATIVE_PERIOD_NANOS

    @property
    def phase_nanos(self) -> int:
        """Return this segment's encoded phase on its native grid."""
        return self.start_nanos % self.sample_period_nanos


@dataclass(frozen=True)
class SemanticAlignmentEntry:
    """One target's mapping result; contains no waveform amplitude."""

    station_id: str
    interval_id: str
    fdsn: str
    window_index: int
    output_index: int
    native_index: int
    production_timestamp: int
    status: str
    reference_segment_id: str | None
    reference_segment_index: int | None
    reference_timestamp: int | None
    signed_residual_nanos: int | None
    allowed_residual_nanos: int | None


@dataclass
class _ReferenceWork:
    metadata: ReferenceGridSegment
    trace: Any


@dataclass(frozen=True)
class _ReferenceObjectBinding:
    waveform_path: Path
    fdsn: str
    interval_id: str
    object_identity: str
    start_nanos: int
    end_nanos: int
    planned_segments: tuple[ReferenceGridSegment, ...]


@dataclass
class _ReferenceStreamPlan:
    station_id: str
    fdsn: str
    inventory: Any
    output_unit: str
    residual_delay_seconds: float
    direction_zne: tuple[float, float, float]
    bindings: list[_ReferenceObjectBinding]
    entries: list[SemanticAlignmentEntry]
    report: JsonObject


def _require_exact_fields(value: JsonObject, fields: set[str], label: str) -> None:
    legacy._require_exact_fields(value, fields, label)


def _exact_false_claims(value: object, label: str) -> JsonObject:
    claims = legacy._object(value, label)
    expected = {
        "detector_threshold_tuning",
        "detector_or_picker_selection",
        "protected_comparison",
        "captured_or_modeled_latency",
        "warning_time",
        "warning_capability",
        "operational_qualification",
    }
    _require_exact_fields(claims, expected, label)
    if any(legacy._boolean(claims[name], f"{label} {name}") for name in expected):
        raise StageTwoError(f"{label} enables a prohibited claim")
    return claims


def _lower_hex(value: object, length: int, label: str) -> str:
    text = legacy._string(value, label)
    if len(text) != length or any(
        character not in "0123456789abcdef" for character in text
    ):
        raise StageTwoError(f"{label} must be {length}-character lowercase hex")
    return text


def validate_registration(registration: JsonObject) -> None:
    """Reject a registration that changes the pre-access EXP-0009 boundary."""
    _require_exact_fields(
        registration,
        {
            "schema_version",
            "experiment_id",
            "date_registered",
            "status",
            "predecessor",
            "registration_state",
            "evidence_class",
            "data_and_splits",
            "production_candidate",
            "reference_alignment",
            "independent_reference_processing",
            "synthetic_pre_access_gate",
            "response_grid_limits",
            "natural_record_limits",
            "review_plan",
            "verdict_rules",
            "resource_and_execution_boundary",
            "continue_and_kill_rules",
            "claim_limits",
        },
        "EXP-0009 registration",
    )
    if (
        registration.get("schema_version") != REGISTRATION_SCHEMA
        or registration.get("experiment_id") != "EXP-0009"
        or registration.get("date_registered") != "2026-08-24"
        or registration.get("status")
        != "registered_before_implementation_or_private_reaccess"
    ):
        raise StageTwoError("EXP-0009 registration identity changed")

    predecessor = legacy._object(registration.get("predecessor"), "predecessor")
    _require_exact_fields(
        predecessor,
        {
            "experiment_id",
            "disposition",
            "stage_two_report_sha256",
            "stage_two_aggregate_sha256",
            "stage_two_deterministic_summary_sha256",
            "stage_one_evaluation_sha256",
            "exact_join_observation",
            "same_lineage_retry_authorized",
            "old_private_stage_two_artifact_reuse_authorized",
            "old_result_reinterpretation_authorized",
        },
        "EXP-0009 predecessor",
    )
    if (
        predecessor.get("experiment_id") != "EXP-0008"
        or predecessor.get("disposition")
        != "complete_insufficient_evidence_under_frozen_exact_join_criteria"
        or predecessor.get("exact_join_observation")
        != "zero_matches_for_every_channel_and_canonical_axis"
        or predecessor.get("same_lineage_retry_authorized") is not False
        or predecessor.get("old_private_stage_two_artifact_reuse_authorized")
        is not False
        or predecessor.get("old_result_reinterpretation_authorized") is not False
    ):
        raise StageTwoError("EXP-0008 predecessor boundary changed")
    for name in (
        "stage_two_report_sha256",
        "stage_two_aggregate_sha256",
        "stage_two_deterministic_summary_sha256",
        "stage_one_evaluation_sha256",
    ):
        legacy._sha256(predecessor.get(name), f"predecessor {name}")

    state = legacy._object(registration.get("registration_state"), "registration state")
    _require_exact_fields(
        state,
        {
            "public_code_commit",
            "public_tree",
            "internal_commit_before_registration",
            "allowed_design_observations",
            "excluded_design_observations",
            "private_waveform_or_stage_two_value_access_after_exp0008_result_before_registration",
            "new_provider_request_after_exp0008_result_before_registration",
            "protected_access",
        },
        "EXP-0009 registration state",
    )
    for name in (
        "public_code_commit",
        "public_tree",
        "internal_commit_before_registration",
    ):
        _lower_hex(state.get(name), 40, f"registration state {name}")
    if (
        state.get("allowed_design_observations")
        != (
            "committed_source_tests_ADRs_and_non_reconstructive_EXP_0008_"
            "aggregate_report_only"
        )
        or state.get("excluded_design_observations")
        != (
            "private_waveform_values_old_stage_two_values_old_plots_uncommitted_"
            "private_artifacts_detector_outputs_and_protected_outcomes"
        )
        or state.get(
            "private_waveform_or_stage_two_value_access_after_exp0008_result_before_registration"
        )
        is not False
        or state.get("new_provider_request_after_exp0008_result_before_registration")
        is not False
        or state.get("protected_access") is not False
    ):
        raise StageTwoError("EXP-0009 pre-access state changed")

    evidence = legacy._object(registration.get("evidence_class"), "evidence class")
    if evidence != {
        "scientific_execution": legacy.EVIDENCE_CLASS,
        "pre_execution_implementation": (
            "registered_synthetic_fault_injection_and_component_only"
        ),
        "captured_or_modeled_latency": False,
    }:
        raise StageTwoError("EXP-0009 evidence class changed")

    data = legacy._object(registration.get("data_and_splits"), "data and splits")
    expected_data = {
        "corpus_identity": (
            "EXP-0008_exact_two_station_five_interval_development_corpus"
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
        "split_role": "development_only_reused_after_observed_EXP_0008_result",
        "protected_holdout": False,
        "new_object_listing_or_download_authorized": False,
        "local_reuse_requires_all_receipt_hash_size_and_placement_checks": True,
        "substitution_or_expansion_authorized": False,
        "frozen_edge_rule": legacy.EDGE_RULE,
    }
    data_hash_fields = {
        "receipt_sha256",
        "receipt_binding_sha256",
        "run_configuration_sha256",
    }
    _require_exact_fields(
        data,
        set(expected_data) | data_hash_fields,
        "EXP-0009 data and splits",
    )
    if any(data.get(name) != expected for name, expected in expected_data.items()):
        raise StageTwoError("EXP-0009 data/split boundary changed")
    for name in sorted(data_hash_fields):
        legacy._sha256(data.get(name), f"data {name}")

    production = legacy._object(
        registration.get("production_candidate"), "production candidate"
    )
    expected_production: JsonObject = {
        "scientific_chain_changed_from_exp0008": False,
        "coverage_watermark_staging": "ADR-0041",
        "component_timing_basis": "ADR-0036",
        "response_correction": "ADR-0038",
        "station_local_integer_resampling": "ADR-0039",
        "output_sample_period_nanos": OUTPUT_PERIOD_NANOS,
        "resampling_factor": RESAMPLING_FACTOR,
        "allowed_changes_before_execution": (
            "private_export_evidence_fields_and_offline_reference_evaluator_only"
        ),
        "disallowed_changes": (
            "waveform_admission_component_assembly_response_correction_filter_"
            "resampling_orientation_validity_edge_threshold_or_production_"
            "timestamp_semantics"
        ),
    }
    if production != expected_production:
        raise StageTwoError("EXP-0009 production candidate changed")

    alignment = legacy._object(
        registration.get("reference_alignment"), "reference alignment"
    )
    exact_alignment = {
        "identity": ALIGNMENT_IDENTITY,
        "purpose": (
            "pair_an_independent_reference_value_with_the_exact_production_grid_"
            "without_mutating_either_timestamp_or_waveform"
        ),
        "target_identity": "fdsn_plus_window_index_plus_output_sample_index",
        "native_reference_identity": (
            "fdsn_plus_uninterrupted_segment_plus_window_index_plus_native_sample_index"
        ),
        "output_to_native_index_rule": (
            "native_sample_index_equals_two_times_output_sample_index_within_the_same_one_second_window"
        ),
        "alignment_plan_built_before_amplitude_access": True,
        "residual_identity": (
            "reference_encoded_timestamp_minus_production_output_timestamp"
        ),
        "allowed_residual_identity": (
            "ADR-0036-selected-quantum-plus-observed-quantum-plus-one-nanosecond"
        ),
        "strictly_less_than_half_native_period": True,
        "both_timestamps_and_signed_residual_retained": True,
        "one_to_one_mapping_required": True,
        "strictly_increasing_native_indices_required_within_each_frame": True,
        "native_index_step_required_within_each_frame": RESAMPLING_FACTOR,
        "timestamp_relabeling": False,
        "waveform_interpolation": False,
        "fractional_grid_shift": False,
        "fitted_shift": False,
        "outcome_selected_shift_or_exclusion": False,
        "added_reference_signal_delay_nanos": 0,
        "physical_clock_truth_claim": False,
        "duplicate_reference_candidate_behavior": (
            "typed_ambiguous_and_insufficient_evidence"
        ),
        "missing_reference_candidate_behavior": (
            "typed_unavailable_and_insufficient_evidence"
        ),
        "outside_precision_behavior": "typed_unavailable_and_insufficient_evidence",
        "half_period_tie_behavior": "typed_ambiguous_and_insufficient_evidence",
    }
    alignment_list_fields = {
        "alignment_plan_inputs",
        "alignment_plan_excluded_inputs",
    }
    _require_exact_fields(
        alignment,
        set(exact_alignment) | alignment_list_fields,
        "EXP-0009 reference alignment",
    )
    if any(
        alignment.get(name) != expected for name, expected in exact_alignment.items()
    ):
        raise StageTwoError("EXP-0009 alignment convention changed")
    required_alignment_inputs = {
        "exact_production_window_index_output_index_and_timestamp",
        "exact_independently_decoded_reference_segment_start_rate_count_and_timestamp_grid",
        "value_free_component_window_and_slice_timing_precision_evidence",
        "fixed_integer_resampling_factor",
    }
    if (
        set(
            legacy._string(value, "alignment-plan input")
            for value in legacy._array(
                alignment.get("alignment_plan_inputs"), "alignment-plan inputs"
            )
        )
        != required_alignment_inputs
    ):
        raise StageTwoError("EXP-0009 alignment-plan inputs changed")
    forbidden_alignment_inputs = {
        "waveform_amplitude",
        "corrected_or_reference_disagreement",
        "cross_correlation",
        "catalog_arrival",
        "detector_or_picker_output",
        "manual_plot_judgment",
    }
    if (
        set(
            legacy._string(value, "excluded alignment input")
            for value in legacy._array(
                alignment.get("alignment_plan_excluded_inputs"),
                "excluded alignment inputs",
            )
        )
        != forbidden_alignment_inputs
    ):
        raise StageTwoError("EXP-0009 excluded alignment inputs changed")

    reference = legacy._object(
        registration.get("independent_reference_processing"),
        "independent reference processing",
    )
    expected_reference: JsonObject = {
        "python": "3.14",
        "numpy": "2.5.2",
        "scipy": "1.18.0",
        "obspy": "1.5.0",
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
        "known_residual_fractional_delay_identity": ("zero-padded-rfft-phase-shift/1"),
        "anti_alias_taps": 65,
        "anti_alias_window": "hamming",
        "anti_alias_cutoff_hz": 20.0,
        "causal_filter_application": True,
        "orientation_identity": "StationXML-azimuth-dip-direction-rows-only/1",
    }
    if reference != expected_reference:
        raise StageTwoError("EXP-0009 independent reference processing changed")

    synthetic = legacy._object(
        registration.get("synthetic_pre_access_gate"), "synthetic pre-access gate"
    )
    _require_exact_fields(
        synthetic,
        {
            "must_pass_before_private_reaccess",
            "required_cases",
            "required_public_gates",
        },
        "EXP-0009 synthetic pre-access gate",
    )
    if synthetic.get("must_pass_before_private_reaccess") is not True:
        raise StageTwoError("EXP-0009 synthetic pre-access gate was weakened")
    required_cases = {
        "exact_timestamp_and_semantic_identity",
        "positive_within_precision_residual",
        "negative_within_precision_residual",
        "exact_allowed_residual_boundary",
        "one_nanosecond_outside_allowed_residual",
        "half_period_ambiguity",
        "wrong_rate_or_resampling_factor",
        "duplicate_reference_candidate",
        "gap_and_discontinuous_segment_locality",
        "window_boundary_and_first_last_sample",
        "record_packetization_and_input_permutation_invariance",
        "frame_scoped_phase_and_precision_change",
        "amplitude_mutation_leaves_alignment_plan_hash_unchanged",
        "old_exact_join_identity_remains_immutable",
        "atomic_no_clobber_and_artifact_cap_failure",
    }
    observed_cases = set(
        legacy._string(value, "synthetic case")
        for value in legacy._array(synthetic.get("required_cases"), "synthetic cases")
    )
    if observed_cases != required_cases:
        raise StageTwoError("EXP-0009 synthetic case registry changed")
    required_public_gates = {
        "focused_Rust_exporter_tests",
        "focused_Python_reference_tests",
        "Python_Ruff",
        "Python_strict_mypy",
        "cargo_xtask_ci",
        "cargo_xtask_completion_status_expected_nonzero_until_software_complete",
    }
    observed_public_gates = {
        legacy._string(value, "required public gate")
        for value in legacy._array(
            synthetic.get("required_public_gates"), "required public gates"
        )
    }
    if observed_public_gates != required_public_gates:
        raise StageTwoError("EXP-0009 required public gates changed")

    response = legacy._object(
        registration.get("response_grid_limits"), "response-grid limits"
    )
    expected_response: JsonObject = {
        "fine_points": legacy.FINE_POINTS,
        "coarse_points": legacy.COARSE_POINTS,
        "low_hz": legacy.FREQUENCY_LOW_HZ,
        "high_hz": legacy.FREQUENCY_HIGH_HZ,
        "maximum_magnitude_difference": legacy.ENGINE_MAX_MAGNITUDE_DIFFERENCE,
        "rms_magnitude_difference": legacy.ENGINE_RMS_MAGNITUDE_DIFFERENCE,
        "absolute_mean_group_delay_difference_seconds": (
            legacy.ENGINE_MEAN_DELAY_DIFFERENCE_SECONDS
        ),
        "group_delay_difference_spread_seconds": legacy.ENGINE_DELAY_SPREAD_SECONDS,
        "corrected_transfer_maximum_magnitude_error": (
            legacy.TRANSFER_MAX_MAGNITUDE_ERROR
        ),
        "corrected_transfer_rms_magnitude_error": legacy.TRANSFER_RMS_MAGNITUDE_ERROR,
        "corrected_transfer_absolute_mean_delay_error_seconds": (
            legacy.TRANSFER_MEAN_DELAY_ERROR_SECONDS
        ),
        "corrected_transfer_delay_spread_seconds": legacy.TRANSFER_DELAY_SPREAD_SECONDS,
    }
    if response != expected_response:
        raise StageTwoError("EXP-0009 response-grid limits changed")

    natural = legacy._object(
        registration.get("natural_record_limits"), "natural-record limits"
    )
    expected_natural: JsonObject = {
        "all_candidate_targets_must_have_exactly_one_semantic_reference_mapping": True,
        "candidate_samples_per_station": legacy.NATURAL_SAMPLE_FLOOR,
        "reference_rms_floor": legacy.REFERENCE_RMS_FLOOR,
        "normalized_rmse_maximum": legacy.NATURAL_NRMSE_MAX,
        "rms_ratio": list(legacy.NATURAL_RMS_RATIO),
        "absolute_peak_ratio": list(legacy.NATURAL_PEAK_RATIO),
        "zero_lag_pearson_minimum": legacy.NATURAL_CORRELATION_MIN,
        "cross_correlation_lags": [-2, -1, 0, 1, 2],
        "best_lag": 0,
        "finite_values_required": True,
        "canonical_station_metric_identity": "three-component-vector-time-lag/1",
        "unchanged_from_exp0008_except_alignment_identity": True,
    }
    if natural != expected_natural:
        raise StageTwoError("EXP-0009 natural-record limits changed")

    review = legacy._object(registration.get("review_plan"), "review plan")
    expected_review: JsonObject = {
        "quiet_noisy": (
            "unchanged_lowest_and_highest_five_percent_trimmed_vector_RMS_"
            "eligible_60_second_interval_per_station"
        ),
        "catalog_context": (
            "all_three_predeclared_EXP_0008_event_intervals_at_both_stations"
        ),
        "morphology": (
            "at_least_one_observed_impulsive_and_one_observed_emergent_example_"
            "or_insufficient_evidence"
        ),
        "instrument_classes": "GSC_strong_motion_and_PASC_broadband_both_required",
        "continuity": "every_reset_plus_first_recovery",
        "catalog_supplies_phase_truth": False,
        "blind_to_candidate_name": True,
    }
    if review != expected_review:
        raise StageTwoError("EXP-0009 review plan changed")

    verdicts = legacy._object(registration.get("verdict_rules"), "verdict rules")
    expected_verdicts: JsonObject = {
        "contract_or_atomicity_violation": (
            "invalid_attempt_or_engineering_fail_not_scientific_result"
        ),
        "missing_ambiguous_duplicate_or_outside_precision_mapping": (
            "insufficient_evidence"
        ),
        "insufficient_sample_count_reference_energy_or_review_class": (
            "insufficient_evidence"
        ),
        "sufficient_mapping_with_any_numeric_threshold_miss": "fail",
        "gate_a_pass": (
            "all_synthetic_engineering_invariants_response_grids_complete_"
            "semantic_mappings_channel_and_canonical_metrics_and_required_"
            "physical_review_classes_pass"
        ),
        "detector_or_picker_selection_authorized_by_gate_a_alone": False,
    }
    if verdicts != expected_verdicts:
        raise StageTwoError("EXP-0009 verdict rules changed")

    resources = legacy._object(
        registration.get("resource_and_execution_boundary"),
        "resource and execution boundary",
    )
    required_resource_values = {
        "implementation_before_private_access": True,
        "public_implementation_must_merge_before_execution_binding": True,
        "exact_commit_tree_source_lock_command_and_package_binding_required": True,
        "fresh_private_no_clobber_parent_required": True,
        "production_export_invocations_per_bound_attempt": 1,
        "offline_evaluator_invocations_per_bound_attempt": 1,
        "partial_output_inspection": False,
        "network_access_during_scientific_execution": False,
        "maximum_total_private_artifact_bytes": legacy.MAX_OUTPUT_BYTES,
        "private_outputs_outside_every_git_worktree": True,
        "provider_payload_or_reconstructive_derivative_in_git": False,
    }
    if resources != required_resource_values:
        raise StageTwoError("EXP-0009 resource/execution boundary changed")

    continuation = legacy._object(
        registration.get("continue_and_kill_rules"), "continue and kill rules"
    )
    expected_kill_on = [
        "waveform_value_or_cross_correlation_selected_alignment",
        "interpolation_or_fractional_grid_shift",
        "timestamp_relabeling_or_hidden_residual",
        "changed_floor_edge_interval_threshold_or_review_class",
        "new_or_substituted_provider_object",
        "old_sealed_artifact_reinterpretation",
        "protected_outcome_access",
        "future_sample_or_silent_gap_bridge",
        "unbounded_or_overwritten_output",
        "private_or_reconstructive_data_entering_git",
        "latency_warning_or_operational_relabeling",
    ]
    if continuation != {
        "continue_only_for": (
            "a_specific_implementation_or_contract_defect_that_does_not_change_"
            "the_registered_alignment_science_corpus_thresholds_edge_review_or_"
            "claim_boundary_and_does_not_reuse_an_invalid_artifact"
        ),
        "additive_rebinding_required_after_code_change": True,
        "kill_on": expected_kill_on,
    }:
        raise StageTwoError("EXP-0009 continue/kill rules changed")
    _exact_false_claims(registration.get("claim_limits"), "EXP-0009 claim limits")


def _precision_quantum(value: object, label: str) -> int:
    basis = legacy._string(value, label)
    quantum = PRECISION_QUANTA.get(basis)
    if quantum is None:
        raise StageTwoError(f"{label} is unsupported")
    return quantum


def _expected_alignment(residual: int, allowed: int) -> str:
    if residual == 0:
        return "exact"
    if abs(residual) > allowed:
        return "rejected_outside_representational_precision"
    if abs(residual) * 2 >= NATIVE_PERIOD_NANOS:
        return "rejected_ambiguous_sample_index"
    return "within_representational_precision"


def _target_timing(
    frame: JsonObject,
    channel: JsonObject,
    station_id: str,
    interval_id: str,
    output_index: int,
) -> SemanticTarget:
    fdsn = legacy._string(channel.get("fdsn"), "semantic target FDSN")
    window_index = legacy._integer(frame.get("window_index"), "frame window index")
    timing = legacy._object(
        channel.get("semantic_alignment_timing"), "semantic timing evidence"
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
        "semantic timing evidence",
    )
    if (
        timing.get("schema_version") != TIMING_SCHEMA
        or timing.get("alignment_identity") != ALIGNMENT_IDENTITY
        or timing.get("output_to_native_index_factor") != RESAMPLING_FACTOR
        or timing.get("native_sample_count") != 100
    ):
        raise StageTwoError(f"semantic timing identity changed for {fdsn}")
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
    reference_capture_record_id = legacy._string(
        basis.get("reference_capture_record_id"), "reference capture record ID"
    )
    if (
        not reference_capture_record_id
        or basis.get("window_index") != window_index
        or basis.get("sample_rate_hz") != 100
        or basis.get("sample_period_nanos") != NATIVE_PERIOD_NANOS
        or selected_end - selected_start != WINDOW_NANOS
        or not 0 <= selected_phase < NATIVE_PERIOD_NANOS
        or selected_start != window_index * WINDOW_NANOS + selected_phase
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
        raise StageTwoError(f"semantic input timing basis changed for {fdsn}")
    output_start = legacy._utc_nanos(
        channel.get("output_start_utc"), "semantic channel output start"
    )
    if output_start != selected_start:
        raise StageTwoError(
            f"semantic output and native window starts disagree for {fdsn}"
        )
    native_index = output_index * RESAMPLING_FACTOR
    if not 0 <= native_index < 100:
        raise StageTwoError(f"semantic native index is outside its window for {fdsn}")
    production_timestamp = output_start + output_index * OUTPUT_PERIOD_NANOS

    owners: list[tuple[JsonObject, int]] = []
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
        if first < 0 or count <= 0 or source_first < 0 or first + count > 100:
            raise StageTwoError(f"slice timing range is invalid for {fdsn}")
        observed_start = legacy._utc_nanos(
            observation.get("observed_window_start_utc"),
            "observed window start",
        )
        observed_phase = legacy._integer(
            observation.get("observed_phase_nanos"), "observed phase"
        )
        observed_quantum = legacy._integer(
            observation.get("timing_quantum_nanos"), "observed timing quantum"
        )
        capture_record_id = legacy._string(
            observation.get("capture_record_id"), "slice capture record ID"
        )
        if (
            not capture_record_id
            or not 0 <= observed_phase < NATIVE_PERIOD_NANOS
            or observed_start != window_index * WINDOW_NANOS + observed_phase
            or observed_quantum
            != _precision_quantum(
                observation.get("timing_precision_basis"),
                "observed timing precision",
            )
        ):
            raise StageTwoError(f"observed timing precision changed for {fdsn}")
        allowed = selected_quantum + observed_quantum + 1
        residual = observed_start - selected_start
        if (
            observed_phase != observed_start % NATIVE_PERIOD_NANOS
            or observation.get("allowed_residual_nanos") != allowed
            or observation.get("residual_nanos") != residual
            or observation.get("alignment") != _expected_alignment(residual, allowed)
        ):
            raise StageTwoError(f"slice timing arithmetic disagrees for {fdsn}")
        if first <= native_index < first + count:
            owners.append((observation, allowed))

    failure: str | None = None
    allowed_residual: int | None = None
    if not owners:
        failure = "missing_source_owner"
    elif len(owners) > 1:
        failure = "duplicate_source_owner"
    else:
        owner, allowed_residual = owners[0]
        alignment = legacy._string(owner.get("alignment"), "owner timing alignment")
        if alignment not in {"exact", "within_representational_precision"}:
            failure = f"source_timing_{alignment}"

    return SemanticTarget(
        station_id=station_id,
        interval_id=interval_id,
        fdsn=fdsn,
        window_index=window_index,
        output_index=output_index,
        native_index=native_index,
        production_timestamp=production_timestamp,
        allowed_residual_nanos=allowed_residual,
        precondition_failure=failure,
    )


def semantic_targets(
    production_export: JsonObject,
    configuration: JsonObject,
    production: dict[str, legacy.ProductionStation],
) -> dict[str, list[SemanticTarget]]:
    """Extract every candidate target without reading a reference amplitude."""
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
    targets: dict[str, list[SemanticTarget]] = {fdsn: [] for fdsn in station_by_stream}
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
                    raise StageTwoError(
                        f"semantic target has unregistered stream {fdsn}"
                    )
                values_value = channel.get("values")
                if values_value is None:
                    continue
                values = legacy._array(values_value, "production channel values")
                output_indices = _valid_output_indices(channel, len(values))
                start = legacy._utc_nanos(
                    channel.get("output_start_utc"), "production channel start"
                )
                candidate_timestamps = set(production[target_station_id].timestamps)
                for output_index in output_indices:
                    timestamp = start + output_index * OUTPUT_PERIOD_NANOS
                    if timestamp not in candidate_timestamps:
                        continue
                    targets[fdsn].append(
                        _target_timing(
                            frame,
                            channel,
                            target_station_id,
                            interval_id,
                            output_index,
                        )
                    )
    for fdsn, values in targets.items():
        station_id = station_by_stream[fdsn]
        values.sort(key=lambda value: value.production_timestamp)
        observed = [value.production_timestamp for value in values]
        expected = production[station_id].timestamps
        if observed != expected or len(set(observed)) != len(observed):
            raise StageTwoError(
                f"semantic target set disagrees with candidate timestamps for {fdsn}"
            )
        for group in _group_targets_by_frame(values).values():
            for left, right in pairwise(group):
                if (
                    right.output_index != left.output_index + 1
                    or right.native_index != left.native_index + RESAMPLING_FACTOR
                    or right.production_timestamp
                    != left.production_timestamp + OUTPUT_PERIOD_NANOS
                ):
                    raise StageTwoError("semantic target indices are not consecutive")
    return targets


def _valid_output_indices(channel: JsonObject, output_count: int) -> range:
    """Return the same exact valid suffix used by the frozen denominator."""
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
    targets: list[SemanticTarget],
) -> dict[tuple[str, str, int], list[SemanticTarget]]:
    result: dict[tuple[str, str, int], list[SemanticTarget]] = {}
    for target in targets:
        result.setdefault(
            (target.interval_id, target.fdsn, target.window_index), []
        ).append(target)
    for values in result.values():
        values.sort(key=lambda value: value.output_index)
    return result


def _alignment_entry(
    target: SemanticTarget, segments: list[ReferenceGridSegment]
) -> SemanticAlignmentEntry:
    if target.precondition_failure is not None:
        return _alignment_result(
            target,
            status=target.precondition_failure,
        )
    candidates: list[tuple[ReferenceGridSegment, int, int]] = []
    for segment in segments:
        if segment.interval_id != target.interval_id or segment.fdsn != target.fdsn:
            continue
        timestamp = (
            target.window_index * WINDOW_NANOS
            + segment.phase_nanos
            + target.native_index * segment.sample_period_nanos
        )
        offset = timestamp - segment.start_nanos
        if offset < 0 or offset % segment.sample_period_nanos:
            continue
        index = offset // segment.sample_period_nanos
        if index < segment.sample_count:
            candidates.append((segment, index, timestamp))
    if len(candidates) != 1:
        return _alignment_result(
            target,
            status=(
                "missing_reference_candidate"
                if not candidates
                else "ambiguous_reference_candidates"
            ),
        )
    segment, index, timestamp = candidates[0]
    residual = timestamp - target.production_timestamp
    allowed = target.allowed_residual_nanos
    if allowed is None:
        raise StageTwoError("accepted semantic target has no residual allowance")
    status = (
        "half_period_ambiguous"
        if abs(residual) * 2 >= NATIVE_PERIOD_NANOS
        else "outside_representational_precision"
        if abs(residual) > allowed
        else "mapped"
    )
    return _alignment_result(
        target,
        status=status,
        reference_segment_id=segment.segment_id,
        reference_segment_index=index,
        reference_timestamp=timestamp,
        signed_residual_nanos=residual,
    )


def _alignment_result(
    target: SemanticTarget,
    *,
    status: str,
    reference_segment_id: str | None = None,
    reference_segment_index: int | None = None,
    reference_timestamp: int | None = None,
    signed_residual_nanos: int | None = None,
) -> SemanticAlignmentEntry:
    return SemanticAlignmentEntry(
        station_id=target.station_id,
        interval_id=target.interval_id,
        fdsn=target.fdsn,
        window_index=target.window_index,
        output_index=target.output_index,
        native_index=target.native_index,
        production_timestamp=target.production_timestamp,
        status=status,
        reference_segment_id=reference_segment_id,
        reference_segment_index=reference_segment_index,
        reference_timestamp=reference_timestamp,
        signed_residual_nanos=signed_residual_nanos,
        allowed_residual_nanos=target.allowed_residual_nanos,
    )


def build_semantic_alignment_plan(
    targets: list[SemanticTarget],
    segments: list[ReferenceGridSegment],
) -> tuple[list[SemanticAlignmentEntry], JsonObject]:
    """Build a deterministic, amplitude-free one-to-one alignment plan."""
    if any(
        segment.sample_count <= 0 or segment.sample_period_nanos != NATIVE_PERIOD_NANOS
        for segment in segments
    ):
        raise StageTwoError("reference-grid segment has an unsupported rate or count")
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
    entries = [_alignment_entry(target, segments) for target in ordered_targets]
    reference_uses = Counter(
        (entry.reference_segment_id, entry.reference_segment_index)
        for entry in entries
        if entry.status == "mapped"
    )
    duplicate_references = {
        identity for identity, count in reference_uses.items() if count > 1
    }
    if duplicate_references:
        entries = [
            replace(entry, status="duplicate_reference_reuse")
            if (entry.reference_segment_id, entry.reference_segment_index)
            in duplicate_references
            else entry
            for entry in entries
        ]
    encoded = json.dumps(
        [asdict(entry) for entry in entries],
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode()
    plan_sha256 = legacy._sha256_bytes(PLAN_HASH_DOMAIN + encoded)
    counts = Counter(entry.status for entry in entries)
    residuals = [
        entry.signed_residual_nanos
        for entry in entries
        if entry.status == "mapped" and entry.signed_residual_nanos is not None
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
        "plan_sha256": plan_sha256,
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
        "waveform_interpolation_used": False,
        "fractional_grid_shift_used": False,
        "fitted_shift_used": False,
        "timestamp_relabeling_used": False,
        "outcome_selected_exclusion_used": False,
        "added_reference_signal_delay_nanos": 0,
    }
    return entries, report


def _mapping_evidence(entries: list[SemanticAlignmentEntry]) -> JsonObject:
    """Encode every value-free mapping row compactly for private retention."""
    station_id = entries[0].station_id if entries else None
    fdsn = entries[0].fdsn if entries else None
    if entries and any(
        entry.station_id != station_id or entry.fdsn != fdsn for entry in entries
    ):
        raise StageTwoError("semantic mapping evidence mixes stream identities")
    interval_ids = sorted({entry.interval_id for entry in entries})
    segment_ids = sorted(
        {
            entry.reference_segment_id
            for entry in entries
            if entry.reference_segment_id is not None
        }
    )
    statuses = sorted({entry.status for entry in entries})
    interval_index = {value: index for index, value in enumerate(interval_ids)}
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
        "schema_version": "eew.exp0009.semantic-mapping-evidence/1",
        "station_id": station_id,
        "fdsn": fdsn,
        "row_fields": [
            "interval_id_dictionary_index",
            "window_index",
            "output_index",
            "native_index",
            "production_timestamp",
            "reference_segment_id_dictionary_index",
            "reference_segment_index",
            "reference_timestamp",
            "signed_residual_nanos",
            "allowed_residual_nanos",
            "status_dictionary_index",
        ],
        "interval_id_dictionary": interval_ids,
        "reference_segment_id_dictionary": segment_ids,
        "status_dictionary": statuses,
        "row_count": len(rows),
        "row_encoding": "canonical-json-array-string/1",
        "rows_sha256": legacy._sha256_bytes(
            MAPPING_ROWS_HASH_DOMAIN + rows_canonical_json.encode()
        ),
        "rows_canonical_json": rows_canonical_json,
    }


def _selected_reference_traces(
    waveform_path: Path, fdsn: str, *, headonly: bool
) -> Any:
    """Select and order traces without value-dependent overlap cleanup."""
    stream = read(str(waveform_path), format="MSEED", headonly=headonly)
    fields = legacy._obspy_id(fdsn).split(".")
    selected = stream.select(
        network=fields[0], station=fields[1], location=fields[2], channel=fields[3]
    )
    if not selected:
        raise StageTwoError(f"miniSEED object has no trace for {fdsn}")
    # ObsPy cleanup compares overlapping arrays and therefore produces a
    # different topology for header-only traces and unequal decoded values.
    # Keep every overlap distinct so the semantic planner reports ambiguity;
    # exact ordering then depends only on immutable header bounds.
    selected.sort(keys=["starttime", "endtime"])
    return selected


def _trace_selection_bounds(
    trace: Any,
    fdsn: str,
    start_nanos: int,
    end_nanos: int,
) -> tuple[int, int] | None:
    if float(trace.stats.sampling_rate) != 100.0:
        raise StageTwoError(f"reference trace {fdsn} is not exactly 100 Hz")
    count = int(trace.stats.npts)
    trace_start = int(trace.stats.starttime.ns)
    if count <= 0 or end_nanos <= start_nanos:
        return None
    trace_end_exclusive = trace_start + count * NATIVE_PERIOD_NANOS
    lower = max(start_nanos, trace_start)
    upper = min(end_nanos, trace_end_exclusive)
    if upper <= lower:
        return None
    first_index = max(
        0,
        (lower - trace_start + NATIVE_PERIOD_NANOS - 1) // NATIVE_PERIOD_NANOS,
    )
    last_exclusive = min(
        count,
        (upper - trace_start + NATIVE_PERIOD_NANOS - 1) // NATIVE_PERIOD_NANOS,
    )
    selected_count = last_exclusive - first_index
    if selected_count <= 0:
        return None
    return (
        trace_start + first_index * NATIVE_PERIOD_NANOS,
        selected_count,
    )


def _reference_grid_segment(
    fdsn: str,
    interval_id: str,
    object_identity: str,
    start_nanos: int,
    sample_count: int,
) -> ReferenceGridSegment:
    segment_id = legacy._sha256_bytes(
        b"eew-exp0009-reference-grid-segment-v1\0"
        + json.dumps(
            [
                fdsn,
                interval_id,
                object_identity,
                start_nanos,
                sample_count,
                NATIVE_PERIOD_NANOS,
            ],
            separators=(",", ":"),
        ).encode()
    )
    return ReferenceGridSegment(
        segment_id=segment_id,
        interval_id=interval_id,
        fdsn=fdsn,
        start_nanos=start_nanos,
        sample_count=sample_count,
    )


def _sort_segments(
    segments: list[ReferenceGridSegment],
) -> list[ReferenceGridSegment]:
    return sorted(
        segments,
        key=lambda segment: (
            segment.interval_id,
            segment.fdsn,
            segment.start_nanos,
            segment.sample_count,
            segment.segment_id,
        ),
    )


def _read_reference_metadata(
    waveform_path: Path,
    fdsn: str,
    interval_id: str,
    object_identity: str,
    start_nanos: int,
    end_nanos: int,
) -> list[ReferenceGridSegment]:
    """Read only value-free miniSEED headers for the alignment plan."""
    result: list[ReferenceGridSegment] = []
    for trace in _selected_reference_traces(waveform_path, fdsn, headonly=True):
        bounds = _trace_selection_bounds(trace, fdsn, start_nanos, end_nanos)
        if bounds is None:
            continue
        selected_start, selected_count = bounds
        result.append(
            _reference_grid_segment(
                fdsn,
                interval_id,
                object_identity,
                selected_start,
                selected_count,
            )
        )
    return _sort_segments(result)


def _read_reference_work(
    waveform_path: Path,
    fdsn: str,
    interval_id: str,
    object_identity: str,
    start_nanos: int,
    end_nanos: int,
) -> list[_ReferenceWork]:
    """Decode amplitudes only after a matching header-only plan exists."""
    result: list[_ReferenceWork] = []
    for trace in _selected_reference_traces(waveform_path, fdsn, headonly=False):
        bounds = _trace_selection_bounds(trace, fdsn, start_nanos, end_nanos)
        if bounds is None:
            continue
        selected_start, selected_count = bounds
        work = trace.copy().trim(
            starttime=UTCDateTime(ns=selected_start),
            endtime=UTCDateTime(
                ns=(selected_start + (selected_count - 1) * NATIVE_PERIOD_NANOS)
            ),
            nearest_sample=False,
            pad=False,
        )
        if (
            int(work.stats.starttime.ns) != selected_start
            or int(work.stats.npts) != selected_count
        ):
            raise StageTwoError("reference amplitude decode changed planned grid")
        metadata = _reference_grid_segment(
            fdsn,
            interval_id,
            object_identity,
            selected_start,
            selected_count,
        )
        result.append(
            _ReferenceWork(
                metadata=metadata,
                trace=work,
            )
        )
    return sorted(
        result,
        key=lambda work: (
            work.metadata.interval_id,
            work.metadata.fdsn,
            work.metadata.start_nanos,
            work.metadata.sample_count,
            work.metadata.segment_id,
        ),
    )


def semantic_reference_streams(
    production_export: JsonObject,
    configuration: JsonObject,
    receipt: JsonObject,
    object_root: Path,
    production: dict[str, legacy.ProductionStation],
) -> tuple[dict[str, legacy.ReferenceStream], JsonObject]:
    """Build all plans before applying the shared offline reference chain."""
    targets_by_fdsn = semantic_targets(production_export, configuration, production)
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
    plans: list[_ReferenceStreamPlan] = []
    alignment_by_station: JsonObject = {}
    for station_value in legacy._array(configuration.get("stations"), "stations"):
        station = legacy._object(station_value, "station")
        station_id = legacy._string(station.get("station_id"), "station ID")
        stationxml_path = legacy._verified_object_path(
            object_root,
            receipt_objects,
            legacy._string(station.get("stationxml_key"), "StationXML key"),
            legacy._string(station.get("stationxml_sha256"), "StationXML hash"),
            verified,
        )
        inventory = read_inventory(str(stationxml_path), format="STATIONXML")
        output_unit = "ACC" if station_id == "GSC" else "VEL"
        station_alignment: JsonObject = {}
        for stream_value in legacy._array(station.get("streams"), "streams"):
            configured_stream = legacy._object(stream_value, "configured stream")
            fdsn = legacy._string(configured_stream.get("fdsn"), "stream FDSN")
            configured_design = designs.get(fdsn)
            if configured_design is None:
                raise StageTwoError(f"production design is absent for {fdsn}")
            correction, _ = legacy._full_response_design(configured_design)
            residual_delay = legacy._number(
                correction.get("known_residual_delay_seconds"), "known residual delay"
            )
            object_bindings: list[_ReferenceObjectBinding] = []
            planned_segments: list[ReferenceGridSegment] = []
            direction: tuple[float, float, float] | None = None
            for object_value in legacy._array(
                configured_stream.get("objects"), "waveform objects"
            ):
                binding = legacy._object(object_value, "waveform object")
                interval_id = legacy._string(binding.get("interval_id"), "interval ID")
                production_interval = intervals.get(interval_id)
                if production_interval is None:
                    raise StageTwoError(
                        f"production export omits interval {interval_id}"
                    )
                stage_one = legacy._object(
                    production_interval.get("stage_one_summary"),
                    "interval Stage-1 summary",
                )
                key = legacy._string(binding.get("key"), "waveform object key")
                summaries: dict[str, JsonObject] = {}
                for item in legacy._array(
                    stage_one.get("object_inputs"), "object inputs"
                ):
                    summary_value = legacy._object(item, "object input")
                    object_key = legacy._string(
                        summary_value.get("object_key"), "object key"
                    )
                    if object_key in summaries:
                        raise StageTwoError(
                            f"production object summary repeats {object_key}"
                        )
                    summaries[object_key] = summary_value
                summary = summaries.get(key)
                if summary is None:
                    raise StageTwoError(f"production summary omits object {key}")
                expected_hash = legacy._string(
                    binding.get("content_sha256"), "waveform hash"
                )
                waveform_path = legacy._verified_object_path(
                    object_root, receipt_objects, key, expected_hash, verified
                )
                selected_start = legacy._utc_nanos(
                    summary.get("earliest_selected_record_start_utc"),
                    "selected record start",
                )
                selected_end = legacy._utc_nanos(
                    summary.get("latest_selected_complete_record_availability_utc"),
                    "selected record end",
                )
                object_segments = _read_reference_metadata(
                    waveform_path,
                    fdsn,
                    interval_id,
                    expected_hash,
                    selected_start,
                    selected_end,
                )
                planned_segments.extend(object_segments)
                object_bindings.append(
                    _ReferenceObjectBinding(
                        waveform_path=waveform_path,
                        fdsn=fdsn,
                        interval_id=interval_id,
                        object_identity=expected_hash,
                        start_nanos=selected_start,
                        end_nanos=selected_end,
                        planned_segments=tuple(object_segments),
                    )
                )
                interval_start = legacy._utc_nanos(
                    stage_one.get("start_utc"), "interval observation time"
                )
                observed_direction = legacy._direction_row(
                    inventory, fdsn, interval_start
                )
                if direction is not None and direction != observed_direction:
                    raise StageTwoError(f"StationXML direction changes for {fdsn}")
                direction = observed_direction
            if direction is None or not planned_segments:
                raise StageTwoError(f"reference stream {fdsn} is incomplete")
            entries, report = build_semantic_alignment_plan(
                targets_by_fdsn[fdsn], planned_segments
            )
            report["mapping_evidence"] = _mapping_evidence(entries)
            plans.append(
                _ReferenceStreamPlan(
                    station_id=station_id,
                    fdsn=fdsn,
                    inventory=inventory,
                    output_unit=output_unit,
                    residual_delay_seconds=residual_delay,
                    direction_zne=direction,
                    bindings=object_bindings,
                    entries=entries,
                    report=report,
                )
            )
            station_alignment[fdsn] = report
        alignment_by_station[station_id] = station_alignment

    # This is the amplitude-access boundary. Every stream's plan and immutable
    # plan hash exist before the first non-head-only miniSEED decode occurs.
    reference: dict[str, legacy.ReferenceStream] = {}
    for plan in plans:
        processed: dict[str, FloatArray] = {}
        observed_warnings: list[str] = []
        for object_binding in plan.bindings:
            works = _read_reference_work(
                object_binding.waveform_path,
                object_binding.fdsn,
                object_binding.interval_id,
                object_binding.object_identity,
                object_binding.start_nanos,
                object_binding.end_nanos,
            )
            if (
                tuple(work.metadata for work in works)
                != object_binding.planned_segments
            ):
                raise StageTwoError(
                    "reference amplitude decode disagrees with header-only plan"
                )
            for work in works:
                values, warnings = legacy._process_reference_trace(
                    work.trace,
                    plan.inventory,
                    plan.output_unit,
                    plan.residual_delay_seconds,
                )
                if values.size != work.metadata.sample_count:
                    raise StageTwoError("processed reference segment count changed")
                processed[work.metadata.segment_id] = values
                observed_warnings.extend(warnings)
        mapped: dict[int, float] = {}
        for entry in plan.entries:
            if entry.status != "mapped":
                continue
            if (
                entry.reference_segment_id is None
                or entry.reference_segment_index is None
            ):
                raise StageTwoError("mapped semantic entry is incomplete")
            mapped_segment = processed.get(entry.reference_segment_id)
            if mapped_segment is None:
                raise StageTwoError("mapped semantic segment was not decoded")
            value = float(mapped_segment[entry.reference_segment_index])
            if not math.isfinite(value) or entry.production_timestamp in mapped:
                raise StageTwoError("mapped semantic reference value is invalid")
            mapped[entry.production_timestamp] = value
        reference[plan.fdsn] = legacy.ReferenceStream(
            values=mapped,
            direction_zne=plan.direction_zne,
            warnings=observed_warnings,
        )
    aggregate_counts: Counter[str] = Counter()
    all_mapped = True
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
    return reference, {
        "alignment_identity": ALIGNMENT_IDENTITY,
        "stations": alignment_by_station,
        "aggregate_status_counts": dict(sorted(aggregate_counts.items())),
        "all_targets_mapped_once": all_mapped,
        "waveform_amplitudes_used_to_build_plan": False,
        "waveform_interpolation_used": False,
        "fractional_grid_shift_used": False,
        "fitted_shift_used": False,
        "timestamp_relabeling_used": False,
        "outcome_selected_exclusion_used": False,
    }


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
        raise StageTwoError("EXP-0009 production export identity is unsupported")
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
    predecessor = legacy._object(
        registration.get("predecessor"), "registration predecessor"
    )
    if (
        data.get("receipt_sha256") != receipt_sha256
        or data.get("run_configuration_sha256") != configuration_sha256
        or predecessor.get("stage_one_evaluation_sha256") != evaluation_sha256
    ):
        raise StageTwoError("EXP-0009 registration input lineage disagrees")
    for interval_value in legacy._array(production.get("intervals"), "intervals"):
        interval = legacy._object(interval_value, "interval")
        for frame_value in legacy._array(interval.get("frames"), "frames"):
            frame = legacy._object(frame_value, "frame")
            for channel_value in legacy._array(frame.get("channels"), "channels"):
                channel = legacy._object(channel_value, "channel")
                if channel.get("semantic_alignment_timing") is None:
                    raise StageTwoError(
                        "EXP-0009 channel omits semantic timing evidence"
                    )
    legacy._sha256(
        production.get("deterministic_summary_sha256"),
        "EXP-0009 production deterministic summary",
    )


def _scientific_verdict(
    response: JsonObject, natural: JsonObject, alignment: JsonObject
) -> str:
    """Apply the registered mapping-completeness precondition to Stage 2."""
    if alignment.get("all_targets_mapped_once") is not True:
        return "insufficient_evidence"
    return legacy._scientific_verdict(response, natural)


def run(args: argparse.Namespace) -> JsonObject:
    """Execute the exact-bound EXP-0009 comparison."""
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
        args.registration, "EXP-0009 registration"
    )
    output_path = legacy._absolute_argument_path(args.output, "EXP-0009 output")
    diagnostic_directory = legacy._absolute_argument_path(
        args.diagnostic_directory, "EXP-0009 diagnostic directory"
    )
    for path, label in (
        (object_root, "object root"),
        (receipt_path, "receipt"),
        (evaluation_path, "Stage-1 evaluation"),
        (production_path, "production export"),
    ):
        legacy._require_private_path(path, label, existing=True)
    legacy._require_private_path(output_path, "EXP-0009 output", existing=False)
    legacy._require_private_path(
        diagnostic_directory, "EXP-0009 diagnostic directory", existing=False
    )
    if output_path.exists() or diagnostic_directory.exists():
        raise StageTwoError("EXP-0009 output targets must be new and no-clobber")

    configuration = legacy._read_bound_json(
        configuration_path, args.configuration_sha256, "configuration"
    )
    receipt = legacy._read_bound_json(receipt_path, args.receipt_sha256, "receipt")
    evaluation = legacy._read_bound_json(
        evaluation_path, args.stage_one_evaluation_sha256, "Stage-1 evaluation"
    )
    production_export = legacy._read_bound_json(
        production_path, args.production_export_sha256, "production export"
    )
    criteria = legacy._read_bound_json(
        criteria_path, args.criteria_sha256, "EXP-0008 criteria"
    )
    registration = legacy._read_bound_json(
        registration_path, args.registration_sha256, "EXP-0009 registration"
    )
    legacy.validate_criteria(criteria)
    validate_registration(registration)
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
    reference, alignment = semantic_reference_streams(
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
        missing_count_field="missing_semantic_mappings",
    )
    review = legacy.select_review_slices(criteria, configuration, production)
    plots = legacy.write_review_plots(
        diagnostic_directory,
        review,
        production,
        reference,
        canonical_reference,
        experiment_label="EXP-0009",
        evaluator_identity=EVALUATOR_IDENTITY,
        missing_reason=MISSING_REASON,
    )
    try:
        numerical_verdict = _scientific_verdict(response, natural, alignment)
        scientific_gate_c1 = (
            "fail_stage_two_numerical_threshold"
            if numerical_verdict == "fail"
            else "insufficient_evidence_stage_two_numerical_or_mapping"
            if numerical_verdict == "insufficient_evidence"
            else "insufficient_evidence_pending_physical_review"
        )
        result: JsonObject = {
            "schema_version": RESULT_SCHEMA,
            "evaluator_identity": EVALUATOR_IDENTITY,
            "evidence_class": legacy.EVIDENCE_CLASS,
            "qualification": (
                "registered offline semantic-sample response and natural-record "
                "comparison; no detector accuracy, latency, warning, protected, "
                "or operational qualification"
            ),
            "input_sha256": {
                "configuration": args.configuration_sha256,
                "receipt": args.receipt_sha256,
                "stage_one_evaluation": args.stage_one_evaluation_sha256,
                "production_export": args.production_export_sha256,
                "exp0008_criteria": args.criteria_sha256,
                "exp0009_registration": args.registration_sha256,
            },
            "runtime": {
                **legacy._runtime_versions(),
                "platform": platform.platform(),
                "network_access_used": False,
            },
            "semantic_alignment": alignment,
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
    """Build the strict hash-bound EXP-0009 command line."""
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
    parser.add_argument("--diagnostic-directory", required=True)
    parser.add_argument("--output", required=True)
    return parser


def main() -> int:
    """CLI entry point."""
    try:
        result = run(build_parser().parse_args())
    except (OSError, StageTwoError, ValueError) as error:
        print(f"EXP-0009 comparison failed: {error}", file=sys.stderr)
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
