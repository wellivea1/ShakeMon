"""Synthetic and mutation tests for the public typed native-passband harness."""

from __future__ import annotations

import argparse
import copy
import hashlib
import json
import math
import os
import shutil
import subprocess
import sys
import warnings
from dataclasses import replace
from pathlib import Path
from types import SimpleNamespace
from typing import cast

import numpy as np
import obspy  # type: ignore[import-untyped]
import pytest
from obspy.core.inventory import Inventory  # type: ignore[import-untyped]
from scipy import signal  # type: ignore[import-untyped]

from eew_reference import gate_a_native_passband as native
from eew_reference import gate_a_stage_two as stage_two
from eew_reference.gate_a_stage_two import StageTwoError

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
TYPED_FIXTURE = (
    REPOSITORY_ROOT
    / "tests"
    / "fixtures"
    / "scipy-typed-native-passband"
    / "v1"
    / "end_to_end_reference.json"
)


@pytest.fixture(scope="session")
def adr0077_public_fixture(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """Generate the composed fixture through the actual Rust example once."""
    root = tmp_path_factory.mktemp("adr0077-public") / "bundle"
    subprocess.run(
        [
            "cargo",
            "run",
            "--locked",
            "-p",
            "eew-core",
            "--example",
            "gate_a_coverage",
            "--",
            "event-rich-adr0077-public-fixture",
            str(root),
        ],
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    return root


@pytest.fixture(scope="session")
def exp0014_profile_preflight(
    adr0077_public_fixture: Path, tmp_path_factory: pytest.TempPathFactory
) -> Path:
    """Run the Rust header-only profile gate over the composed public inputs."""
    parent = tmp_path_factory.mktemp("exp0014-profile-preflight")
    output = parent / "profile-preflight.json"
    configuration = adr0077_public_fixture / "configuration.json"
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0014_PROFILE_PREFLIGHT_PATH"] = str(output)
    subprocess.run(
        [
            "cargo",
            "run",
            "--locked",
            "-p",
            "eew-core",
            "--example",
            "gate_a_coverage",
            "--",
            "event-rich-exp0014-profile-preflight",
            str(adr0077_public_fixture / "inputs"),
            str(adr0077_public_fixture / "receipt.json"),
            str(configuration),
            hashlib.sha256(configuration.read_bytes()).hexdigest(),
            native.EXP0014_REGISTRATION_SHA256,
        ],
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    return output


def _copy_adr0077_fixture(source: Path, destination: Path) -> Path:
    shutil.copytree(source, destination)
    return destination


def _write_json(path: Path, value: native.JsonObject) -> None:
    path.write_text(
        json.dumps(value, indent=2, sort_keys=True, allow_nan=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )


def _refresh_adr0077_manifest_file(root: Path, relative_path: str) -> None:
    manifest_path = root / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    encoded = (root / relative_path).read_bytes()
    matches = [
        item for item in manifest["files"] if item["relative_path"] == relative_path
    ]
    assert len(matches) == 1
    matches[0]["bytes"] = len(encoded)
    matches[0]["sha256"] = hashlib.sha256(encoded).hexdigest()
    _write_json(manifest_path, manifest)


def _write_bound_adr0077_json(
    root: Path, relative_path: str, value: native.JsonObject
) -> None:
    _write_json(root / relative_path, value)
    _refresh_adr0077_manifest_file(root, relative_path)


def _write_bound_adr0077_admitted(root: Path, admitted: native.JsonObject) -> None:
    core = {
        key: value
        for key, value in admitted.items()
        if key != "deterministic_summary_sha256"
    }
    admitted["deterministic_summary_sha256"] = native._adr0077_admitted_summary(core)
    _write_bound_adr0077_json(root, "admitted-samples.json", admitted)


def _first_adr0077_frame(production: native.JsonObject) -> native.JsonObject:
    return cast(native.JsonObject, production["streams"][0]["frames"][0])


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


def _exp0014_registration_profile(
    profile_id: str, encoding_name: str
) -> native.JsonObject:
    return {
        "profile_id": profile_id,
        "miniSEED_version": 2,
        "encoding_name": encoding_name,
        "byte_order": "big",
        "record_length_bytes": 512,
        "data_offset_bytes": 64,
        "blockette_chain": [1000, 1001],
        "sample_rate_factor": 100,
        "sample_rate_multiplier": 1,
        "effective_sample_rate_hz": 100.0,
        "timing_correction_field": 0,
        "io_clock_locked": True,
        "blockette_1001_required": True,
        "timing_precision_basis": "mini_seed2_blockette1001",
        "timing_quantum_nanos": 1_000,
    }


def _exp0014_registration() -> native.JsonObject:
    return {
        "schema_version": native.EXP0014_REGISTRATION_SCHEMA,
        "experiment_id": "EXP-0014",
        "status": native.EXP0014_REGISTRATION_STATUS,
        "durable_decision": {
            "id": "ADR-0077",
            "sha256": native.EXP0014_ADR_SHA256,
            "selected_reference_identity": (
                "qualified-decoder-admitted-sample-typed-reference/1"
            ),
        },
        "predecessor": {
            "experiment_id": "EXP-0013",
            "disposition": "terminal_complete_fail",
            "attempt_report_sha256": native.EXP0014_PREDECESSOR_REPORT_SHA256,
            "same_lineage_retry_authorized": False,
            (
                "plan_production_result_diagnostic_plot_or_outcome_reuse_authorized"
            ): False,
        },
        "new_strategy": {
            "identity": "qualified-decoder-admitted-sample-typed-reference/1",
            "production_decoder_is_unchecked_or_universal_oracle": False,
            (
                "production_scalar_coefficient_filtered_residual_or_prior_"
                "outcome_used_as_reference_input"
            ): False,
            "both_registered_streams_must_pass": True,
            "single_stream_or_single_instrument_pass_is_sufficient": False,
        },
        "public_pre_access_contract": {
            "satisfied_before_registration": True,
            "provider_data": False,
            "private_or_predecessor_artifact_used": False,
            "merged_main_commit": native.EXP0014_PUBLIC_MAIN,
            "merged_main_tree": native.EXP0014_PUBLIC_TREE,
            "manifest_sha256": native.EXP0014_PUBLIC_MANIFEST_SHA256,
            "result_file_sha256": native.EXP0014_PUBLIC_RESULT_SHA256,
            "all_registered_public_invariants_pass": True,
            "claims_natural_waveform_suitability": False,
            "claims_gate_a_or_C1_pass": False,
        },
        "qualified_raw_profiles": {
            "classification_occurs_before_full_decode_or_amplitude_access": True,
            "unknown_ambiguous_or_unqualified_profile_verdict": (
                "insufficient_evidence"
            ),
            "post_access_profile_addition_or_substitution_authorized": False,
            "profiles": [
                _exp0014_registration_profile(native.EXP0014_STEIM2_PROFILE, "Steim_2"),
                _exp0014_registration_profile(native.EXP0014_INT16_PROFILE, "INT16"),
            ],
        },
        "data_and_splits": {
            "receipt_sha256": native.RECEIPT_SHA256,
            "run_configuration_sha256": native.CONFIGURATION_SHA256,
            "days": list(native.REGISTERED_DAYS),
            "protected_holdout": None,
            "new_provider_listing_request_download_substitution_or_expansion": False,
            (
                "prior_EXP_0012_or_EXP_0013_plan_production_result_diagnostic_"
                "plot_review_aid_or_outcome_may_be_opened_or_reused"
            ): False,
        },
        "schemas_and_commands_to_implement": {
            "plan_schema": native.EXP0014_PLAN_SCHEMA,
            "planner_identity": native.EXP0014_PLAN_IDENTITY,
            "production_schema": native.EXP0014_PRODUCTION_SCHEMA,
            "exporter_identity": native.EXP0014_PRODUCTION_IDENTITY,
            "evaluation_schema": native.EXP0014_RESULT_SCHEMA,
            "evaluator_identity": native.EXP0014_EVALUATOR_IDENTITY,
            "diagnostic_schema": native.EXP0014_DIAGNOSTIC_SCHEMA,
            "review_aid_schema": native.EXP0014_SPEC.review_aid_schema,
            "profile_preflight_schema": native.EXP0014_PROFILE_PREFLIGHT_SCHEMA,
            (
                "legacy_EXP_0008_through_EXP_0013_readers_and_terminal_"
                "evidence_preserved"
            ): True,
            "EXP_0013_schema_or_artifact_accepted_by_EXP_0014_reader": False,
        },
        "production_artifact_contract": {
            "one_full_private_decode_per_bound_attempt": True,
            "sample_rate_hz": 100.0,
            "warmup_samples": 150,
            "lookahead_samples": 0,
            "response_removed": False,
            "full_response_inverse": False,
            "integration": False,
            "differentiation": False,
            "unit_coercion": False,
            "resampling": False,
            "interpolation": False,
            "orientation": False,
            "fitted_shift": False,
            "timestamp_relabeling": False,
            "hidden_delay": False,
            "value_selected_exclusion": False,
        },
        "independent_reference": {
            "identity": "qualified-decoder-admitted-sample-typed-reference/1",
            "raw_decode": "not_repeated_for_private_natural_records",
            (
                "reference_topology_frozen_and_hashed_before_production_values_are_read"
            ): True,
            (
                "production_coefficient_scalar_filtered_residual_plot_or_prior_"
                "result_used_by_reference"
            ): False,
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
            }
        },
        "resource_and_execution_boundary": {
            "maximum_total_private_artifact_bytes": 134_217_728,
            "maximum_value_free_preflight_and_plan_bytes": 16_777_216,
            "network_access_during_execution": False,
            "profile_preflight_invocations_per_bound_attempt": 1,
            "value_free_planner_invocations_per_bound_attempt": 1,
            "production_export_invocations_per_bound_attempt": 1,
            "offline_evaluator_invocations_per_bound_attempt": 1,
        },
        "claim_limits": {"warning_capability": False},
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


def test_exp0014_registration_profiles_and_nonreuse_are_frozen() -> None:
    registration = _exp0014_registration()
    native.validate_registration(registration, native.EXP0014_SPEC)

    wrong_framing = copy.deepcopy(registration)
    wrong_framing["qualified_raw_profiles"]["profiles"][1]["record_length_bytes"] = 1024
    with pytest.raises(native.NativePassbandError, match="profile predicate"):
        native.validate_registration(wrong_framing, native.EXP0014_SPEC)

    reused = copy.deepcopy(registration)
    reused["predecessor"][
        "plan_production_result_diagnostic_plot_or_outcome_reuse_authorized"
    ] = True
    with pytest.raises(native.NativePassbandError, match="decision or strategy"):
        native.validate_registration(reused, native.EXP0014_SPEC)

    wrong_tree = copy.deepcopy(registration)
    wrong_tree["public_pre_access_contract"]["merged_main_tree"] = "0" * 40
    with pytest.raises(native.NativePassbandError, match="public prerequisite"):
        native.validate_registration(wrong_tree, native.EXP0014_SPEC)


def test_exp0014_profile_predicate_uses_registered_flag_semantics(
    adr0077_public_fixture: Path,
) -> None:
    for source in sorted((adr0077_public_fixture / "inputs").rglob("*.mseed")):
        candidate = bytearray(source.read_bytes()[:512])
        try:
            expected_profile, timing_quality = native._exp0014_profile_id(
                bytes(candidate)
            )
        except native.NativePassbandError:
            continue
        raw = candidate
        break
    else:
        raise AssertionError("public fixture contains no EXP-0014-qualified record")

    other_semantic_flags = bytearray(raw)
    other_semantic_flags[36] |= 0x01
    other_semantic_flags[37] |= 0x10
    assert native._exp0014_profile_id(bytes(other_semantic_flags)) == (
        expected_profile,
        timing_quality,
    )

    correction_applied = bytearray(raw)
    correction_applied[36] |= 0x02
    with pytest.raises(native.NativePassbandError, match="exact profile fields"):
        native._exp0014_profile_id(bytes(correction_applied))

    unlocked = bytearray(raw)
    unlocked[37] &= ~0x20
    with pytest.raises(native.NativePassbandError, match="exact profile fields"):
        native._exp0014_profile_id(bytes(unlocked))

    zero_samples = bytearray(raw)
    zero_samples[30:32] = b"\x00\x00"
    with pytest.raises(native.NativePassbandError, match="exact profile fields"):
        native._exp0014_profile_id(bytes(zero_samples))


def test_exp0014_profile_preflight_and_value_free_plan_agree(
    exp0014_profile_preflight: Path,
    adr0077_public_fixture: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    preflight_bytes = exp0014_profile_preflight.read_bytes()
    preflight = json.loads(preflight_bytes)
    configuration_path = adr0077_public_fixture / "configuration.json"
    receipt_path = adr0077_public_fixture / "receipt.json"
    configuration_bytes = configuration_path.read_bytes()
    receipt_bytes = receipt_path.read_bytes()
    configuration = json.loads(configuration_bytes)
    receipt = json.loads(receipt_bytes)
    configuration_sha256 = hashlib.sha256(configuration_bytes).hexdigest()
    receipt_sha256 = hashlib.sha256(receipt_bytes).hexdigest()
    preflight_sha256 = hashlib.sha256(preflight_bytes).hexdigest()

    native._validate_exp0014_profile_preflight(
        preflight,
        preflight_sha256=preflight_sha256,
        configuration_sha256=configuration_sha256,
        receipt_sha256=receipt_sha256,
    )
    assert preflight["records_inspected"] == 16
    assert preflight["qualified_records"] == 16
    assert preflight["observed_profile_counts"] == {
        native.EXP0014_INT16_PROFILE: 8,
        native.EXP0014_STEIM2_PROFILE: 8,
    }

    changed = copy.deepcopy(preflight)
    changed["qualified_profiles"][1]["record_length_bytes"] = 1024
    with pytest.raises(native.NativePassbandError, match="qualified profile"):
        native._validate_exp0014_profile_preflight(
            changed,
            preflight_sha256=preflight_sha256,
            configuration_sha256=configuration_sha256,
            receipt_sha256=receipt_sha256,
        )

    public_spec = replace(
        native.EXP0014_SPEC,
        registered_units={
            "CI.AAA.--.HNZ": "M/S**2",
            "CI.BBB.00.HHZ": "M/S",
        },
    )
    monkeypatch.setattr(native, "EXP0014_SPEC", public_spec)
    monkeypatch.setattr(
        native,
        "REGISTERED_STREAMS",
        {"AAA": "CI.AAA.--.HNZ", "BBB": "CI.BBB.00.HHZ"},
    )
    monkeypatch.setattr(native, "REGISTERED_DAYS", ("window_01", "window_02"))
    registration = {
        "data_and_splits": {
            "receipt_sha256": configuration["corpus"]["acquisition_receipt_sha256"]
        }
    }
    plan, _ = native._build_plan(
        adr0077_public_fixture / "inputs",
        receipt,
        configuration,
        configuration_sha256,
        registration,
        public_spec,
        preflight,
        preflight_sha256,
    )
    second, _ = native._build_plan(
        adr0077_public_fixture / "inputs",
        receipt,
        configuration,
        configuration_sha256,
        registration,
        public_spec,
        preflight,
        preflight_sha256,
    )
    assert plan == second
    assert plan["schema_version"] == native.EXP0014_PLAN_SCHEMA
    assert plan["profile_preflight_sha256"] == preflight_sha256
    assert plan["profile_rows_sha256"] == preflight["profile_rows_sha256"]
    assert plan["profile_classification_before_amplitudes"] is True
    assert plan["full_sample_decode_used"] is False
    assert {
        row["profile_id"] for row in cast(list[native.JsonObject], plan["record_rows"])
    } == {native.EXP0014_STEIM2_PROFILE, native.EXP0014_INT16_PROFILE}

    changed_preflight = copy.deepcopy(preflight)
    changed_preflight["profile_rows_sha256"] = "0" * 64
    with pytest.raises(native.NativePassbandError, match="disagrees"):
        native._build_plan(
            adr0077_public_fixture / "inputs",
            receipt,
            configuration,
            configuration_sha256,
            registration,
            public_spec,
            changed_preflight,
            preflight_sha256,
        )


def test_exp0014_profile_preflight_is_deterministic_and_no_clobber(
    exp0014_profile_preflight: Path,
    adr0077_public_fixture: Path,
    tmp_path: Path,
) -> None:
    parent = tmp_path / "second-preflight"
    parent.mkdir()
    output = parent / "profile-preflight.json"
    configuration = adr0077_public_fixture / "configuration.json"
    command = [
        "cargo",
        "run",
        "--locked",
        "-p",
        "eew-core",
        "--example",
        "gate_a_coverage",
        "--",
        "event-rich-exp0014-profile-preflight",
        str(adr0077_public_fixture / "inputs"),
        str(adr0077_public_fixture / "receipt.json"),
        str(configuration),
        hashlib.sha256(configuration.read_bytes()).hexdigest(),
        native.EXP0014_REGISTRATION_SHA256,
    ]
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0014_PROFILE_PREFLIGHT_PATH"] = str(output)
    subprocess.run(
        command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    assert output.read_bytes() == exp0014_profile_preflight.read_bytes()
    before = output.read_bytes()
    refused = subprocess.run(
        command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=False,
        capture_output=True,
        text=True,
    )
    assert refused.returncode != 0
    assert output.read_bytes() == before


def test_exp0014_production_separates_reference_input_and_candidate_values(
    exp0014_profile_preflight: Path,
    adr0077_public_fixture: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    configuration_path = adr0077_public_fixture / "configuration.json"
    receipt_path = adr0077_public_fixture / "receipt.json"
    configuration_bytes = configuration_path.read_bytes()
    receipt_bytes = receipt_path.read_bytes()
    configuration = json.loads(configuration_bytes)
    receipt = json.loads(receipt_bytes)
    configuration_sha256 = hashlib.sha256(configuration_bytes).hexdigest()
    receipt_sha256 = hashlib.sha256(receipt_bytes).hexdigest()
    preflight_bytes = exp0014_profile_preflight.read_bytes()
    preflight = json.loads(preflight_bytes)
    preflight_sha256 = hashlib.sha256(preflight_bytes).hexdigest()

    public_spec = replace(
        native.EXP0014_SPEC,
        registered_units={
            "CI.AAA.--.HNZ": "M/S**2",
            "CI.BBB.00.HHZ": "M/S",
        },
    )
    monkeypatch.setattr(native, "EXP0014_SPEC", public_spec)
    monkeypatch.setattr(
        native,
        "REGISTERED_STREAMS",
        {"AAA": "CI.AAA.--.HNZ", "BBB": "CI.BBB.00.HHZ"},
    )
    monkeypatch.setattr(native, "REGISTERED_DAYS", ("window_01", "window_02"))
    registration = {
        "data_and_splits": {
            "receipt_sha256": configuration["corpus"]["acquisition_receipt_sha256"]
        }
    }
    plan, _ = native._build_plan(
        adr0077_public_fixture / "inputs",
        receipt,
        configuration,
        configuration_sha256,
        registration,
        public_spec,
        preflight,
        preflight_sha256,
    )

    attempt = tmp_path / "exp0014-production-attempt"
    attempt.mkdir()
    preflight_path = attempt / "profile-preflight.json"
    preflight_path.write_bytes(preflight_bytes)
    plan_path = attempt / "plan.json"
    plan_bytes = native._encoded_json(plan)
    plan_path.write_bytes(plan_bytes)
    plan_sha256 = hashlib.sha256(plan_bytes).hexdigest()
    output = attempt / "production"
    command = [
        "cargo",
        "run",
        "--locked",
        "-p",
        "eew-core",
        "--example",
        "gate_a_coverage",
        "--",
        "event-rich-exp0014-qualified-admitted-sample-export",
        str(adr0077_public_fixture / "inputs"),
        str(receipt_path),
        str(configuration_path),
        configuration_sha256,
        str(preflight_path),
        preflight_sha256,
        str(plan_path),
        plan_sha256,
        native.EXP0014_REGISTRATION_SHA256,
    ]
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0014_PRODUCTION_DIRECTORY"] = str(output)
    subprocess.run(
        command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )

    manifest_path = output / "manifest.json"
    admitted_path = output / "admitted-integers.json"
    candidate_path = output / "candidate-values.json"
    manifest_bytes = manifest_path.read_bytes()
    admitted_bytes = admitted_path.read_bytes()
    manifest = json.loads(manifest_bytes)
    admitted = json.loads(admitted_bytes)
    native._validate_exp0014_plan_document(
        plan,
        configuration,
        configuration_sha256,
        receipt_sha256,
        preflight,
        preflight_sha256,
    )
    files = native._validate_exp0014_manifest(
        manifest,
        configuration=configuration,
        configuration_sha256=configuration_sha256,
        receipt_sha256=receipt_sha256,
        profile_preflight_sha256=preflight_sha256,
        plan_sha256=plan_sha256,
        plan=plan,
    )
    native._validate_exp0014_sidecar_core(
        admitted,
        admitted=True,
        configuration_sha256=configuration_sha256,
        profile_preflight_sha256=preflight_sha256,
        plan_sha256=plan_sha256,
        plan=plan,
    )
    inventories = native._read_inventories(
        adr0077_public_fixture / "inputs", receipt, configuration
    )
    references, reference_freeze = native._build_exp0014_references(
        admitted,
        hashlib.sha256(admitted_bytes).hexdigest(),
        plan,
        configuration,
        inventories,
    )
    assert reference_freeze["frozen_before_candidate_open"] is True
    assert reference_freeze["candidate_file_opened_before_freeze"] is False
    assert reference_freeze["independent_private_raw_decode_performed"] is False

    # Candidate values are first opened only after the complete reference hash exists.
    candidate_bytes = candidate_path.read_bytes()
    candidate = json.loads(candidate_bytes)
    native._validate_exp0014_sidecar_core(
        candidate,
        admitted=False,
        configuration_sha256=configuration_sha256,
        profile_preflight_sha256=preflight_sha256,
        plan_sha256=plan_sha256,
        plan=plan,
    )
    combined = native._combine_exp0014_streams(admitted, candidate)
    for stream in combined:
        metric, _ = native._compare_stream(
            stream,
            references,
            native._configured_interval_bounds(configuration),
            public_spec,
        )
        assert metric["scalar_samplewise_failures"] == 0
        assert metric["filtered_samplewise_failures"] == 0
    candidate_with_reference_input = copy.deepcopy(candidate)
    candidate_with_reference_input["streams"][0]["frames"][0][
        "admitted_integer_values"
    ] = [1]
    with pytest.raises(StageTwoError, match="fields changed"):
        native._combine_exp0014_streams(admitted, candidate_with_reference_input)
    admitted_with_wrong_epoch = copy.deepcopy(admitted)
    admitted_with_wrong_epoch["streams"][0]["frames"][0]["owner_runs"][0][
        "metadata_epoch_sha256"
    ] = "0" * 64
    mutated_stream = admitted_with_wrong_epoch["streams"][0]
    mutated_frame = mutated_stream["frames"][0]
    mutated_topology = [
        mutated_stream["station_id"],
        mutated_stream["fdsn"],
        mutated_stream["physical_unit"],
        mutated_frame["frame_ordinal"],
        mutated_frame["interval_id"],
        mutated_frame["window_index"],
        mutated_frame["window_start_utc"],
        mutated_frame["window_end_exclusive_utc"],
        mutated_frame["owner_runs"],
        mutated_frame["comparison_ranges"],
        len(mutated_frame["admitted_integer_values"]),
    ]
    mutated_frame["frame_topology_sha256"] = hashlib.sha256(
        native.EXP0014_FRAME_TOPOLOGY_HASH_DOMAIN
        + json.dumps(
            mutated_topology,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode()
    ).hexdigest()
    with pytest.raises(native.NativePassbandError, match="metadata epoch disagrees"):
        native._build_exp0014_references(
            admitted_with_wrong_epoch,
            hashlib.sha256(admitted_bytes).hexdigest(),
            plan,
            configuration,
            inventories,
        )
    assert set(files) == {"admitted-integers.json", "candidate-values.json"}
    assert (
        files["admitted-integers.json"]["sha256"]
        == hashlib.sha256(admitted_bytes).hexdigest()
    )
    assert (
        files["candidate-values.json"]["sha256"]
        == hashlib.sha256(candidate_bytes).hexdigest()
    )
    assert files["admitted-integers.json"]["bytes"] == len(admitted_bytes)
    assert files["candidate-values.json"]["bytes"] == len(candidate_bytes)
    assert admitted["full_private_raw_decode_count"] == 1
    assert admitted["production_scalar_or_filter_values_present"] is False
    assert candidate["reference_input_present"] is False
    assert b"scalar_values" not in admitted_bytes
    assert b"filtered_values" not in admitted_bytes
    assert b"admitted_integer_values" not in candidate_bytes
    admitted_frames = [
        frame
        for stream in cast(list[native.JsonObject], admitted["streams"])
        for frame in cast(list[native.JsonObject], stream["frames"])
    ]
    candidate_frames = [
        frame
        for stream in cast(list[native.JsonObject], candidate["streams"])
        for frame in cast(list[native.JsonObject], stream["frames"])
    ]
    assert admitted_frames
    assert len(admitted_frames) == len(candidate_frames)
    assert [frame["frame_topology_sha256"] for frame in admitted_frames] == [
        frame["frame_topology_sha256"] for frame in candidate_frames
    ]
    assert all(
        {
            "record_offset_bytes",
            "profile_id",
            "segment_index",
            "segment_first_sample_offset",
            "metadata_epoch_sha256",
        }
        <= set(owner)
        for frame in admitted_frames
        for owner in cast(list[native.JsonObject], frame["owner_runs"])
    )
    assert (
        len(manifest_bytes) + len(admitted_bytes) + len(candidate_bytes) <= 128 * 2**20
    )

    before = {
        path.name: path.read_bytes()
        for path in (manifest_path, admitted_path, candidate_path)
    }
    refused = subprocess.run(
        command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=False,
        capture_output=True,
        text=True,
    )
    assert refused.returncode != 0
    assert {
        path.name: path.read_bytes()
        for path in (manifest_path, admitted_path, candidate_path)
    } == before

    registration_path = tmp_path / "registration.json"
    review_path = tmp_path / "review.json"
    registration_path.write_text("{}\n", encoding="utf-8")
    review_path.write_text("{}\n", encoding="utf-8")
    original_read_bound_json = stage_two._read_bound_json

    def read_bound_json_for_public_fixture(
        path: Path, expected_sha256: str, label: str
    ) -> native.JsonObject:
        if path == registration_path:
            return _exp0014_registration()
        if path == review_path:
            return {}
        return original_read_bound_json(path, expected_sha256, label)

    monkeypatch.setattr(
        stage_two, "_read_bound_json", read_bound_json_for_public_fixture
    )
    monkeypatch.setattr(native, "_require_registered_corpus_hashes", lambda *_: None)
    monkeypatch.setattr(native, "validate_registration", lambda *_: None)
    interval_ids = [
        interval["interval_id"]
        for interval in cast(list[native.JsonObject], configuration["intervals"])
    ]
    monkeypatch.setattr(
        native,
        "_validate_review_criteria",
        lambda _: {
            "non_catalog_interval_ids": interval_ids,
            "catalog_contexts": [],
        },
    )
    evaluation_order: list[str] = []
    original_read_sidecar = native._read_exp0014_sidecar
    original_build_references = native._build_exp0014_references

    def tracked_read_sidecar(
        path: Path, descriptor: native.JsonObject, label: str
    ) -> tuple[native.JsonObject, str, int]:
        evaluation_order.append(path.name)
        return original_read_sidecar(path, descriptor, label)

    def tracked_build_references(
        admitted_artifact: native.JsonObject,
        admitted_artifact_sha256: str,
        value_free_plan: native.JsonObject,
        run_configuration: native.JsonObject,
        station_inventories: dict[str, Inventory],
    ) -> tuple[
        dict[tuple[str, str], dict[tuple[str, int], native.ReferenceSample]],
        native.JsonObject,
    ]:
        built = original_build_references(
            admitted_artifact,
            admitted_artifact_sha256,
            value_free_plan,
            run_configuration,
            station_inventories,
        )
        evaluation_order.append("reference-frozen")
        return built

    monkeypatch.setattr(native, "_read_exp0014_sidecar", tracked_read_sidecar)
    monkeypatch.setattr(native, "_build_exp0014_references", tracked_build_references)
    diagnostic_directory = attempt / "diagnostics"
    result_path = attempt / "result.json"
    result = native.evaluate_run(
        argparse.Namespace(
            object_root=str(adr0077_public_fixture / "inputs"),
            receipt=str(receipt_path),
            receipt_sha256=receipt_sha256,
            configuration=str(configuration_path),
            configuration_sha256=configuration_sha256,
            registration=str(registration_path),
            registration_sha256=native.EXP0014_REGISTRATION_SHA256,
            review_criteria=str(review_path),
            review_criteria_sha256=native.REVIEW_CRITERIA_SHA256,
            profile_preflight=str(preflight_path),
            profile_preflight_sha256=preflight_sha256,
            plan=str(plan_path),
            plan_sha256=plan_sha256,
            production_export=str(manifest_path),
            production_export_sha256=hashlib.sha256(manifest_bytes).hexdigest(),
            diagnostic_directory=str(diagnostic_directory),
            output=str(result_path),
        ),
        public_spec,
    )
    assert result["schema_version"] == native.EXP0014_RESULT_SCHEMA
    assert result["reference_order"] == {
        "admitted_integers_opened_before_stationxml_reference": True,
        (
            "reference_topology_scalar_and_filter_outputs_hashed_before_candidate_open"
        ): True,
        "candidate_file_contains_no_reference_input": True,
        "independent_private_raw_decode_performed": False,
        "full_private_raw_decode_count": 1,
    }
    assert result["stage_two_numerical_verdict"] == "insufficient_evidence"
    assert (
        result["review_selection"]["diagnostic_schema_version"]
        == native.EXP0014_DIAGNOSTIC_SCHEMA
    )
    assert (
        result["review_selection"]["diagnostic_identity"]
        == native.EXP0014_DIAGNOSTIC_IDENTITY
    )
    assert evaluation_order == [
        "admitted-integers.json",
        "reference-frozen",
        "candidate-values.json",
    ]
    assert result_path.is_file()
    assert diagnostic_directory.is_dir()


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


def test_exp0014_owner_provenance_is_exact() -> None:
    frame: native.JsonObject = {
        "owner_runs": [
            {
                "frame_first_index": 0,
                "count": 2,
                "record_sha256": "a" * 64,
                "archive_record_ordinal": 7,
                "source_first_sample_index": 4,
                "source_first_timestamp_utc": 1_000_000_000,
                "component_grid_first_timestamp_utc": 999_999_999,
                "signed_component_grid_residual_nanos": 1,
                "timing_precision_basis": "mini_seed2_blockette1001",
                "timing_quantum_nanos": 1_000,
                "record_offset_bytes": 512,
                "profile_id": native.EXP0014_STEIM2_PROFILE,
                "segment_index": 3,
                "segment_first_sample_offset": 20,
                "metadata_epoch_sha256": "b" * 64,
            }
        ]
    }
    owners = native._expand_exp0014_owner_runs(frame, 2)
    assert [owner["segment_sample_offset"] for owner in owners] == [20, 21]
    assert [owner["source_sample_index"] for owner in owners] == [4, 5]

    unsupported = copy.deepcopy(frame)
    unsupported["owner_runs"][0]["profile_id"] = "unregistered"
    with pytest.raises(native.NativePassbandError, match="provenance"):
        native._expand_exp0014_owner_runs(unsupported, 2)

    incomplete = copy.deepcopy(frame)
    del incomplete["owner_runs"][0]["metadata_epoch_sha256"]
    with pytest.raises(StageTwoError, match="fields changed"):
        native._expand_exp0014_owner_runs(incomplete, 2)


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


def test_adr0077_composed_fixture_passes_and_is_byte_deterministic(
    adr0077_public_fixture: Path, tmp_path: Path
) -> None:
    result = native.evaluate_adr0077_public_fixture(adr0077_public_fixture)
    assert result["all_registered_public_invariants_pass"] is True
    assert result["invariants"] == {
        "manifest_and_every_file_hash": "pass",
        "production_decoder_and_ObsPy_exact_samples": "pass",
        "independent_StationXML_unit_and_sensitivity": "pass",
        "typed_scalar_exact": "pass",
        "causal_filter_and_reset_tolerance": "pass",
        "metric_identity_and_perturbation": "pass",
        "actual_Rust_production_artifact_consumed": True,
        "private_or_provider_data": False,
    }
    assert set(result["profiles"]) == {"v2_steim2_big", "v2_int16_big"}
    assert result["profiles"]["v2_steim2_big"] == {
        "record_length_bytes": 512,
        "record_count": 8,
        "maximum_samples_in_one_record": 200,
        "multi_frame_record_present": True,
        "official_libmseed_public_case": "v2-steim2-big-multiframe",
        "secondary_decoder_exact_samples": True,
    }
    assert result["profiles"]["v2_int16_big"] == {
        "record_length_bytes": 512,
        "record_count": 8,
        "maximum_samples_in_one_record": 200,
        "multi_frame_record_present": False,
        "official_libmseed_public_case": "v2-int16-big",
        "secondary_decoder_exact_samples": True,
    }
    assert {
        fdsn: (
            stream["physical_unit"],
            stream["frames"],
            stream["comparison_samples"],
            stream["state_initializations_or_resets"],
            stream["identity_metric_verdict"],
            stream["perturbed_metric_verdict"],
        )
        for fdsn, stream in result["streams"].items()
    } == {
        "CI.AAA.--.HNZ": ("M/S**2", 14, 138, 6, "pass", "fail"),
        "CI.BBB.00.HHZ": ("M/S", 14, 138, 6, "pass", "fail"),
    }

    second = tmp_path / "second-bundle"
    command = [
        "cargo",
        "run",
        "--locked",
        "-p",
        "eew-core",
        "--example",
        "gate_a_coverage",
        "--",
        "event-rich-adr0077-public-fixture",
        str(second),
    ]
    subprocess.run(
        command,
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    first_files = {
        path.relative_to(adr0077_public_fixture).as_posix(): path.read_bytes()
        for path in adr0077_public_fixture.rglob("*")
        if path.is_file()
    }
    second_files = {
        path.relative_to(second).as_posix(): path.read_bytes()
        for path in second.rglob("*")
        if path.is_file()
    }
    assert second_files == first_files
    refused = subprocess.run(
        command,
        cwd=REPOSITORY_ROOT,
        check=False,
        capture_output=True,
        text=True,
    )
    assert refused.returncode != 0
    assert second_files == {
        path.relative_to(second).as_posix(): path.read_bytes()
        for path in second.rglob("*")
        if path.is_file()
    }


@pytest.mark.parametrize(
    "mutation",
    [
        "manifest_hash",
        "unbound_file",
        "bound_extra_file",
        "raw_bytes",
        "admitted_sample",
        "record_owner",
        "record_timestamp",
        "profile_identity",
        "profile_record_length",
        "profile_decoder",
        "owner_sample",
        "production_field",
        "coefficient",
        "scalar",
        "filtered",
        "reset_lineage",
        "stationxml_epoch",
        "stationxml_unit",
        "stationxml_sensitivity",
    ],
)
def test_adr0077_composed_fixture_rejects_cross_boundary_mutations(
    mutation: str,
    adr0077_public_fixture: Path,
    tmp_path: Path,
) -> None:
    root = _copy_adr0077_fixture(
        adr0077_public_fixture, tmp_path / f"mutated-{mutation}"
    )
    if mutation == "manifest_hash":
        manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
        manifest["files"][0]["sha256"] = "0" * 64
        _write_json(root / "manifest.json", manifest)
    elif mutation == "unbound_file":
        (root / "unexpected.bin").write_bytes(b"unbound")
    elif mutation == "bound_extra_file":
        extra = root / "unexpected.bin"
        extra.write_bytes(b"bound-but-unsupported")
        manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
        manifest["files"].append(
            {
                "relative_path": "unexpected.bin",
                "kind": "unsupported",
                "bytes": extra.stat().st_size,
                "sha256": hashlib.sha256(extra.read_bytes()).hexdigest(),
            }
        )
        manifest["files"].sort(key=lambda item: item["relative_path"])
        manifest["file_count"] = len(manifest["files"])
        _write_json(root / "manifest.json", manifest)
    elif mutation == "raw_bytes":
        relative = "inputs/continuous/AAA/HNZ-window_01.mseed"
        waveform = bytearray((root / relative).read_bytes())
        waveform[-1] ^= 1
        (root / relative).write_bytes(waveform)
        _refresh_adr0077_manifest_file(root, relative)
    elif mutation in {
        "admitted_sample",
        "record_owner",
        "record_timestamp",
        "profile_identity",
        "profile_record_length",
        "profile_decoder",
    }:
        admitted = json.loads(
            (root / "admitted-samples.json").read_text(encoding="utf-8")
        )
        record = admitted["records"][0]
        if mutation == "admitted_sample":
            record["samples"][0] += 1
        elif mutation == "record_owner":
            record["station_id"] = "BBB"
        elif mutation == "record_timestamp":
            record["start_time_unix_nanos"] += 1
            record["expected_next_sample_time_unix_nanos"] += 1
        elif mutation == "profile_identity":
            record["profile_id"] = "unregistered"
        elif mutation == "profile_record_length":
            admitted["qualified_profiles"][0]["record_length_bytes"] = 1024
        else:
            admitted["qualified_profiles"][0]["secondary_decoder_required"] = "unlocked"
        _write_bound_adr0077_admitted(root, admitted)
    elif mutation in {
        "owner_sample",
        "production_field",
        "coefficient",
        "scalar",
        "filtered",
        "reset_lineage",
    }:
        production = json.loads((root / "production.json").read_text(encoding="utf-8"))
        frame = _first_adr0077_frame(production)
        if mutation == "owner_sample":
            frame["owner_runs"][0]["source_first_sample_index"] += 1
        elif mutation == "production_field":
            production["high_pass_hz"] = 0.6
        elif mutation == "coefficient":
            frame["passband_basis"]["design"]["high_pass"]["b0"] += 1.0e-4
        elif mutation == "scalar":
            frame["scalar_values"][0] += 1.0e-4
        elif mutation == "filtered":
            frame["filtered_values"][0] += 1.0e-4
        else:
            reset_frame = next(
                candidate
                for stream in production["streams"]
                for index, candidate in enumerate(stream["frames"])
                if index > 0
                and candidate["passband"]["continuity"]["state"] == "first_observed"
            )
            reset_frame["passband"]["continuity"] = {"state": "continuous"}
        _write_bound_adr0077_json(root, "production.json", production)
    else:
        relative = "inputs/stationxml/AAA.xml"
        stationxml_path = root / relative
        stationxml = stationxml_path.read_text(encoding="utf-8")
        if mutation == "stationxml_epoch":
            changed = stationxml.replace(
                'startDate="2017-01-01T00:00:00Z"',
                'startDate="2018-01-01T00:00:00Z"',
            )
        elif mutation == "stationxml_unit":
            changed = stationxml.replace("<Name>M/S**2</Name>", "<Name>M/S</Name>")
        else:
            changed = stationxml.replace("<Value>2000</Value>", "<Value>2001</Value>")
        assert changed != stationxml
        stationxml_path.write_text(changed, encoding="utf-8", newline="\n")
        _refresh_adr0077_manifest_file(root, relative)
        stationxml_sha256 = hashlib.sha256(stationxml_path.read_bytes()).hexdigest()
        admitted = json.loads(
            (root / "admitted-samples.json").read_text(encoding="utf-8")
        )
        binding = next(
            value
            for value in admitted["stationxml"]
            if value["relative_path"] == relative
        )
        binding["sha256"] = stationxml_sha256
        _write_bound_adr0077_admitted(root, admitted)

    with pytest.raises((native.NativePassbandError, StageTwoError)):
        native.evaluate_adr0077_public_fixture(root)


def test_adr0077_composed_fixture_rejects_decoder_warnings(
    adr0077_public_fixture: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    original_read = obspy.read

    def warning_read(*args: object, **kwargs: object) -> object:
        warnings.warn("synthetic decoder warning", UserWarning, stacklevel=2)
        return original_read(*args, **kwargs)

    monkeypatch.setattr(obspy, "read", warning_read)
    with pytest.raises(native.NativePassbandError, match="warned"):
        native.evaluate_adr0077_public_fixture(adr0077_public_fixture)


def test_adr0077_composed_fixture_rejects_a_broken_metric_control(
    adr0077_public_fixture: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    original_metric = native._metric

    def broken_metric(
        production: native.FloatArray, reference: native.FloatArray
    ) -> native.JsonObject:
        result = original_metric(production, reference)
        if not np.array_equal(production, reference):
            result["verdict"] = "pass"
        return result

    monkeypatch.setattr(native, "_metric", broken_metric)
    with pytest.raises(native.NativePassbandError, match="metric boundary"):
        native.evaluate_adr0077_public_fixture(adr0077_public_fixture)


def test_adr0077_cli_is_atomic_and_no_clobber(
    adr0077_public_fixture: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    output = tmp_path / "result.json"
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "eew-adr0077-typed-reference-fixture",
            "--fixture-root",
            str(adr0077_public_fixture),
            "--output",
            str(output),
        ],
    )
    assert native.adr0077_public_fixture_main() == 0
    first = output.read_bytes()
    assert native.adr0077_public_fixture_main() == 1
    assert output.read_bytes() == first
