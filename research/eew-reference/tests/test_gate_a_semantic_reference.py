"""Registered synthetic and failure-mode tests for EXP-0009."""

from __future__ import annotations

import copy
import json
from dataclasses import asdict, replace
from pathlib import Path
from typing import cast

import numpy as np
import pytest
from obspy import Stream, Trace, UTCDateTime  # type: ignore[import-untyped]

from eew_reference import gate_a_stage_two as legacy
from eew_reference.gate_a_semantic_reference import (
    ALIGNMENT_IDENTITY,
    EVALUATOR_IDENTITY,
    MAPPING_ROWS_HASH_DOMAIN,
    NATIVE_PERIOD_NANOS,
    OUTPUT_PERIOD_NANOS,
    PLAN_HASH_DOMAIN,
    PRODUCTION_EXPORTER_IDENTITY,
    PRODUCTION_SCHEMA,
    REGISTRATION_SCHEMA,
    RESAMPLING_FACTOR,
    RESULT_HASH_DOMAIN,
    RESULT_SCHEMA,
    TIMING_SCHEMA,
    WINDOW_NANOS,
    ReferenceGridSegment,
    SemanticTarget,
    StageTwoError,
    _mapping_evidence,
    _read_reference_metadata,
    _read_reference_work,
    _scientific_verdict,
    _target_timing,
    _valid_output_indices,
    build_semantic_alignment_plan,
    semantic_targets,
    validate_registration,
)

HASH64 = "a" * 64
HASH40 = "b" * 40
FDSN = "XX.TEST.--.HHZ"
STATION = "TEST"
INTERVAL = "event-a"
WINDOW_INDEX = 1_483_228_800
WINDOW_START = WINDOW_INDEX * WINDOW_NANOS


def target(
    output_index: int = 0,
    *,
    production_phase_nanos: int = 0,
    allowed_residual_nanos: int = 100_002,
    precondition_failure: str | None = None,
) -> SemanticTarget:
    """Build one deterministic synthetic production target."""
    return SemanticTarget(
        station_id=STATION,
        interval_id=INTERVAL,
        fdsn=FDSN,
        window_index=WINDOW_INDEX,
        output_index=output_index,
        native_index=output_index * RESAMPLING_FACTOR,
        production_timestamp=(
            WINDOW_START + production_phase_nanos + output_index * OUTPUT_PERIOD_NANOS
        ),
        allowed_residual_nanos=allowed_residual_nanos,
        precondition_failure=precondition_failure,
    )


def segment(
    segment_id: str = "segment-a",
    *,
    reference_phase_nanos: int = 0,
    start_offset_samples: int = 0,
    sample_count: int = 100,
    sample_period_nanos: int = NATIVE_PERIOD_NANOS,
    fdsn: str = FDSN,
) -> ReferenceGridSegment:
    """Build one independently identified, amplitude-free reference grid."""
    return ReferenceGridSegment(
        segment_id=segment_id,
        interval_id=INTERVAL,
        fdsn=fdsn,
        start_nanos=(
            WINDOW_START
            + reference_phase_nanos
            + start_offset_samples * sample_period_nanos
        ),
        sample_count=sample_count,
        sample_period_nanos=sample_period_nanos,
    )


def timing_channel(
    *,
    window_index: int = WINDOW_INDEX,
    selected_phase_nanos: int = 100_000,
    observed_residual_nanos: int = 1_000,
    selected_precision: str = "mini_seed2_fixed_header",
    observed_precision: str = "mini_seed2_blockette1001",
) -> tuple[legacy.JsonObject, legacy.JsonObject]:
    """Build exact serialized component timing evidence from ADR-0036."""
    quanta = {
        "mini_seed2_fixed_header": 100_000,
        "mini_seed2_blockette1001": 1_000,
        "mini_seed3_nanosecond": 1,
    }
    selected_quantum = quanta[selected_precision]
    observed_quantum = quanta[observed_precision]
    selected_start = window_index * WINDOW_NANOS + selected_phase_nanos
    observed_start = selected_start + observed_residual_nanos
    allowed = selected_quantum + observed_quantum + 1
    alignment = (
        "exact"
        if observed_residual_nanos == 0
        else "rejected_outside_representational_precision"
        if abs(observed_residual_nanos) > allowed
        else "rejected_ambiguous_sample_index"
        if abs(observed_residual_nanos) * 2 >= NATIVE_PERIOD_NANOS
        else "within_representational_precision"
    )
    frame: legacy.JsonObject = {"window_index": window_index}
    channel: legacy.JsonObject = {
        "fdsn": FDSN,
        "output_start_utc": selected_start,
        "values": [0.0] * 50,
        "semantic_alignment_timing": {
            "schema_version": TIMING_SCHEMA,
            "alignment_identity": ALIGNMENT_IDENTITY,
            "output_to_native_index_factor": RESAMPLING_FACTOR,
            "native_sample_count": 100,
            "input_timing_basis": {
                "reference_capture_record_id": "record-a",
                "window_index": window_index,
                "window_start_utc": selected_start,
                "window_end_exclusive_utc": selected_start + WINDOW_NANOS,
                "sample_rate_hz": 100,
                "sample_period_nanos": NATIVE_PERIOD_NANOS,
                "phase_nanos": selected_phase_nanos,
                "timing_precision_basis": selected_precision,
                "timing_quantum_nanos": selected_quantum,
                "selection_identity": (
                    "per_channel_first_record_modal_rate_then_finest_precision_"
                    "then_earliest_window_start_then_capture_id_v1"
                ),
            },
            "input_slice_timing": [
                {
                    "capture_record_id": "record-a",
                    "source_first_index": 0,
                    "window_first_index": 0,
                    "count": 100,
                    "observed_window_start_utc": observed_start,
                    "observed_phase_nanos": (observed_start % NATIVE_PERIOD_NANOS),
                    "timing_precision_basis": observed_precision,
                    "timing_quantum_nanos": observed_quantum,
                    "residual_nanos": observed_residual_nanos,
                    "allowed_residual_nanos": allowed,
                    "alignment": alignment,
                }
            ],
        },
    }
    return frame, channel


def registration_fixture() -> legacy.JsonObject:
    """Build the public, value-free shape of the frozen registration."""
    claims = {
        "detector_threshold_tuning": False,
        "detector_or_picker_selection": False,
        "protected_comparison": False,
        "captured_or_modeled_latency": False,
        "warning_time": False,
        "warning_capability": False,
        "operational_qualification": False,
    }
    return {
        "schema_version": REGISTRATION_SCHEMA,
        "experiment_id": "EXP-0009",
        "date_registered": "2026-08-24",
        "status": "registered_before_implementation_or_private_reaccess",
        "predecessor": {
            "experiment_id": "EXP-0008",
            "disposition": (
                "complete_insufficient_evidence_under_frozen_exact_join_criteria"
            ),
            "stage_two_report_sha256": HASH64,
            "stage_two_aggregate_sha256": HASH64,
            "stage_two_deterministic_summary_sha256": HASH64,
            "stage_one_evaluation_sha256": HASH64,
            "exact_join_observation": (
                "zero_matches_for_every_channel_and_canonical_axis"
            ),
            "same_lineage_retry_authorized": False,
            "old_private_stage_two_artifact_reuse_authorized": False,
            "old_result_reinterpretation_authorized": False,
        },
        "registration_state": {
            "public_code_commit": HASH40,
            "public_tree": HASH40,
            "internal_commit_before_registration": HASH40,
            "allowed_design_observations": (
                "committed_source_tests_ADRs_and_non_reconstructive_EXP_0008_"
                "aggregate_report_only"
            ),
            "excluded_design_observations": (
                "private_waveform_values_old_stage_two_values_old_plots_"
                "uncommitted_private_artifacts_detector_outputs_and_protected_"
                "outcomes"
            ),
            "private_waveform_or_stage_two_value_access_after_exp0008_result_"
            "before_registration": False,
            "new_provider_request_after_exp0008_result_before_registration": False,
            "protected_access": False,
        },
        "evidence_class": {
            "scientific_execution": legacy.EVIDENCE_CLASS,
            "pre_execution_implementation": (
                "registered_synthetic_fault_injection_and_component_only"
            ),
            "captured_or_modeled_latency": False,
        },
        "data_and_splits": {
            "corpus_identity": (
                "EXP-0008_exact_two_station_five_interval_development_corpus"
            ),
            "receipt_sha256": HASH64,
            "receipt_binding_sha256": HASH64,
            "run_configuration_sha256": HASH64,
            "object_count": 33,
            "waveform_object_count": 30,
            "stationxml_object_count": 2,
            "catalog_object_count": 1,
            "verified_object_bytes": 325_935_849,
            "station_count": 2,
            "interval_count": 5,
            "native_sample_rate_hz": 100,
            "target_sample_rate_hz": 50,
            "split_role": ("development_only_reused_after_observed_EXP_0008_result"),
            "protected_holdout": False,
            "new_object_listing_or_download_authorized": False,
            "local_reuse_requires_all_receipt_hash_size_and_placement_checks": True,
            "substitution_or_expansion_authorized": False,
            "frozen_edge_rule": legacy.EDGE_RULE,
        },
        "production_candidate": {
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
        },
        "reference_alignment": {
            "identity": ALIGNMENT_IDENTITY,
            "purpose": (
                "pair_an_independent_reference_value_with_the_exact_production_"
                "grid_without_mutating_either_timestamp_or_waveform"
            ),
            "target_identity": "fdsn_plus_window_index_plus_output_sample_index",
            "native_reference_identity": (
                "fdsn_plus_uninterrupted_segment_plus_window_index_plus_native_"
                "sample_index"
            ),
            "output_to_native_index_rule": (
                "native_sample_index_equals_two_times_output_sample_index_within_"
                "the_same_one_second_window"
            ),
            "alignment_plan_built_before_amplitude_access": True,
            "alignment_plan_inputs": [
                "exact_production_window_index_output_index_and_timestamp",
                "exact_independently_decoded_reference_segment_start_rate_count_"
                "and_timestamp_grid",
                "value_free_component_window_and_slice_timing_precision_evidence",
                "fixed_integer_resampling_factor",
            ],
            "alignment_plan_excluded_inputs": [
                "waveform_amplitude",
                "corrected_or_reference_disagreement",
                "cross_correlation",
                "catalog_arrival",
                "detector_or_picker_output",
                "manual_plot_judgment",
            ],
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
            "duplicate_reference_candidate_behavior": (
                "typed_ambiguous_and_insufficient_evidence"
            ),
            "missing_reference_candidate_behavior": (
                "typed_unavailable_and_insufficient_evidence"
            ),
            "outside_precision_behavior": (
                "typed_unavailable_and_insufficient_evidence"
            ),
            "half_period_tie_behavior": ("typed_ambiguous_and_insufficient_evidence"),
            "timestamp_relabeling": False,
            "waveform_interpolation": False,
            "fractional_grid_shift": False,
            "fitted_shift": False,
            "outcome_selected_shift_or_exclusion": False,
            "added_reference_signal_delay_nanos": 0,
            "physical_clock_truth_claim": False,
        },
        "independent_reference_processing": {
            "python": "3.14",
            "numpy": "2.5.2",
            "scipy": "1.18.0",
            "obspy": "1.5.0",
            "remove_response_identity": ("ObsPy-1.5.0-Trace.remove_response/evalresp"),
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
            "orientation_identity": ("StationXML-azimuth-dip-direction-rows-only/1"),
        },
        "synthetic_pre_access_gate": {
            "must_pass_before_private_reaccess": True,
            "required_cases": [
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
            ],
            "required_public_gates": [
                "focused_Rust_exporter_tests",
                "focused_Python_reference_tests",
                "Python_Ruff",
                "Python_strict_mypy",
                "cargo_xtask_ci",
                "cargo_xtask_completion_status_expected_nonzero_until_software_"
                "complete",
            ],
        },
        "response_grid_limits": {
            "fine_points": legacy.FINE_POINTS,
            "coarse_points": legacy.COARSE_POINTS,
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
        "natural_record_limits": {
            "all_candidate_targets_must_have_exactly_one_semantic_reference_"
            "mapping": True,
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
            "unchanged_from_exp0008_except_alignment_identity": True,
        },
        "review_plan": {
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
        "verdict_rules": {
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
        },
        "resource_and_execution_boundary": {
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
        },
        "continue_and_kill_rules": {
            "continue_only_for": (
                "a_specific_implementation_or_contract_defect_that_does_not_"
                "change_the_registered_alignment_science_corpus_thresholds_edge_"
                "review_or_claim_boundary_and_does_not_reuse_an_invalid_artifact"
            ),
            "additive_rebinding_required_after_code_change": True,
            "kill_on": [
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
            ],
        },
        "claim_limits": claims,
    }


def test_registration_accepts_only_the_frozen_value_free_contract() -> None:
    registration = registration_fixture()
    validate_registration(registration)

    for path, replacement in (
        (("reference_alignment", "waveform_interpolation"), True),
        (("natural_record_limits", "candidate_samples_per_station"), 29_999),
        (("registration_state", "public_tree"), "c" * 64),
        (("claim_limits", "warning_capability"), True),
    ):
        mutated = copy.deepcopy(registration)
        cast(legacy.JsonObject, mutated[path[0]])[path[1]] = replacement
        with pytest.raises(StageTwoError):
            validate_registration(mutated)


def test_exact_timestamp_and_semantic_identity() -> None:
    entries, report = build_semantic_alignment_plan([target()], [segment()])
    assert entries[0].status == "mapped"
    assert entries[0].production_timestamp == entries[0].reference_timestamp
    assert entries[0].signed_residual_nanos == 0
    assert entries[0].reference_segment_index == 0
    assert report["alignment_identity"] == ALIGNMENT_IDENTITY
    assert report["all_targets_mapped_once"] is True
    assert len(cast(str, report["plan_sha256"])) == 64
    assert PLAN_HASH_DOMAIN.endswith(b"\0")
    evidence = _mapping_evidence(entries)
    row_fields = cast(list[str], evidence["row_fields"])
    rows_json = cast(str, evidence["rows_canonical_json"])
    rows = cast(list[list[object]], json.loads(rows_json))
    row = rows[0]
    assert row[row_fields.index("production_timestamp")] == WINDOW_START
    assert row[row_fields.index("reference_timestamp")] == WINDOW_START
    assert row[row_fields.index("signed_residual_nanos")] == 0
    assert evidence["rows_sha256"] == legacy._sha256_bytes(
        MAPPING_ROWS_HASH_DOMAIN + rows_json.encode()
    )


@pytest.mark.parametrize("residual", [1, 100_001])
def test_positive_within_precision_residual(residual: int) -> None:
    entries, _ = build_semantic_alignment_plan(
        [target(production_phase_nanos=200_000)],
        [segment(reference_phase_nanos=200_000 + residual)],
    )
    assert entries[0].status == "mapped"
    assert entries[0].signed_residual_nanos == residual


@pytest.mark.parametrize("residual", [-1, -100_001])
def test_negative_within_precision_residual(residual: int) -> None:
    entries, _ = build_semantic_alignment_plan(
        [target(production_phase_nanos=200_000)],
        [segment(reference_phase_nanos=200_000 + residual)],
    )
    assert entries[0].status == "mapped"
    assert entries[0].signed_residual_nanos == residual


def test_exact_allowed_residual_boundary() -> None:
    allowed = 101_001
    entries, _ = build_semantic_alignment_plan(
        [
            target(
                production_phase_nanos=200_000,
                allowed_residual_nanos=allowed,
            )
        ],
        [segment(reference_phase_nanos=200_000 + allowed)],
    )
    assert entries[0].status == "mapped"
    assert entries[0].signed_residual_nanos == allowed


def test_one_nanosecond_outside_allowed_residual() -> None:
    allowed = 101_001
    entries, report = build_semantic_alignment_plan(
        [
            target(
                production_phase_nanos=200_000,
                allowed_residual_nanos=allowed,
            )
        ],
        [segment(reference_phase_nanos=200_000 + allowed + 1)],
    )
    assert entries[0].status == "outside_representational_precision"
    assert report["all_targets_mapped_once"] is False


def test_half_period_ambiguity() -> None:
    entries, _ = build_semantic_alignment_plan(
        [target(allowed_residual_nanos=NATIVE_PERIOD_NANOS)],
        [segment(reference_phase_nanos=NATIVE_PERIOD_NANOS // 2)],
    )
    assert entries[0].status == "half_period_ambiguous"


def test_wrong_rate_or_resampling_factor() -> None:
    with pytest.raises(StageTwoError, match="unsupported rate"):
        build_semantic_alignment_plan(
            [target()],
            [segment(sample_period_nanos=OUTPUT_PERIOD_NANOS)],
        )

    frame, channel = timing_channel()
    timing = cast(legacy.JsonObject, channel["semantic_alignment_timing"])
    timing["output_to_native_index_factor"] = 3
    with pytest.raises(StageTwoError, match="timing identity"):
        _target_timing(frame, channel, STATION, INTERVAL, 0)


def test_duplicate_reference_candidate() -> None:
    entries, report = build_semantic_alignment_plan(
        [target()], [segment("segment-a"), segment("segment-b")]
    )
    assert entries[0].status == "ambiguous_reference_candidates"
    assert report["all_targets_mapped_once"] is False


def test_gap_and_discontinuous_segment_locality() -> None:
    targets = [target(9), target(10), target(15)]
    segments = [
        segment("before-gap", sample_count=20),
        segment("after-gap", start_offset_samples=30, sample_count=70),
    ]
    entries, _ = build_semantic_alignment_plan(targets, segments)
    assert [entry.status for entry in entries] == [
        "mapped",
        "missing_reference_candidate",
        "mapped",
    ]
    assert entries[0].reference_segment_index == 18
    assert entries[2].reference_segment_index == 0


def test_window_boundary_and_first_last_sample() -> None:
    entries, report = build_semantic_alignment_plan(
        [target(0), target(49)], [segment(sample_count=99)]
    )
    assert [entry.reference_segment_index for entry in entries] == [0, 98]
    assert report["all_targets_mapped_once"] is True


def test_record_packetization_and_input_permutation_invariance(
    tmp_path: Path,
) -> None:
    data = np.arange(400, dtype=np.int32)
    trace = Trace(data=data)
    trace.stats.network = "XX"
    trace.stats.station = "TEST"
    trace.stats.location = ""
    trace.stats.channel = "HHZ"
    trace.stats.sampling_rate = 100.0
    trace.stats.starttime = UTCDateTime(ns=WINDOW_START)
    first = tmp_path / "first.mseed"
    second = tmp_path / "second.mseed"
    trace.write(str(first), format="MSEED", reclen=256)
    trace.write(str(second), format="MSEED", reclen=512)

    def metadata(path: Path) -> list[ReferenceGridSegment]:
        headers = _read_reference_metadata(
            path,
            FDSN,
            INTERVAL,
            HASH64,
            WINDOW_START,
            WINDOW_START + 4 * WINDOW_NANOS,
        )
        decoded = [
            work.metadata
            for work in _read_reference_work(
                path,
                FDSN,
                INTERVAL,
                HASH64,
                WINDOW_START,
                WINDOW_START + 4 * WINDOW_NANOS,
            )
        ]
        assert headers == decoded
        return headers

    first_segments = metadata(first)
    second_segments = metadata(second)
    assert [asdict(value) for value in first_segments] == [
        asdict(value) for value in second_segments
    ]
    targets = [target(0), target(10), target(49)]
    _, first_report = build_semantic_alignment_plan(targets, first_segments)
    _, second_report = build_semantic_alignment_plan(
        list(reversed(targets)), list(reversed(second_segments))
    )
    assert first_report["plan_sha256"] == second_report["plan_sha256"]


def test_header_plan_keeps_unequal_overlaps_ambiguous(tmp_path: Path) -> None:
    def segment_topology(
        name: str, second_values: np.ndarray
    ) -> list[ReferenceGridSegment]:
        first = Trace(data=np.arange(200, dtype=np.int32))
        second = Trace(data=second_values)
        for trace, start in (
            (first, WINDOW_START),
            (second, WINDOW_START + WINDOW_NANOS),
        ):
            trace.stats.network = "XX"
            trace.stats.station = "TEST"
            trace.stats.location = ""
            trace.stats.channel = "HHZ"
            trace.stats.sampling_rate = 100.0
            trace.stats.starttime = UTCDateTime(ns=start)
        path = tmp_path / name
        Stream(traces=[first, second]).write(str(path), format="MSEED", reclen=256)

        headers = _read_reference_metadata(
            path,
            FDSN,
            INTERVAL,
            HASH64,
            WINDOW_START,
            WINDOW_START + 3 * WINDOW_NANOS,
        )
        decoded = [
            work.metadata
            for work in _read_reference_work(
                path,
                FDSN,
                INTERVAL,
                HASH64,
                WINDOW_START,
                WINDOW_START + 3 * WINDOW_NANOS,
            )
        ]
        assert headers == decoded
        assert len(headers) == 2
        return headers

    equal = segment_topology("equal-overlap.mseed", np.arange(100, 300, dtype=np.int32))
    unequal = segment_topology(
        "unequal-overlap.mseed", np.arange(100, 300, dtype=np.int32) + 10_000
    )
    assert equal == unequal

    overlap_target = replace(
        target(),
        window_index=WINDOW_INDEX + 1,
        production_timestamp=WINDOW_START + WINDOW_NANOS,
    )
    _, equal_report = build_semantic_alignment_plan([overlap_target], equal)
    entries, report = build_semantic_alignment_plan([overlap_target], unequal)
    assert entries[0].status == "ambiguous_reference_candidates"
    assert report["all_targets_mapped_once"] is False
    assert report["plan_sha256"] == equal_report["plan_sha256"]


def test_frame_scoped_phase_and_precision_change() -> None:
    first_frame, first_channel = timing_channel(
        selected_phase_nanos=100_000,
        observed_residual_nanos=1_000,
    )
    second_frame, second_channel = timing_channel(
        window_index=WINDOW_INDEX + 1,
        selected_phase_nanos=300_000,
        observed_residual_nanos=-1,
        observed_precision="mini_seed3_nanosecond",
    )
    first = _target_timing(first_frame, first_channel, STATION, INTERVAL, 0)
    second = _target_timing(second_frame, second_channel, STATION, INTERVAL, 0)
    assert first.production_timestamp == WINDOW_START + 100_000
    assert first.allowed_residual_nanos == 101_001
    assert second.production_timestamp == WINDOW_START + WINDOW_NANOS + 300_000
    assert second.allowed_residual_nanos == 100_002


def test_amplitude_mutation_leaves_alignment_plan_hash_unchanged() -> None:
    values = np.arange(100, dtype=np.float64)
    targets = [target(0), target(10), target(49)]
    segments = [segment()]
    _, before = build_semantic_alignment_plan(targets, segments)
    values[:] = values[::-1] * -17.0
    _, after = build_semantic_alignment_plan(targets, segments)
    assert before["plan_sha256"] == after["plan_sha256"]
    assert after["waveform_amplitudes_used_to_build_plan"] is False


def test_old_exact_join_identity_remains_immutable() -> None:
    assert legacy.PRODUCTION_SCHEMA == "eew.gate-a-event-rich-stage-2-production/7"
    assert (
        legacy.PRODUCTION_EXPORTER_IDENTITY
        == "eew-core/event-rich-gate-a-stage-2-production-export/7"
    )
    assert PRODUCTION_SCHEMA.endswith("/8")
    assert (
        PRODUCTION_EXPORTER_IDENTITY
        == "eew-core/exp0009-semantic-gate-a-stage-2-production-export/1"
    )
    assert RESULT_SCHEMA.endswith("/8")
    assert EVALUATOR_IDENTITY == "eew-reference/exp0009-semantic-gate-a-stage-2/1"
    values = np.asarray([1.0, 2.0], dtype=np.float64)
    assert (
        legacy._select_exact_reference_timestamps(
            values, WINDOW_START + 1, {WINDOW_START}
        )
        == {}
    )


def test_atomic_no_clobber_and_artifact_cap_failure(tmp_path: Path) -> None:
    output = tmp_path / "private" / "result.json"
    legacy._atomic_write_new(output, b"first")
    with pytest.raises(StageTwoError, match="overwrite"):
        legacy._atomic_write_new(output, b"second")
    assert output.read_bytes() == b"first"

    semantic: legacy.JsonObject = {"schema_version": RESULT_SCHEMA, "metric": 1}
    legacy_result = copy.deepcopy(semantic)
    semantic_bytes = legacy._encode_result_with_budget(
        semantic,
        100,
        200,
        deterministic_hash_domain=RESULT_HASH_DOMAIN,
    )
    legacy_bytes = legacy._encode_result_with_budget(legacy_result, 100, 200)
    assert semantic_bytes != legacy_bytes
    with pytest.raises(StageTwoError, match="combined Stage-2"):
        legacy._encode_result_with_budget(
            {"schema_version": RESULT_SCHEMA},
            legacy.MAX_OUTPUT_BYTES,
            0,
            deterministic_hash_domain=RESULT_HASH_DOMAIN,
        )


def test_cross_stream_segment_cannot_map() -> None:
    entries, _ = build_semantic_alignment_plan(
        [target()], [replace(segment(), fdsn="YY.OTHER.--.HHZ")]
    )
    assert entries[0].status == "missing_reference_candidate"


def test_precondition_failure_is_typed_without_reference_access() -> None:
    entries, _ = build_semantic_alignment_plan(
        [target(precondition_failure="source_timing_rejected_sample_rate_mismatch")],
        [segment()],
    )
    assert entries[0].status == "source_timing_rejected_sample_rate_mismatch"
    assert entries[0].reference_timestamp is None


def test_mapping_completeness_is_a_scientific_verdict_precondition() -> None:
    response: legacy.JsonObject = {"stream": {"verdict": "fail"}}
    natural: legacy.JsonObject = {"station": {"verdict": "pass"}}
    assert (
        _scientific_verdict(
            response,
            natural,
            {"all_targets_mapped_once": False},
        )
        == "insufficient_evidence"
    )
    assert (
        _scientific_verdict(
            response,
            natural,
            {"all_targets_mapped_once": True},
        )
        == "fail"
    )


def test_mapping_evidence_encoding_retains_resource_headroom() -> None:
    base_entry = build_semantic_alignment_plan([target()], [segment()])[0][0]
    entries = [
        replace(
            base_entry,
            window_index=WINDOW_INDEX + index // 50,
            output_index=index % 50,
            native_index=2 * (index % 50),
            production_timestamp=WINDOW_START + index * OUTPUT_PERIOD_NANOS,
            reference_segment_index=index,
            reference_timestamp=WINDOW_START + index * OUTPUT_PERIOD_NANOS,
        )
        for index in range(1_000)
    ]
    evidence = _mapping_evidence(entries)
    encoded = json.dumps(evidence, indent=2, sort_keys=True).encode()
    assert len(encoded) <= 100 * len(entries) + 4_096
    assert "rows" not in evidence
    assert evidence["row_encoding"] == "canonical-json-array-string/1"


def test_semantic_targets_use_each_streams_station_candidate_set() -> None:
    pasc_fdsn = "XX.OTHER.--.HHZ"
    gsc_frame, gsc_channel = timing_channel()
    pasc_frame, pasc_channel = timing_channel(window_index=WINDOW_INDEX + 1)
    gsc_channel["validity"] = {"valid_from_output_sample_index": 0}
    pasc_channel["fdsn"] = pasc_fdsn
    pasc_channel["validity"] = {"valid_from_output_sample_index": 0}
    gsc_frame["channels"] = [gsc_channel]
    pasc_frame["channels"] = [pasc_channel]
    gsc_timestamp = cast(int, gsc_channel["output_start_utc"])
    pasc_timestamp = cast(int, pasc_channel["output_start_utc"])
    configuration: legacy.JsonObject = {
        "stations": [
            {"station_id": "GSC", "streams": [{"fdsn": FDSN}]},
            {"station_id": "PASC", "streams": [{"fdsn": pasc_fdsn}]},
        ]
    }
    production = {
        "GSC": legacy.ProductionStation(
            timestamps=[gsc_timestamp],
            interval_by_timestamp={gsc_timestamp: INTERVAL},
            channels={},
            canonical={},
            expected_candidate_samples=1,
            reset_windows=[],
        ),
        "PASC": legacy.ProductionStation(
            timestamps=[pasc_timestamp],
            interval_by_timestamp={pasc_timestamp: INTERVAL},
            channels={},
            canonical={},
            expected_candidate_samples=1,
            reset_windows=[],
        ),
    }
    result = semantic_targets(
        {"intervals": [{"interval_id": INTERVAL, "frames": [gsc_frame, pasc_frame]}]},
        configuration,
        production,
    )
    assert [value.production_timestamp for value in result[FDSN]] == [gsc_timestamp]
    assert [value.production_timestamp for value in result[pasc_fdsn]] == [
        pasc_timestamp
    ]


def test_semantic_targets_use_only_the_frozen_valid_suffix() -> None:
    frame, channel = timing_channel()
    channel["values"] = [0.0] * 5
    channel["validity"] = {"valid_from_output_sample_index": 3}
    frame["channels"] = [channel]
    output_start = cast(int, channel["output_start_utc"])
    candidate_timestamps = [
        output_start + index * OUTPUT_PERIOD_NANOS for index in range(3, 5)
    ]
    production = {
        STATION: legacy.ProductionStation(
            timestamps=candidate_timestamps,
            interval_by_timestamp={
                timestamp: INTERVAL for timestamp in candidate_timestamps
            },
            channels={},
            canonical={},
            expected_candidate_samples=2,
            reset_windows=[],
        )
    }
    result = semantic_targets(
        {"intervals": [{"interval_id": INTERVAL, "frames": [frame]}]},
        {"stations": [{"station_id": STATION, "streams": [{"fdsn": FDSN}]}]},
        production,
    )
    assert [value.output_index for value in result[FDSN]] == [3, 4]
    assert list(
        _valid_output_indices({"validity": {"valid_from_output_sample_index": 3}}, 5)
    ) == [3, 4]
    assert not list(
        _valid_output_indices({"validity": {"valid_from_output_sample_index": None}}, 5)
    )
    with pytest.raises(StageTwoError, match="outside its values"):
        _valid_output_indices({"validity": {"valid_from_output_sample_index": -1}}, 5)
