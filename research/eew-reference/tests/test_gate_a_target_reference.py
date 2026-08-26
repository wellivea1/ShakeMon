from __future__ import annotations

import copy
import json
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import numpy as np
import pytest
from obspy import Trace, UTCDateTime  # type: ignore[import-untyped]
from obspy.core.inventory.response import (  # type: ignore[import-untyped]
    InstrumentSensitivity,
    PolesZerosResponseStage,
    Response,
)
from scipy import fft, signal  # type: ignore[import-untyped]

from eew_reference import gate_a_record_reference as record
from eew_reference import gate_a_target_reference as target

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]


class _GridResponse:
    def __init__(self, values: complex | np.ndarray[Any, Any] = 1.0 + 0.0j) -> None:
        self.values = values
        self.frequencies: np.ndarray[Any, Any] | None = None

    def get_evalresp_response_for_frequencies(
        self, frequencies: np.ndarray[Any, Any], *, output: str
    ) -> np.ndarray[Any, Any]:
        assert output in {"ACC", "VEL"}
        assert frequencies.dtype == np.float64
        self.frequencies = frequencies
        response = np.asarray(self.values, dtype=np.complex128)
        if response.ndim == 0:
            response = np.full(frequencies.shape, response, dtype=np.complex128)
        return response


class _Inventory:
    def __init__(self, response: object) -> None:
        self.response = response
        self.calls: list[tuple[str, int]] = []

    def get_response(self, seed_id: str, at: UTCDateTime) -> object:
        self.calls.append((seed_id, int(at.ns)))
        return self.response


def _trace(values: np.ndarray[Any, Any]) -> Trace:
    return Trace(
        data=np.asarray(values, dtype=np.float64),
        header={
            "network": "XF",
            "station": "S001",
            "location": "00",
            "channel": "HHZ",
            "starttime": UTCDateTime(ns=1_786_669_323_000_000_000),
            "sampling_rate": 100.0,
        },
    )


def _manual_unit_response(
    values: np.ndarray[Any, Any], residual_delay_seconds: float
) -> np.ndarray[Any, Any]:
    nfft = target._even_next_fast_len(len(values))
    frequencies = np.fft.rfftfreq(nfft, 0.01)
    high = signal.butter(4, 0.5, btype="highpass", fs=100.0, output="sos")
    low = signal.butter(4, 20.0, btype="lowpass", fs=100.0, output="sos")
    _, high_response = signal.sosfreqz(high, worN=frequencies, fs=100.0)
    _, low_response = signal.sosfreqz(low, worN=frequencies, fs=100.0)
    transfer = (
        high_response
        * low_response
        * np.exp(-2.0j * np.pi * frequencies * residual_delay_seconds)
    )
    transfer[0] = 0.0j
    transfer[-1] = complex(float(transfer[-1].real), 0.0)
    corrected = np.fft.irfft(np.fft.rfft(values, nfft) * transfer, nfft)[: len(values)]
    anti_alias = signal.firwin(
        65, 20.0, window="hamming", pass_zero="lowpass", fs=100.0, scale=True
    )
    return np.asarray(signal.lfilter(anti_alias, [1.0], corrected), dtype=np.float64)


def test_combined_target_processor_matches_independent_manual_oracle() -> None:
    times = np.arange(2_003, dtype=np.float64) / 100.0
    values = (
        0.4
        + 0.3 * np.sin(2.0 * np.pi * 0.3 * times)
        + 0.7 * np.sin(2.0 * np.pi * 4.0 * times)
        + 0.2 * np.sin(2.0 * np.pi * 23.0 * times)
    )
    values[17] += 1.1
    inventory = _Inventory(_GridResponse())
    observed, observed_warnings = target.process_reference_trace(
        _trace(values), inventory, "ACC", 0.05
    )
    expected = _manual_unit_response(values, 0.05)
    assert inventory.calls == [("XF.S001.00.HHZ", 1_786_669_323_000_000_000)]
    assert observed_warnings == []
    assert observed == pytest.approx(expected, abs=2.0e-15)
    assert np.isfinite(observed).all()


def test_combined_transfer_uses_exact_grid_zero_dc_and_real_nyquist() -> None:
    assert int(fft.next_fast_len(2 * 257)) == 525
    nfft = target._even_next_fast_len(257)
    assert nfft == 528
    assert nfft % 2 == 0
    response = _GridResponse(2.0 + 0.0j)
    transfer, frequencies, observed_warnings = target._combined_transfer(
        response, 0.01, nfft, "VEL", 0.02
    )
    assert observed_warnings == []
    assert np.array_equal(frequencies, np.fft.rfftfreq(nfft, 0.01))
    assert response.frequencies is frequencies
    assert transfer.shape == frequencies.shape
    assert transfer[0] == 0.0j
    assert transfer[-1].imag == 0.0
    assert np.isfinite(transfer.real).all()
    assert np.isfinite(transfer.imag).all()
    with pytest.raises(target.StageTwoError, match="positive and even"):
        target._combined_transfer(_GridResponse(), 0.01, 525, "ACC", 0.0)


def test_even_next_fast_length_is_bounded_and_deterministic() -> None:
    for native_samples in range(1, 10_001):
        observed = target._even_next_fast_len(native_samples)
        assert observed >= 2 * native_samples
        assert observed % 2 == 0
        assert target._even_next_fast_len(native_samples) == observed
    with pytest.raises(target.StageTwoError, match="outside its bound"):
        target._even_next_fast_len(0)
    with pytest.raises(target.StageTwoError, match="outside its bound"):
        target._even_next_fast_len(sys.maxsize)


def test_public_even_grids_expose_linspace_rfftfreq_rounding_difference() -> None:
    first_native_for_nfft: dict[int, int] = {}
    for native_samples in range(1, 100_001):
        first_native_for_nfft.setdefault(
            target._even_next_fast_len(native_samples), native_samples
        )
    mismatches: list[tuple[int, int, int, float]] = []
    for nfft, native_samples in sorted(first_native_for_nfft.items()):
        obspy_grid = np.linspace(0.0, 50.0, nfft // 2 + 1, dtype=np.float64)
        numpy_grid = np.fft.rfftfreq(nfft, 0.01)
        if not np.array_equal(obspy_grid, numpy_grid):
            mismatches.append(
                (
                    native_samples,
                    nfft,
                    int(np.count_nonzero(obspy_grid != numpy_grid)),
                    float(np.max(np.abs(obspy_grid - numpy_grid))),
                )
            )
    assert len(first_native_for_nfft) == 1_197
    assert len(mismatches) == 344
    assert mismatches[0] == (7, 14, 6, 7.105427357601002e-15)
    assert max(item[3] for item in mismatches) == 1.4210854715202004e-14


@pytest.mark.parametrize("family", ["0/4", "2/4", "4/6"])
@pytest.mark.parametrize("native_samples", [7, 11, 257, 2_003])
def test_actual_obspy_evalresp_root_families_are_supported(
    family: str, native_samples: int
) -> None:
    roots = {
        "0/4": (
            [],
            [-0.015 - 0.015j, -0.015 + 0.015j, -35.0 - 70.0j, -35.0 + 70.0j],
        ),
        "2/4": (
            [0.0j, 0.0j],
            [-0.015 - 0.015j, -0.015 + 0.015j, -35.0 - 70.0j, -35.0 + 70.0j],
        ),
        "4/6": (
            [0.0j, 0.0j, -0.02 + 0.0j, -0.02 + 0.0j],
            [
                -0.015 - 0.015j,
                -0.015 + 0.015j,
                -0.02 + 0.0j,
                -0.03 + 0.0j,
                -35.0 - 70.0j,
                -35.0 + 70.0j,
            ],
        ),
    }
    zeros, poles = roots[family]
    response = Response(
        instrument_sensitivity=InstrumentSensitivity(1.0, 1.0, "M/S**2", "COUNTS"),
        response_stages=[
            PolesZerosResponseStage(
                1,
                1.0,
                1.0,
                "M/S**2",
                "COUNTS",
                "LAPLACE (RADIANS/SECOND)",
                1.0,
                zeros,
                poles,
                normalization_factor=1.0,
            )
        ],
    )
    values = np.zeros(native_samples, dtype=np.float64)
    values[min(100, native_samples // 2)] = 1.0
    observed, observed_warnings = target.process_reference_trace(
        _trace(values), _Inventory(response), "ACC", 0.02
    )
    assert observed.shape == values.shape
    assert np.isfinite(observed).all()
    assert np.max(np.abs(observed)) > 0.0
    assert all(isinstance(item, str) for item in observed_warnings)


def test_nonfinite_zero_wrong_shape_and_nyquist_response_fail_closed(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    nfft = 600
    with pytest.raises(target.StageTwoError, match="zero non-DC"):
        target._combined_transfer(_GridResponse(0.0j), 0.01, nfft, "ACC", 0.0)
    with pytest.raises(target.StageTwoError, match="non-finite response"):
        target._combined_transfer(
            _GridResponse(complex(float("nan"), 0.0)),
            0.01,
            nfft,
            "ACC",
            0.0,
        )

    wrong_shape = _GridResponse()

    def changed_shape(
        frequencies: np.ndarray[Any, Any], *, output: str
    ) -> np.ndarray[Any, Any]:
        assert output == "ACC"
        return np.ones(frequencies.size - 1, dtype=np.complex128)

    wrong_shape.get_evalresp_response_for_frequencies = changed_shape  # type: ignore[method-assign]
    with pytest.raises(target.StageTwoError, match="registered response shape"):
        target._combined_transfer(wrong_shape, 0.01, nfft, "ACC", 0.0)

    identity = np.asarray([[1.0, 0.0, 0.0, 1.0, 0.0, 0.0]], dtype=np.float64)
    monkeypatch.setattr(target, "_target_sections", lambda: (identity, identity))
    response_values = np.ones(nfft // 2 + 1, dtype=np.complex128)
    response_values[-1] = 1.0j
    with pytest.raises(target.StageTwoError, match="Nyquist reality"):
        target._combined_transfer(
            _GridResponse(response_values), 0.01, nfft, "ACC", 0.0
        )


def test_processor_rejects_wrong_rate_nonfinite_and_empty_segments() -> None:
    inventory = _Inventory(_GridResponse())
    wrong_rate = _trace(np.ones(16))
    wrong_rate.stats.sampling_rate = 50.0
    with pytest.raises(target.StageTwoError, match="not exactly 100 Hz"):
        target.process_reference_trace(wrong_rate, inventory, "ACC", 0.0)
    with pytest.raises(target.StageTwoError, match="raw reference segment is invalid"):
        target.process_reference_trace(
            SimpleNamespace(data=np.asarray([float("nan")]), stats=object()),
            inventory,
            "ACC",
            0.0,
        )


def test_processing_contract_excludes_old_reference_and_production_reuse() -> None:
    contract = target.processing_contract()
    assert contract["identity"] == "evalresp-composed-bounded-target/1"
    assert contract["fft_identity"] == target.FFT_IDENTITY
    assert contract["fft_length_even_required"] is True
    assert contract["evalresp_identity"] == target.EVALRESP_IDENTITY
    assert contract["water_level"] is None
    assert contract["pre_filt_hz"] is None
    assert contract["zero_mean"] is False
    assert contract["time_taper"] is False
    assert contract["frequency_taper"] is False
    assert contract["production_runtime_fallback"] is False


def test_actual_rust_record_fixture_reaches_the_bounded_target_processor(
    tmp_path: Path,
) -> None:
    root = tmp_path / "fixture"
    subprocess.run(
        [
            "cargo",
            "run",
            "--quiet",
            "--locked",
            "-p",
            "eew-core",
            "--example",
            "gate_a_coverage",
            "--",
            "event-rich-exp0010-public-fixture",
            str(root),
        ],
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    assert (
        record.evaluate_public_fixture(root)["all_registered_public_invariants_pass"]
        is True
    )
    production = json.loads((root / "production.json").read_text(encoding="utf-8"))
    production["_fixture_root"] = str(root)
    _, bindings, _ = record._public_fixture_targets(production)
    inventory = _Inventory(_GridResponse())
    processed_samples = 0
    for binding in bindings:
        segments, observed_warnings = record._decoded_segments(
            binding,
            inventory,
            "ACC",
            0.02,
            target.process_reference_trace,
        )
        assert observed_warnings == ["Inconsistent word order."] * 2
        assert len(segments) == 1
        values = next(iter(segments.values()))
        assert values.size == 12
        assert np.isfinite(values).all()
        processed_samples += int(values.size)
    assert len(bindings) == 12
    assert len(inventory.calls) == 12
    assert processed_samples == 144


def test_registration_validator_rejects_identity_and_processing_mutation() -> None:
    registration: dict[str, Any] = {
        field: {}
        for field in {
            "durable_decision",
            "predecessor",
            "registration_state",
            "public_audit",
            "evidence_class",
            "public_cross_language_gate",
            "response_grid_limits",
            "review_plan",
            "verdict_rules",
            "continue_and_kill_rules",
        }
    }
    registration.update(
        {
            "schema_version": target.REGISTRATION_SCHEMA,
            "experiment_id": "EXP-0011",
            "date_registered": "2026-08-25",
            "status": "registered_before_implementation_or_private_access",
            "inherited_contract": {
                "exp0010_registration_sha256": target.EXP0010_REGISTRATION_SHA256,
                "exp0010_correction_1_sha256": target.EXP0010_CORRECTION_SHA256,
                "sole_scientific_change": (
                    "independent_finalized_reference_processing_identity"
                ),
                "old_registration_or_result_mutated": False,
            },
            "data_and_splits": {
                "receipt_sha256": (
                    "8322683c85aacc2711308d1e5b23e0e3cfa9ab43148f0264b0276bbdede89185"
                ),
                "run_configuration_sha256": (
                    "6edd782110e7a11f3ea6b54f84838f897eb4cd6ce3f91bf61399824d886687cd"
                ),
                "native_sample_rate_hz": 100,
                "target_sample_rate_hz": 50,
                "protected_holdout": False,
                "new_object_listing_download_substitution_or_expansion_authorized": (
                    False
                ),
            },
            "production_candidate": {
                "scientific_chain_changed": False,
                "export_schema": "eew.gate-a-coverage-export/9",
                "exporter_identity": "eew-core/gate-a-coverage-export/9",
                "native_sample_period_nanos": 10_000_000,
                "output_sample_period_nanos": 20_000_000,
                "resampling_factor": 2,
            },
            "reference_alignment": {
                "identity": record.ALIGNMENT_IDENTITY,
                "one_to_one_mapping_required_for_every_candidate": True,
                "full_decode_must_reproduce_header_only_topology": True,
                "transport_record_boundary_resets_signal_state": False,
                "waveform_interpolation": False,
                "fractional_grid_shift": False,
                "fitted_shift": False,
                "timestamp_relabeling": False,
                "outcome_selected_exclusion": False,
                "added_reference_signal_delay_nanos": 0,
            },
            "reference_segment_topology": {
                "identity": record.SEGMENT_IDENTITY,
                "identity_to_processed_segment_index_table_hashed_before_amplitude_"
                "access": True,
                "amplitude_mutation_changes_plan_hash": False,
            },
            "independent_reference_processing": {
                "identity": target.REFERENCE_IDENTITY,
                "evaluator_identity": target.EVALUATOR_IDENTITY,
                "result_schema": target.RESULT_SCHEMA,
                "runtime": {
                    "python": "3.14",
                    "numpy": "2.5.2",
                    "scipy": "1.18.0",
                    "obspy": "1.5.0",
                },
                "input": "exact_record_aware_uninterrupted_raw_count_segment",
                "output_unit_by_station": {"GSC": "ACC", "PASC": "VEL"},
                "fft_identity": target.ORIGINAL_FFT_IDENTITY,
                "fft_padding_minimum_factor": 2,
                "evalresp_identity": target.ORIGINAL_EVALRESP_IDENTITY,
                "target_high_pass_order": 4,
                "target_high_pass_hz": 0.5,
                "target_low_pass_order": 4,
                "target_low_pass_hz": 20.0,
                "target_design_identity": target.TARGET_DESIGN_IDENTITY,
                "known_residual_delay_source": "production_declared_no_fit",
                "combined_transfer_equation": (
                    "C_f_equals_H_highpass_f_times_H_lowpass_f_times_exp_minus_i_2pi_"
                    "f_residual_delay_divided_by_evalresp_R_f"
                ),
                "dc_combined_transfer": 0,
                "nonzero_response_bins_must_be_finite_and_nonzero": True,
                "combined_transfer_and_output_must_be_finite": True,
                "nyquist_imaginary_relative_tolerance": 1.0e-12,
                "nyquist_output_made_exactly_real_after_tolerance_check": True,
                "water_level": None,
                "pre_filt_hz": None,
                "zero_mean": False,
                "time_taper": False,
                "frequency_taper": False,
                "response_inverse_materialized_before_target": False,
                "production_coefficients_used_by_reference": False,
                "production_values_used_by_reference": False,
                "anti_alias_taps": 65,
                "anti_alias_window": "hamming",
                "anti_alias_cutoff_hz": 20.0,
                "anti_alias_identity": target.ANTI_ALIAS_IDENTITY,
                "decimation_identity": ("causal_100_to_50_semantic_index_factor_two/1"),
                "orientation_identity": (
                    "StationXML-azimuth-dip-direction-rows-only/1"
                ),
                "finalized_noncausal_reference": True,
                "production_runtime_fallback": False,
            },
            "natural_record_limits": {
                "all_candidate_targets_must_map_exactly_once": True,
                "candidate_samples_per_station": 30_000,
                "reference_rms_floor": 1.0e-20,
                "normalized_rmse_maximum": 0.02,
                "rms_ratio": [0.98, 1.02],
                "absolute_peak_ratio": [0.95, 1.05],
                "zero_lag_pearson_minimum": 0.995,
                "cross_correlation_lags": [-2, -1, 0, 1, 2],
                "best_lag": 0,
                "finite_values_required": True,
                "unchanged_from_exp0010_except_reference_processing_identity": True,
            },
            "resource_and_execution_boundary": {
                "registration_before_implementation": True,
                "public_implementation_and_cross_language_fixture_must_merge_before_"
                "binding": True,
                "production_export_invocations_per_bound_attempt": 1,
                "offline_evaluator_invocations_per_bound_attempt": 1,
                "partial_output_inspection": False,
                "network_access_during_scientific_execution": False,
                "maximum_total_private_artifact_bytes": 268_435_456,
                "old_exp0008_exp0009_or_exp0010_artifact_reuse": False,
            },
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
    )
    target.validate_registration(registration)
    changed = copy.deepcopy(registration)
    changed["independent_reference_processing"]["pre_filt_hz"] = [0.25, 0.4, 22, 25]
    with pytest.raises(target.StageTwoError, match="reference processing changed"):
        target.validate_registration(changed)
    changed = copy.deepcopy(registration)
    changed["experiment_id"] = "EXP-0010"
    with pytest.raises(target.StageTwoError, match="identity changed"):
        target.validate_registration(changed)


def _registration_correction() -> dict[str, Any]:
    return {
        "schema_version": target.REGISTRATION_CORRECTION_SCHEMA,
        "experiment_id": "EXP-0011",
        "date_registered": "2026-08-25",
        "status": (
            "registered_after_invalid_pre_metric_attempt_before_corrected_"
            "implementation_or_private_reaccess"
        ),
        "durable_decision": "ADR-0052",
        "source_registration": {
            "schema_version": target.REGISTRATION_SCHEMA,
            "sha256": target.REGISTRATION_SHA256,
            "immutable": True,
        },
        "invalid_attempt": {
            "attempt_id": "exp0011-bounded-target-1787696850",
            "execution_binding_sha256": (
                "3882d5e50f64969eb50ffb23f43801045dd00c14b5e53de6bd9a6cb1a0415ad5"
            ),
            "production_export_invocations": 1,
            "production_export_exit": 0,
            "production_export_sealed_and_nonreusable": True,
            "offline_evaluator_invocations": 1,
            "offline_evaluator_exit": 1,
            "typed_error": "evalresp did not return the exact registered FFT grid",
            "aggregate_created": False,
            "diagnostic_directory_created": False,
            "metric_or_mapping_report_observed": False,
            "scientific_result": False,
        },
        "contradiction": {
            "field_path": "independent_reference_processing.fft_identity",
            "original_value": target.ORIGINAL_FFT_IDENTITY,
            "effective_value": target.FFT_IDENTITY,
            "original_failure": (
                "default_next_fast_len_can_be_odd_while_ObsPy_get_evalresp_"
                "response_always_includes_sample_interval_Nyquist"
            ),
            "effective_algorithm": (
                "repeat_default_scipy_next_fast_len_from_twice_n_or_prior_odd_"
                "plus_one_until_the_first_even_result"
            ),
            "minimum_padding_factor": 2,
            "exact_evalresp_and_numpy_rfft_grid_equality_required": True,
            "nyquist_bin_required": True,
            "nyquist_imaginary_relative_tolerance": 1.0e-12,
            "thresholds_changed": False,
            "production_science_changed": False,
            "corpus_or_slice_changed": False,
            "combined_transfer_equation_changed": False,
            "reference_response_target_or_delay_changed": False,
            "edge_review_or_claim_changed": False,
        },
        "public_counterexample": {
            "provider_data": False,
            "native_samples": 257,
            "twice_native_samples": 514,
            "default_next_fast_len": 525,
            "default_next_fast_len_is_odd": True,
            "obspy_evalresp_last_frequency_hz": 50.0,
            "numpy_rfft_last_frequency_hz": 49.904761904761905,
            "grids_equal": False,
            "typed_refusal_reproduced": True,
            "private_value_or_size_used": False,
        },
        "pre_corrected_implementation_state": {},
        "execution_rule": {
            "original_registration_and_correction_both_required": True,
            "exact_hash_binding_required": True,
            "corrected_public_implementation_and_gate_must_merge_before_rebinding": (
                True
            ),
            "new_additive_execution_binding_must_merge_before_private_reaccess": (True),
            "entirely_new_verified_empty_no_clobber_parent_required": True,
            "invalid_production_export_reuse": False,
            "unlisted_field_change_authorized": False,
            "same_exp0011_identity_retained": True,
        },
        "claim_limits": {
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
    }


def test_registration_correction_is_mandatory_and_narrow() -> None:
    correction = _registration_correction()
    target.validate_registration_correction(correction)
    changed = copy.deepcopy(correction)
    changed["contradiction"]["effective_value"] = target.ORIGINAL_FFT_IDENTITY
    with pytest.raises(target.StageTwoError, match="FFT contradiction changed"):
        target.validate_registration_correction(changed)
    changed = copy.deepcopy(correction)
    changed["execution_rule"]["invalid_production_export_reuse"] = True
    with pytest.raises(target.StageTwoError, match="execution rule changed"):
        target.validate_registration_correction(changed)


def _registration_correction_2() -> dict[str, Any]:
    return {
        "schema_version": target.REGISTRATION_CORRECTION_2_SCHEMA,
        "experiment_id": "EXP-0011",
        "date_registered": "2026-08-25",
        "status": (
            "registered_after_second_invalid_pre_metric_attempt_before_exact_"
            "frequency_implementation_or_private_reaccess"
        ),
        "durable_decision": "ADR-0053",
        "source_registration": {
            "schema_version": target.REGISTRATION_SCHEMA,
            "sha256": target.REGISTRATION_SHA256,
            "immutable": True,
        },
        "source_correction_1": {
            "schema_version": target.REGISTRATION_CORRECTION_SCHEMA,
            "sha256": target.REGISTRATION_CORRECTION_SHA256,
            "immutable": True,
            "effective_fft_identity_retained": target.FFT_IDENTITY,
        },
        "second_invalid_attempt": {
            "execution_binding_sha256": (
                "215b3ac3185c2772a5984fb10e2caa0969ebed4ee40dc5077956c59ef39bfdcc"
            ),
            "corrected_public_merge_commit": (
                "7d8eb48bad28e07d78ce0e8579a846bd6a3e76f3"
            ),
            "corrected_public_tree": ("51dc419a1995cfaf376dc8f59a808d1c2c1c0b6d"),
            "fresh_parent_verified_empty_before_execution": True,
            "receipt_stage_one_and_33_objects_reverified": True,
            "production_export_invocations": 1,
            "production_export_exit": 0,
            "production_export_freshly_generated": True,
            "production_export_matches_prior_deterministic_hash": True,
            "prior_invalid_production_export_reused": False,
            "production_export_sealed_and_nonreusable": True,
            "offline_evaluator_invocations": 1,
            "offline_evaluator_exit": 1,
            "typed_error": "evalresp did not return the exact registered FFT grid",
            "aggregate_created": False,
            "diagnostic_directory_created": False,
            "metric_or_mapping_report_observed": False,
            "private_waveform_value_or_segment_length_inspected": False,
            "old_sealed_artifact_opened_or_reused": False,
            "network_access_used": False,
            "scientific_result": False,
        },
        "contradiction": {
            "field_path": "independent_reference_processing.evalresp_identity",
            "original_value": target.ORIGINAL_EVALRESP_IDENTITY,
            "effective_value": target.EVALRESP_IDENTITY,
            "original_failure": (
                "ObsPy_get_evalresp_response_constructs_linspace_frequencies_that_"
                "can_differ_by_floating_point_rounding_from_numpy_rfftfreq_even_"
                "when_nfft_is_even"
            ),
            "effective_algorithm": (
                "construct_numpy_rfftfreq_once_then_supply_that_exact_array_to_"
                "ObsPy_get_evalresp_response_for_frequencies_and_the_independent_"
                "target"
            ),
            "exact_shared_frequency_array_required": True,
            "frequency_tolerance_or_ulp_acceptance": False,
            "frequency_interpolation": False,
            "frequency_relabeling": False,
            "response_length_must_equal_frequency_length": True,
            "source_correction_1_even_fft_rule_retained": True,
            "nyquist_bin_required": True,
            "nyquist_imaginary_relative_tolerance": 1.0e-12,
            "thresholds_changed": False,
            "production_science_changed": False,
            "corpus_or_slice_changed": False,
            "combined_transfer_equation_changed": False,
            "reference_response_target_or_delay_changed": False,
            "edge_review_or_claim_changed": False,
        },
        "public_counterexample": {
            "provider_data": False,
            "private_value_or_segment_length_used": False,
            "native_lengths_scanned_inclusive": [1, 100_000],
            "distinct_even_next_fast_lengths": 1_197,
            "mismatching_even_next_fast_lengths": 344,
            "first_native_samples": 7,
            "first_even_nfft": 14,
            "different_bins": 6,
            "first_obspy_linspace_frequency_hz": 7.142857142857143,
            "first_numpy_rfftfreq_frequency_hz": 7.142857142857142,
            "first_maximum_absolute_difference_hz": 7.105427357601002e-15,
            "scan_maximum_absolute_difference_hz": 1.4210854715202004e-14,
            "arrays_exactly_equal": False,
            "typed_refusal_reproduced": True,
            "obspy_frequency_constructor": (
                "numpy.linspace(0,1/(2*sample_interval),floor(nfft/2)+1,float64)"
            ),
            "numpy_frequency_constructor": ("numpy.fft.rfftfreq(nfft,sample_interval)"),
        },
        "pre_exact_frequency_implementation_state": {
            "original_public_implementation_pull_request": 104,
            "even_grid_correction_pull_request": 105,
            "even_grid_public_merge_commit": (
                "7d8eb48bad28e07d78ce0e8579a846bd6a3e76f3"
            ),
            "two_private_attempts_occurred": True,
            "scientific_metric_or_result_observed": False,
            "private_reaccess_after_second_typed_failure": False,
            "old_exp0008_exp0009_or_exp0010_artifact_reuse": False,
            "prior_exp0011_artifact_reuse": False,
            "provider_listing_request_download_or_substitution": False,
            "protected_access": False,
            "allowed_evidence": (
                "typed_error_artifact_existence_and_size_hash_only_plus_project_"
                "authored_public_frequency_constructor_scan"
            ),
        },
        "execution_rule": {
            "original_registration_and_both_corrections_required": True,
            "exact_hash_binding_required": True,
            "exact_frequency_public_implementation_and_gate_must_merge_before_"
            "rebinding": True,
            "new_additive_execution_binding_must_merge_before_private_reaccess": (True),
            "entirely_new_verified_empty_no_clobber_parent_required": True,
            "first_invalid_production_export_reuse": False,
            "second_invalid_production_export_reuse": False,
            "unlisted_field_change_authorized": False,
            "same_exp0011_identity_retained": True,
        },
        "claim_limits": {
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
    }


def test_registration_correction_2_is_mandatory_and_narrow() -> None:
    correction = _registration_correction_2()
    target.validate_registration_correction_2(correction)
    changed = copy.deepcopy(correction)
    changed["contradiction"]["frequency_tolerance_or_ulp_acceptance"] = True
    with pytest.raises(target.StageTwoError, match="exact-frequency contradiction"):
        target.validate_registration_correction_2(changed)
    changed = copy.deepcopy(correction)
    changed["execution_rule"]["second_invalid_production_export_reuse"] = True
    with pytest.raises(target.StageTwoError, match="exact-frequency execution rule"):
        target.validate_registration_correction_2(changed)
    changed = copy.deepcopy(correction)
    changed["second_invalid_attempt"]["metric_or_mapping_report_observed"] = True
    with pytest.raises(target.StageTwoError, match="second invalid-attempt"):
        target.validate_registration_correction_2(changed)
