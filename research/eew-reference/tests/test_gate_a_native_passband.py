"""Synthetic and mutation tests for the public typed native-passband harness."""

from __future__ import annotations

import copy
import json
import math
from pathlib import Path
from types import SimpleNamespace

import numpy as np
import pytest
from scipy import signal  # type: ignore[import-untyped]

from eew_reference import gate_a_native_passband as native

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
TYPED_FIXTURE = (
    REPOSITORY_ROOT
    / "tests"
    / "fixtures"
    / "scipy-typed-native-passband"
    / "v1"
    / "end_to_end_reference.json"
)


def _exp0013_registration() -> native.JsonObject:
    return {
        "schema_version": native.EXP0013_REGISTRATION_SCHEMA,
        "experiment_id": "EXP-0013",
        "status": native.EXP0013_REGISTRATION_STATUS,
        "durable_decision": {
            "id": "ADR-0076",
            "sha256": native.EXP0013_ADR_SHA256,
        },
        "predecessor": {
            "experiment_id": "EXP-0012",
            "disposition": "terminal_insufficient_evidence_unit_contract_unsatisfied",
            "attempt_report_sha256": native.EXP0013_ATTEMPT_REPORT_SHA256,
            "production_artifact_created": False,
            "natural_metrics_reached": False,
            "same_experiment_retry_authorized": False,
            "registration_correction_authorized": False,
            "single_stream_narrowing_authorized": False,
            "value_free_plan_or_partial_artifact_reuse_authorized": False,
        },
        "new_strategy": {
            "identity": (
                "typed-native-100hz-vertical-scalar-sensitivity-causal-passband/1"
            ),
            "stream_unit_contract": [
                {
                    "fdsn": "CI.GSC.--.HNZ",
                    "stationxml_input_unit": "M/S**2",
                    "stationxml_output_unit": "COUNTS",
                    "typed_quantity": "acceleration",
                },
                {
                    "fdsn": "CI.PASC.00.HHZ",
                    "stationxml_input_unit": "M/S",
                    "stationxml_output_unit": "COUNTS",
                    "typed_quantity": "velocity",
                },
            ],
            "same_unit_required_across_streams": False,
            "implicit_unit_conversion": False,
            "cross_unit_amplitude_pooling": False,
            "shared_cross_unit_filter_or_normalization_state": False,
            "both_registered_streams_must_pass": True,
            "single_stream_or_single_instrument_pass_is_sufficient": False,
        },
        "public_pre_access_contract": {
            "must_merge_and_pass_before_new_private_access": True,
            "provider_data": False,
            "fixture_path": (
                "tests/fixtures/scipy-typed-native-passband/v1/"
                "end_to_end_reference.json"
            ),
            "schema_version": "eew.scipy-typed-native-passband-contract/1",
            "required_station_classes": [
                "M/S**2_to_COUNTS_strong_motion_vertical",
                "M/S_to_COUNTS_broadband_vertical",
            ],
            "claims_natural_waveform_suitability": False,
            "claims_gate_a_or_c1_pass": False,
        },
        "data_and_splits": {
            "receipt_sha256": native.RECEIPT_SHA256,
            "run_configuration_sha256": native.CONFIGURATION_SHA256,
            "days": list(native.REGISTERED_DAYS),
            "streams": [
                {"fdsn": "CI.GSC.--.HNZ", "typed_quantity": "acceleration"},
                {"fdsn": "CI.PASC.00.HHZ", "typed_quantity": "velocity"},
            ],
            "new_provider_listing_request_download_substitution_or_expansion": False,
            (
                "prior_EXP_0012_plan_export_result_plot_or_partial_artifact_may_"
                "be_opened_or_reused"
            ): False,
        },
        "schemas_and_commands_to_implement": {
            "plan_schema": native.EXP0013_PLAN_SCHEMA,
            "planner_identity": native.EXP0013_PLAN_IDENTITY,
            "production_schema": native.EXP0013_PRODUCTION_SCHEMA,
            "exporter_identity": native.EXP0013_PRODUCTION_IDENTITY,
            "evaluation_schema": native.EXP0013_RESULT_SCHEMA,
            "evaluator_identity": native.EXP0013_EVALUATOR_IDENTITY,
            "review_aid_schema": "eew.exp0013-typed-native-passband-review-aid/1",
            "legacy_EXP_0012_reader_and_failure_evidence_preserved": True,
        },
        "production_representation": {
            "sample_rate_hz": 100.0,
            "high_pass": {"order": 2, "cutoff_hz": 0.5},
            "low_pass": {"order": 2, "cutoff_hz": 20.0},
            "warmup_samples": 150,
            "lookahead_samples": 0,
            "state_partition": (
                "exact_stream_and_metadata_epoch_never_shared_between_units"
            ),
            "response_removed": False,
            "mean_removal": False,
            "time_or_frequency_taper": False,
            "full_response_inverse": False,
            "integration": False,
            "differentiation": False,
            "unit_coercion": False,
            "resampling": False,
            "interpolation": False,
            "orientation": False,
            "fitted_shift": False,
            "timestamp_relabeling": False,
            "component_fallback": False,
        },
        "frozen_metrics_and_tolerances": {
            "natural_output_per_stream_same_unit_only": {
                "reference_rms_floor": 1.0e-20,
                "normalized_rmse_maximum": 1.0e-9,
                "rms_ratio": [0.999999999, 1.000000001],
                "absolute_peak_ratio": [0.999999999, 1.000000001],
                "zero_lag_pearson_minimum": 0.999999999999,
                "cross_correlation_lags": [-2, -1, 0, 1, 2],
                "best_lag": 0,
                "all_limits_required_for_both_streams": True,
                "cross_unit_numerical_comparison": False,
            }
        },
        "real_record_review": {
            "selection_must_not_use_production_reference_disagreement": True,
            "catalog_context": (
                "all_three_predeclared_EXP_0008_event_intervals_at_both_stations"
            ),
            "instrument_and_unit_classes": (
                "GSC_strong_motion_acceleration_and_PASC_broadband_velocity_"
                "both_required"
            ),
            "continuity": (
                "every_vertical_stream_reset_plus_its_first_post_warmup_"
                "recovery_interval"
            ),
            "reviewer_blind_to_candidate_name": True,
        },
        "resource_and_execution_boundary": {
            "maximum_total_private_artifact_bytes": 134_217_728,
            "maximum_value_free_plan_bytes": 16_777_216,
            "network_access_during_execution": False,
            "fresh_verified_empty_no_clobber_parent_required": True,
            "partial_output_inspection": False,
            "value_free_planner_invocations_per_bound_attempt": 1,
            "production_export_invocations_per_bound_attempt": 1,
            "offline_evaluator_invocations_per_bound_attempt": 1,
        },
        "claim_limits": {
            "acceleration_velocity_equivalence": False,
            "cross_unit_amplitude_comparison": False,
            "warning_capability": False,
        },
    }


def _registration() -> native.JsonObject:
    false_representation = {
        name: False
        for name in (
            "response_removed",
            "mean_removal",
            "time_taper",
            "frequency_taper",
            "full_response_inverse",
            "resampling",
            "interpolation",
            "orientation",
            "fitted_shift",
            "timestamp_relabeling",
            "component_fallback",
        )
    }
    return {
        "schema_version": native.REGISTRATION_SCHEMA,
        "experiment_id": "EXP-0012",
        "status": native.REGISTRATION_STATUS,
        "durable_decision": {"id": "ADR-0075", "sha256": native.ADR_SHA256},
        "new_strategy": {
            "identity": "native-100hz-vertical-scalar-sensitivity-causal-passband/1",
            "both_registered_streams_must_pass": True,
            "single_stream_or_single_instrument_pass_is_sufficient": False,
        },
        "public_cross_language_contract": {
            "schema_version": "eew.scipy-sensitivity-passband-contract/1",
            "fixture_sha256": (
                "81fa86db65c7681192ccd8b1ea5e06a322e46ed58e43bb0e6f2af940cadd2927"
            ),
            "implementation_commit": "c5e8e12d471db11502c5e8c480abab2d3c63a1be",
            "tree": "d64ab9ef48fc16d9f77065313fd3c6406a1f29ff",
            "claims_natural_waveform_suitability": False,
            "claims_gate_a_or_c1_pass": False,
        },
        "data_and_splits": {
            "receipt_sha256": (
                "8322683c85aacc2711308d1e5b23e0e3cfa9ab43148f0264b0276bbdede89185"
            ),
            "run_configuration_sha256": (
                "6edd782110e7a11f3ea6b54f84838f897eb4cd6ce3f91bf61399824d886687cd"
            ),
            "days": list(native.REGISTERED_DAYS),
            "streams": [
                {"fdsn": "CI.GSC.--.HNZ"},
                {"fdsn": "CI.PASC.00.HHZ"},
            ],
            (
                "prior_derived_export_aggregate_plot_or_sealed_artifact_may_be_"
                "opened_or_reused"
            ): False,
        },
        "production_representation": {
            "sample_rate_hz": 100.0,
            "high_pass": {"order": 2, "cutoff_hz": 0.5},
            "low_pass": {"order": 2, "cutoff_hz": 20.0},
            "warmup_samples": 150,
            "lookahead_samples": 0,
            **false_representation,
        },
        "frozen_metrics_and_tolerances": {
            "natural_output": {
                "reference_rms_floor": 1.0e-20,
                "normalized_rmse_maximum": 1.0e-9,
                "rms_ratio": [0.999999999, 1.000000001],
                "absolute_peak_ratio": [0.999999999, 1.000000001],
                "zero_lag_pearson_minimum": 0.999999999999,
                "cross_correlation_lags": [-2, -1, 0, 1, 2],
                "best_lag": 0,
                "all_limits_required_for_both_streams": True,
            }
        },
        "real_record_review": {
            "selection_must_not_use_production_reference_disagreement": True,
            "quiet_noisy": (
                "lowest_and_highest_five_percent_trimmed_reference_output_RMS_"
                "eligible_60_second_interval_per_station_outside_all_registered_"
                "catalog_contexts"
            ),
            "catalog_context": (
                "all_three_predeclared_EXP_0008_event_intervals_at_both_stations"
            ),
            "instrument_classes": (
                "GSC_strong_motion_vertical_and_PASC_broadband_vertical_both_required"
            ),
            "continuity": (
                "every_vertical_stream_reset_plus_its_first_post_warmup_"
                "recovery_interval"
            ),
            "reviewer_blind_to_candidate_name": True,
        },
        "resource_and_execution_boundary": {
            "maximum_total_private_artifact_bytes": 134_217_728,
            "network_access_during_execution": False,
            "fresh_verified_empty_no_clobber_parent_required": True,
            "partial_output_inspection": False,
            "production_export_invocations_per_bound_attempt": 1,
            "offline_evaluator_invocations_per_bound_attempt": 1,
        },
        "claim_limits": {"warning_capability": False},
    }


def _review_inputs() -> tuple[native.JsonObject, native.JsonObject]:
    interval_ids = ["quiet-a", "quiet-b", "event-a", "event-b", "event-c"]
    intervals = [
        {
            "interval_id": interval_id,
            "start_unix_nanos": index * native.REVIEW_WINDOW_NANOS,
            "end_exclusive_unix_nanos": (index + 1) * native.REVIEW_WINDOW_NANOS,
        }
        for index, interval_id in enumerate(interval_ids)
    ]
    contexts = [
        {
            "interval_id": interval_id,
            "event_id": f"event-{ordinal}",
            "origin_utc": f"2017-01-0{ordinal}T00:00:00Z",
            "magnitude": 3.0 + ordinal / 10,
            "distance_km_by_station": {"GSC": 20.0 + ordinal, "PASC": 40.0},
        }
        for ordinal, interval_id in enumerate(interval_ids[2:], start=1)
    ]
    return (
        {
            "non_catalog_interval_ids": interval_ids[:2],
            "catalog_contexts": contexts,
            "required_morphologies": ["impulsive", "emergent"],
        },
        {"intervals": intervals},
    )


def _comparison(
    station_id: str, fdsn: str, physical_unit: str = "M/S"
) -> native.StreamComparison:
    values: list[np.ndarray[tuple[int], np.dtype[np.float64]]] = []
    timestamps: list[np.ndarray[tuple[int], np.dtype[np.int64]]] = []
    interval_ids: list[str] = []
    review_frames: list[native.JsonObject] = []
    for index, interval_id in enumerate(
        ("quiet-a", "quiet-b", "event-a", "event-b", "event-c")
    ):
        start = index * native.REVIEW_WINDOW_NANOS
        time = (
            start + np.arange(native.REVIEW_WINDOW_SAMPLES) * native.SAMPLE_PERIOD_NANOS
        )
        values.append(
            (index + 1)
            * np.sin(np.arange(native.REVIEW_WINDOW_SAMPLES) / 31.0).astype(np.float64)
        )
        timestamps.append(time.astype(np.int64))
        interval_ids.extend([interval_id] * native.REVIEW_WINDOW_SAMPLES)
        review_frames.append(
            {
                "interval_id": interval_id,
                "window_start_unix_nanos": start,
                "window_end_exclusive_unix_nanos": start + 1_000_000_000,
                "emission_reason": "end_of_input",
                "component_eligibility": "eligible",
                "component_quality_reasons": [],
                "health": {
                    "station_health": {"level": "healthy"},
                    "channel": {"level": "healthy"},
                },
                "continuity": {"state": "first_observed"},
                "validity": {"valid_from_sample_index": 0},
            }
        )
    reference = np.concatenate(values)
    time = np.concatenate(timestamps)
    valid = np.ones(reference.size, dtype=np.bool_)
    scalar = reference / 10.0
    return native.StreamComparison(
        station_id=station_id,
        fdsn=fdsn,
        physical_unit=physical_unit,
        production=reference,
        reference=reference,
        scalar_production=scalar,
        scalar_reference=scalar,
        timestamps=time,
        raw_values=reference * 100.0,
        all_production=reference,
        all_reference=reference,
        all_scalar_production=scalar,
        all_scalar_reference=scalar,
        all_timestamps=time,
        all_raw_values=reference * 100.0,
        all_valid=valid,
        all_sensitivity_values=np.full(reference.size, 10.0),
        all_sensitivity_frequencies_hz=np.full(reference.size, 1.0),
        all_interval_ids=tuple(interval_ids),
        review_frames=tuple(review_frames),
    )


def test_registration_and_production_mutations_fail_closed() -> None:
    registration = _registration()
    native.validate_registration(registration)
    changed = copy.deepcopy(registration)
    changed["production_representation"]["resampling"] = True
    with pytest.raises(native.NativePassbandError, match="representation"):
        native.validate_registration(changed)
    plan = {"record_rows_sha256": "a" * 64}
    production: native.JsonObject = {
        "schema_version": native.PRODUCTION_SCHEMA,
        "exporter_identity": native.PRODUCTION_IDENTITY,
        "evidence_class": native.EVIDENCE_CLASS,
        "qualification": "synthetic test only",
        "exp0012_registration_sha256": native.REGISTRATION_SHA256,
        "configuration_sha256": "b" * 64,
        "plan_sha256": "c" * 64,
        "plan_record_rows_sha256": "a" * 64,
        "native_sample_rate_hz": 100,
        "high_pass_hz": 0.5,
        "low_pass_hz": 20.0,
        "order_per_section": 2,
        "warmup_samples": 150,
        "lookahead_samples": 0,
        "response_removed": False,
        "resampled": False,
        "orientation_applied": False,
        "streams": [],
        "corpus": {
            "provider_id": "scedc-pds",
            "archive_endpoint_id": "scedc-pds",
            "source_terms_id": "scedc-aws-direct-grant/2026-08-16",
            "acquisition_receipt_schema": "synthetic",
            "acquisition_receipt_sha256": native.RECEIPT_SHA256,
            "manifest_sha256": "e" * 64,
            "plan_id": "synthetic",
            "object_payloads_retained": True,
            "payloads_public_redistribution_authorized": False,
        },
        "claim_limits": {
            "raw_provider_values_retained": False,
            "derived_scalar_and_passband_values_retained": True,
            "public_redistribution_authorized": False,
            "response_removed": False,
            "broadband_physical_accuracy": False,
            "detector_threshold_tuning": False,
            "detector_or_picker_selection": False,
            "protected_comparison": False,
            "captured_or_modeled_latency": False,
            "warning_time": False,
            "warning_capability": False,
            "operational_qualification": False,
        },
        "deterministic_summary_sha256": "d" * 64,
    }
    native._validate_production(production, "b" * 64, "c" * 64, plan)
    production["response_removed"] = True
    with pytest.raises(native.NativePassbandError, match="representation"):
        native._validate_production(production, "b" * 64, "c" * 64, plan)

    typed_production = copy.deepcopy(production)
    typed_production["response_removed"] = False
    typed_production["schema_version"] = native.EXP0013_PRODUCTION_SCHEMA
    typed_production["exporter_identity"] = native.EXP0013_PRODUCTION_IDENTITY
    typed_production.pop("exp0012_registration_sha256")
    typed_production["exp0013_registration_sha256"] = native.EXP0013_REGISTRATION_SHA256
    typed_production["claim_limits"]["acceleration_velocity_equivalence"] = False
    typed_production["claim_limits"]["cross_unit_amplitude_comparison"] = False
    native._validate_production(
        typed_production, "b" * 64, "c" * 64, plan, native.EXP0013_SPEC
    )
    typed_production["claim_limits"].pop("cross_unit_amplitude_comparison")
    with pytest.raises(RuntimeError, match="fields changed"):
        native._validate_production(
            typed_production, "b" * 64, "c" * 64, plan, native.EXP0013_SPEC
        )


def test_exp0013_registration_and_independent_unit_mutations_fail_closed() -> None:
    registration = _exp0013_registration()
    native.validate_registration(registration, native.EXP0013_SPEC)
    wrong_unit = copy.deepcopy(registration)
    wrong_unit["new_strategy"]["stream_unit_contract"][0]["stationxml_input_unit"] = (
        "M/S"
    )
    with pytest.raises(native.NativePassbandError, match="unit boundary"):
        native.validate_registration(wrong_unit, native.EXP0013_SPEC)
    pooling = copy.deepcopy(registration)
    pooling["new_strategy"]["cross_unit_amplitude_pooling"] = True
    with pytest.raises(native.NativePassbandError, match="unit boundary"):
        native.validate_registration(pooling, native.EXP0013_SPEC)

    def inventory(input_unit: str, output_unit: str = "COUNTS") -> SimpleNamespace:
        sensitivity = SimpleNamespace(
            value=2000.0,
            frequency=1.0,
            input_units=input_unit,
            output_units=output_unit,
        )
        return SimpleNamespace(
            get_response=lambda _fdsn, _at: SimpleNamespace(
                instrument_sensitivity=sensitivity
            )
        )

    assert native._sensitivity(
        inventory("M/S**2"),
        "CI.GSC.--.HNZ",
        0,
        native.EXP0013_SPEC,
    ) == (2000.0, 1.0, "M/S**2")
    assert native._sensitivity(
        inventory("M/S"),
        "CI.PASC.00.HHZ",
        0,
        native.EXP0013_SPEC,
    ) == (2000.0, 1.0, "M/S")
    with pytest.raises(native.NativePassbandError, match="unsupported"):
        native._sensitivity(
            inventory("M/S"),
            "CI.GSC.--.HNZ",
            0,
            native.EXP0013_SPEC,
        )
    with pytest.raises(native.NativePassbandError, match="unsupported"):
        native._sensitivity(
            inventory("M/S**2"),
            "CI.PASC.00.HHZ",
            0,
            native.EXP0013_SPEC,
        )
    with pytest.raises(native.NativePassbandError, match="unsupported"):
        native._sensitivity(
            inventory("M/S**2", "V"),
            "CI.GSC.--.HNZ",
            0,
            native.EXP0013_SPEC,
        )


def test_compact_owner_and_comparison_ranges_are_exact() -> None:
    frame: native.JsonObject = {
        "owner_runs": [
            {
                "frame_first_index": 0,
                "count": 3,
                "record_sha256": "a" * 64,
                "archive_record_ordinal": 7,
                "source_first_sample_index": 4,
                "source_first_timestamp_utc": 1_000_000_000,
                "component_grid_first_timestamp_utc": 999_999_999,
                "signed_component_grid_residual_nanos": 1,
                "timing_precision_basis": "mini_seed2_blockette1001",
                "timing_quantum_nanos": 1_000,
            }
        ],
        "comparison_ranges": [{"first_index": 1, "count": 2}],
    }
    owners = native._expand_owner_runs(frame, 3)
    assert [item["source_sample_index"] for item in owners] == [4, 5, 6]
    assert native._expand_comparison_ranges(frame, 3) == [1, 2]
    frame["owner_runs"][0]["frame_first_index"] = 1
    with pytest.raises(native.NativePassbandError, match="cover"):
        native._expand_owner_runs(frame, 3)


def test_plan_hash_candidate_boundary_and_natural_metrics_are_frozen() -> None:
    row = {
        "station_id": "GSC",
        "interval_id": "one",
        "fdsn": "CI.GSC.--.HNZ",
        "object_content_sha256": "a" * 64,
        "archive_record_ordinal": 0,
        "record_sha256": "b" * 64,
        "record_start_unix_nanos": 0,
        "sample_count": 151,
        "timing_precision_basis": "mini_seed3_nanosecond",
        "timing_quantum_nanos": 1,
        "segment_index": 0,
        "segment_sample_offset": 0,
    }
    first = native._hash_rows([row])
    changed = {**row, "segment_sample_offset": 1}
    assert native._hash_rows([changed]) != first
    assert native._hash_rows([row], native.EXP0013_SPEC) != first
    configuration = {
        "intervals": [
            {
                "interval_id": "one",
                "start_unix_nanos": 0,
                "end_exclusive_unix_nanos": 151 * native.SAMPLE_PERIOD_NANOS,
            }
        ]
    }
    assert native._candidate_counts([row], configuration) == {"CI.GSC.--.HNZ": 1}
    reference = np.linspace(-1.0, 1.0, native.SAMPLE_FLOOR)
    assert native._metric(reference.copy(), reference)["verdict"] == "pass"
    failed = reference.copy()
    failed[100] += 1.0e-5
    assert native._metric(failed, reference)["verdict"] == "fail"
    assert native._metric(reference[:100], reference[:100])["verdict"] == (
        "insufficient_evidence"
    )


def test_project_authored_typed_fixture_reaches_metric_boundary() -> None:
    fixture = json.loads(TYPED_FIXTURE.read_text(encoding="utf-8"))
    sections = np.asarray(fixture["sos"], dtype=np.float64)
    assert float(np.max(np.abs(sections - native._sections()))) <= 5.0e-15
    observed_units: set[str] = set()
    for station in fixture["stations"]:
        representation = station["representation"]
        observed_units.add(representation["stationxml_input_unit"])
        counts = np.asarray(station["continuous"]["raw_counts"], dtype=np.int32)
        scalar = counts.astype(np.float64) / float(
            representation["instrument_sensitivity_value"]
        )
        expected_scalar = np.asarray(
            station["continuous"]["scalar_values"], dtype=np.float64
        )
        assert np.array_equal(scalar, expected_scalar)
        filtered = np.asarray(signal.sosfilt(sections, scalar), dtype=np.float64)
        expected_filtered = np.asarray(
            station["continuous"]["output"], dtype=np.float64
        )
        assert float(np.max(np.abs(filtered - expected_filtered))) <= 5.0e-13
        repeat_count = math.ceil(native.SAMPLE_FLOOR / expected_filtered.size)
        metric_input = np.tile(expected_filtered, repeat_count)[: native.SAMPLE_FLOOR]
        assert native._metric(metric_input.copy(), metric_input)["verdict"] == "pass"
        changed = metric_input.copy()
        changed[100] += 1.0e-5
        assert native._metric(changed, metric_input)["verdict"] == "fail"
    assert observed_units == {"M/S", "M/S**2"}


def test_structured_component_quality_reasons_are_counted_by_stable_tag() -> None:
    reason: native.JsonObject = {
        "reason": "incomplete_sample_coverage",
        "canonical_source": "CI.GSC.--.HNZ",
        "covered": 40,
        "required": 100,
    }
    tag = native._component_quality_reason_tag(reason)
    assert tag == "incomplete_sample_coverage"

    comparison = _comparison("GSC", "CI.GSC.--.HNZ")
    comparison.review_frames[0]["component_quality_reasons"] = [tag]
    context = native._frame_context_summary(
        comparison, "quiet-a", 0, native.REVIEW_WINDOW_NANOS
    )
    assert context["component_quality_reason_counts"] == {
        "incomplete_sample_coverage": 1
    }

    changed = copy.deepcopy(reason)
    changed["unexpected"] = True
    with pytest.raises(RuntimeError, match="fields changed"):
        native._component_quality_reason_tag(changed)
    changed = copy.deepcopy(reason)
    changed["reason"] = "unknown"
    with pytest.raises(native.NativePassbandError, match="unsupported"):
        native._component_quality_reason_tag(changed)
    changed = copy.deepcopy(reason)
    changed["covered"] = -1
    with pytest.raises(native.NativePassbandError, match="nonnegative"):
        native._component_quality_reason_tag(changed)


def test_frozen_review_selection_covers_both_instruments_and_every_class() -> None:
    review, configuration = _review_inputs()
    comparisons = {
        "CI.GSC.--.HNZ": _comparison("GSC", "CI.GSC.--.HNZ"),
        "CI.PASC.00.HHZ": _comparison("PASC", "CI.PASC.00.HHZ"),
    }
    result = native._select_review_slices(review, configuration, comparisons)
    assert result["required_selection_status"] == "available"
    for station in result["by_station"].values():
        assert station["quiet"]["interval_id"] == "quiet-a"
        assert station["noisy"]["interval_id"] == "quiet-b"
        assert len(station["all_predeclared_catalog_contexts"]) == 3
        assert len(station["continuity_resets"]) == 5
    typed = {
        "CI.GSC.--.HNZ": _comparison("GSC", "CI.GSC.--.HNZ", "M/S**2"),
        "CI.PASC.00.HHZ": _comparison("PASC", "CI.PASC.00.HHZ", "M/S"),
    }
    typed_result = native._select_review_slices(
        review, configuration, typed, native.EXP0013_SPEC
    )
    assert typed_result["selection_identity"] == (
        "EXP-0013-frozen-typed-review-selection/1"
    )
    assert typed_result["by_station"]["GSC"]["physical_unit"] == "M/S**2"
    assert typed_result["by_station"]["PASC"]["physical_unit"] == "M/S"


def test_review_artifacts_are_no_clobber_atomic_and_budgeted(tmp_path: Path) -> None:
    review, configuration = _review_inputs()
    comparisons = {"CI.GSC.--.HNZ": _comparison("GSC", "CI.GSC.--.HNZ")}
    existing = tmp_path / "existing"
    existing.mkdir()
    with pytest.raises(native.NativePassbandError, match="no-clobber"):
        native._write_review_aids(existing, comparisons, review, configuration, 1_000)
    destination = tmp_path / "capped"
    with pytest.raises(native.NativePassbandError, match="budget"):
        native._write_review_aids(destination, comparisons, review, configuration, 1)
    assert not destination.exists()
    complete = tmp_path / "complete"
    result = native._write_review_aids(
        complete, comparisons, review, configuration, 64 * 1_048_576
    )
    assert complete.is_dir()
    assert result["artifact_count"] == 10
    assert all(
        item["reviewer_plot_is_candidate_name_blinded"] is True
        and (complete / item["relative_file"]).is_file()
        for item in result["artifacts"]
    )
    typed_complete = tmp_path / "typed-complete"
    typed_result = native._write_review_aids(
        typed_complete,
        {"CI.GSC.--.HNZ": _comparison("GSC", "CI.GSC.--.HNZ", "M/S**2")},
        review,
        configuration,
        64 * 1_048_576,
        native.EXP0013_SPEC,
    )
    assert typed_result["artifact_schema_version"] == (
        "eew.exp0013-typed-native-passband-review-aid/1"
    )
    assert {item["input_unit"] for item in typed_result["artifacts"]} == {"M/S**2"}
    parent = tmp_path / "fresh-parent"
    parent.mkdir()
    production = parent / "production.json"
    production.write_text("{}")
    native._require_evaluator_output_parent(
        production, parent / "diagnostics", parent / "result.json"
    )
    (parent / "unexpected").write_text("occupied")
    with pytest.raises(native.NativePassbandError, match="only the production"):
        native._require_evaluator_output_parent(
            production, parent / "diagnostics", parent / "result.json"
        )
