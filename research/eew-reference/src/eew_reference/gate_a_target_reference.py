"""Frozen EXP-0011 bounded-target raw-record Gate-A evaluator.

The production export, record/sample ownership, uninterrupted segment
topology, response grids, natural limits, and review rules are inherited from
EXP-0010.  The sole scientific change is the finalized offline reference: one
bounded frequency-domain transfer composes the independently evaluated full
instrument response with the declared 0.5--20 Hz target and fixed residual
delay.  It never materializes an unconstrained inverse response.
"""

from __future__ import annotations

import argparse
import json
import math
import platform
import shutil
import sys
import warnings
from dataclasses import dataclass, field
from typing import Any, Final

import numpy as np
import numpy.typing as npt
import obspy  # type: ignore[import-untyped]
import scipy  # type: ignore[import-untyped]
from scipy import fft, signal

from eew_reference import gate_a_record_reference as record
from eew_reference import gate_a_stage_two as legacy

JsonObject = legacy.JsonObject
FloatArray = legacy.FloatArray
ComplexArray = npt.NDArray[np.complex128]
StageTwoError = legacy.StageTwoError

RESULT_SCHEMA: Final = "eew.gate-a-record-target-reference-result/1"
EVALUATOR_IDENTITY: Final = "eew-reference/gate-a-record-target-reference/1"
REGISTRATION_SCHEMA: Final = "eew.exp0011-bounded-target-reference-registration/1"
REGISTRATION_SHA256: Final = (
    "08a086b47fd3700e5dfaf676796dc645a66349bde08b9b0413b412655e47f338"
)
REGISTRATION_CORRECTION_SCHEMA: Final = (
    "eew.exp0011-bounded-target-reference-registration-correction/1"
)
REGISTRATION_CORRECTION_SHA256: Final = (
    "999154881a155fde430fa93be71df0952857c5c495c1acd66cd295e436306e17"
)
REGISTRATION_CORRECTION_2_SCHEMA: Final = (
    "eew.exp0011-bounded-target-reference-registration-correction/2"
)
REGISTRATION_CORRECTION_2_SHA256: Final = (
    "2adc3deb7770f9cd0e820527933d292474acfb138fd582eb8935f08400e5c09e"
)
EXP0010_REGISTRATION_SHA256: Final = (
    "696d15cdc04d4210573bfd783e6eff3d6c61153b2c77694b15de837ccef4b260"
)
EXP0010_CORRECTION_SHA256: Final = (
    "e034cd936c1022fb1f466578e8733c9af9cc28cd3e686f0fad30a5c97d8c82d7"
)
RESULT_HASH_DOMAIN: Final = b"eew-gate-a-exp0011-bounded-target-evaluation-v1\0"
REFERENCE_IDENTITY: Final = "evalresp-composed-bounded-target/1"
ORIGINAL_FFT_IDENTITY: Final = (
    "scipy.fft.next_fast_len_of_twice_native_segment_then_numpy_rfft_irfft/1"
)
FFT_IDENTITY: Final = (
    "scipy.fft.first-even-next-fast-len-at-or-above-twice-native-segment/2"
)
ORIGINAL_EVALRESP_IDENTITY: Final = "ObsPy-1.5.0-Response.get_evalresp_response/1"
EVALRESP_IDENTITY: Final = (
    "ObsPy-1.5.0-Response.get_evalresp_response_for_frequencies-on-exact-"
    "numpy-rfftfreq/2"
)
TARGET_DESIGN_IDENTITY: Final = "scipy.signal.butter+sosfreqz/1.18.0"
ANTI_ALIAS_IDENTITY: Final = "scipy.signal.firwin+lfilter/1.18.0"
SAMPLE_RATE_HZ: Final = 100.0
HIGH_PASS_HZ: Final = 0.5
LOW_PASS_HZ: Final = 20.0
FILTER_ORDER: Final = 4
ANTI_ALIAS_TAPS: Final = 65
NYQUIST_IMAGINARY_RELATIVE_TOLERANCE: Final = 1.0e-12


def _require_runtime() -> None:
    expected = {
        "python": "3.14",
        "numpy": "2.5.2",
        "scipy": "1.18.0",
        "obspy": "1.5.0",
    }
    observed = {
        "python": f"{sys.version_info.major}.{sys.version_info.minor}",
        "numpy": np.__version__,
        "scipy": scipy.__version__,
        "obspy": obspy.__version__,
    }
    if observed != expected:
        raise StageTwoError(
            f"EXP-0011 requires runtime {expected}, observed {observed}"
        )


def _even_next_fast_len(native_samples: int) -> int:
    """Return the first even default SciPy fast length at least twice ``n``."""
    if native_samples <= 0 or native_samples > sys.maxsize // 2:
        raise StageTwoError("EXP-0011 native segment length is outside its bound")
    minimum = 2 * native_samples
    while True:
        candidate = int(fft.next_fast_len(minimum))
        if candidate < minimum:
            raise StageTwoError("SciPy next-fast length is below its requested minimum")
        if candidate % 2 == 0:
            return candidate
        if candidate >= sys.maxsize:
            raise StageTwoError("EXP-0011 even next-fast length overflows")
        minimum = candidate + 1


def _target_sections() -> tuple[FloatArray, FloatArray]:
    high = signal.butter(
        FILTER_ORDER,
        HIGH_PASS_HZ,
        btype="highpass",
        fs=SAMPLE_RATE_HZ,
        output="sos",
    )
    low = signal.butter(
        FILTER_ORDER,
        LOW_PASS_HZ,
        btype="lowpass",
        fs=SAMPLE_RATE_HZ,
        output="sos",
    )
    return (
        np.asarray(high, dtype=np.float64),
        np.asarray(low, dtype=np.float64),
    )


def _anti_alias_filter() -> FloatArray:
    return np.asarray(
        signal.firwin(
            ANTI_ALIAS_TAPS,
            LOW_PASS_HZ,
            window="hamming",
            pass_zero="lowpass",
            fs=SAMPLE_RATE_HZ,
            scale=True,
        ),
        dtype=np.float64,
    )


def _combined_transfer(
    response: Any,
    sample_interval_seconds: float,
    nfft: int,
    output_unit: str,
    residual_delay_seconds: float,
) -> tuple[ComplexArray, FloatArray, list[str]]:
    """Compose the exact registered target with one complete evalresp grid."""
    if sample_interval_seconds != 1.0 / SAMPLE_RATE_HZ:
        raise StageTwoError("EXP-0011 reference segment is not exactly 100 Hz")
    if nfft <= 0 or nfft % 2 != 0:
        raise StageTwoError("EXP-0011 reference FFT length must be positive and even")
    if output_unit not in {"ACC", "VEL"}:
        raise StageTwoError("EXP-0011 reference output unit is unsupported")
    if not math.isfinite(residual_delay_seconds):
        raise StageTwoError("EXP-0011 residual delay must be finite")

    frequency_values = np.asarray(
        np.fft.rfftfreq(nfft, sample_interval_seconds),
        dtype=np.float64,
    )
    expected_shape = (nfft // 2 + 1,)
    if frequency_values.shape != expected_shape:
        raise StageTwoError("NumPy did not construct the registered RFFT grid")

    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        observed_response = response.get_evalresp_response_for_frequencies(
            frequency_values,
            output=output_unit,
        )
    response_values = np.asarray(observed_response, dtype=np.complex128)
    if response_values.shape != expected_shape:
        raise StageTwoError("evalresp did not return the registered response shape")
    if (
        not np.isfinite(response_values.real).all()
        or not np.isfinite(response_values.imag).all()
    ):
        raise StageTwoError("evalresp returned a non-finite response")
    if np.any(response_values[1:] == 0.0):
        raise StageTwoError("evalresp returned a zero non-DC response bin")

    high, low = _target_sections()
    high_grid, high_response = signal.sosfreqz(
        high,
        worN=frequency_values,
        fs=SAMPLE_RATE_HZ,
    )
    low_grid, low_response = signal.sosfreqz(
        low,
        worN=frequency_values,
        fs=SAMPLE_RATE_HZ,
    )
    grid_tolerance = 4.0 * np.finfo(np.float64).eps * SAMPLE_RATE_HZ
    if (
        high_grid.shape != frequency_values.shape
        or low_grid.shape != frequency_values.shape
        or float(np.max(np.abs(high_grid - frequency_values))) > grid_tolerance
        or float(np.max(np.abs(low_grid - frequency_values))) > grid_tolerance
    ):
        raise StageTwoError("SciPy target filters changed the registered FFT grid")
    target = np.asarray(high_response * low_response, dtype=np.complex128)
    target *= np.exp(-2.0j * np.pi * frequency_values * residual_delay_seconds)
    transfer = np.zeros(expected_shape, dtype=np.complex128)
    transfer[1:] = target[1:] / response_values[1:]
    transfer[0] = 0.0j
    if not np.isfinite(transfer.real).all() or not np.isfinite(transfer.imag).all():
        raise StageTwoError("EXP-0011 combined transfer is non-finite")

    nyquist = transfer[-1]
    nyquist_scale = max(float(np.max(np.abs(transfer))), np.finfo(np.float64).tiny)
    if abs(float(nyquist.imag)) > (
        NYQUIST_IMAGINARY_RELATIVE_TOLERANCE * nyquist_scale
    ):
        raise StageTwoError(
            "EXP-0011 combined transfer violates Nyquist reality tolerance"
        )
    transfer[-1] = complex(float(nyquist.real), 0.0)
    return transfer, frequency_values, [str(item.message) for item in caught]


def process_reference_trace(
    work: Any,
    inventory: Any,
    output_unit: str,
    residual_delay_seconds: float,
) -> tuple[FloatArray, list[str]]:
    """Apply the registered finalized combined transfer and causal decimator."""
    values = np.asarray(work.data, dtype=np.float64)
    if values.ndim != 1 or values.size == 0 or not np.isfinite(values).all():
        raise StageTwoError("EXP-0011 raw reference segment is invalid")
    sample_interval = float(work.stats.delta)
    if sample_interval != 1.0 / SAMPLE_RATE_HZ:
        raise StageTwoError("EXP-0011 raw reference segment is not exactly 100 Hz")
    response = inventory.get_response(work.id, work.stats.starttime)
    nfft = _even_next_fast_len(int(values.size))
    if nfft < 2 * values.size:
        raise StageTwoError("EXP-0011 FFT padding is below the registered minimum")
    transfer, _, processing_warnings = _combined_transfer(
        response,
        sample_interval,
        nfft,
        output_unit,
        residual_delay_seconds,
    )
    spectrum = np.asarray(np.fft.rfft(values, n=nfft), dtype=np.complex128)
    corrected_spectrum = spectrum * transfer
    if (
        not np.isfinite(corrected_spectrum.real).all()
        or not np.isfinite(corrected_spectrum.imag).all()
    ):
        raise StageTwoError("EXP-0011 corrected spectrum is non-finite")
    corrected_spectrum[-1] = complex(float(corrected_spectrum[-1].real), 0.0)
    corrected = np.asarray(
        np.fft.irfft(corrected_spectrum, n=nfft)[: values.size],
        dtype=np.float64,
    )
    anti_aliased = np.asarray(
        signal.lfilter(_anti_alias_filter(), [1.0], corrected),
        dtype=np.float64,
    )
    if anti_aliased.shape != values.shape or not np.isfinite(anti_aliased).all():
        raise StageTwoError("EXP-0011 processed reference values are invalid")
    return anti_aliased, processing_warnings


def processing_contract() -> JsonObject:
    """Return the public, value-independent EXP-0011 processing identity."""
    return {
        "identity": REFERENCE_IDENTITY,
        "fft_identity": FFT_IDENTITY,
        "fft_padding_minimum_factor": 2,
        "fft_length_even_required": True,
        "evalresp_identity": EVALRESP_IDENTITY,
        "target_high_pass_order": FILTER_ORDER,
        "target_high_pass_hz": HIGH_PASS_HZ,
        "target_low_pass_order": FILTER_ORDER,
        "target_low_pass_hz": LOW_PASS_HZ,
        "target_design_identity": TARGET_DESIGN_IDENTITY,
        "combined_transfer_dc": 0,
        "nyquist_imaginary_relative_tolerance": (NYQUIST_IMAGINARY_RELATIVE_TOLERANCE),
        "water_level": None,
        "pre_filt_hz": None,
        "zero_mean": False,
        "time_taper": False,
        "frequency_taper": False,
        "anti_alias_taps": ANTI_ALIAS_TAPS,
        "anti_alias_window": "hamming",
        "anti_alias_cutoff_hz": LOW_PASS_HZ,
        "anti_alias_identity": ANTI_ALIAS_IDENTITY,
        "decimation_identity": ("causal_100_to_50_semantic_index_factor_two/1"),
        "finalized_noncausal_reference": True,
        "production_runtime_fallback": False,
    }


def _require_exact_sha(value: str, expected: str, label: str) -> None:
    if value != expected:
        raise StageTwoError(f"{label} does not match the frozen registration")


def validate_registration(registration: JsonObject) -> None:
    """Reject changes to the hash-bound pre-implementation EXP-0011 contract."""
    record._require_exact_fields(
        registration,
        {
            "schema_version",
            "experiment_id",
            "date_registered",
            "status",
            "durable_decision",
            "predecessor",
            "registration_state",
            "public_audit",
            "evidence_class",
            "inherited_contract",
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
        "EXP-0011 registration",
    )
    if (
        registration.get("schema_version") != REGISTRATION_SCHEMA
        or registration.get("experiment_id") != "EXP-0011"
        or registration.get("date_registered") != "2026-08-25"
        or registration.get("status")
        != "registered_before_implementation_or_private_access"
    ):
        raise StageTwoError("EXP-0011 registration identity changed")

    inherited = legacy._object(
        registration.get("inherited_contract"), "EXP-0011 inherited contract"
    )
    if (
        inherited.get("exp0010_registration_sha256") != EXP0010_REGISTRATION_SHA256
        or inherited.get("exp0010_correction_1_sha256") != EXP0010_CORRECTION_SHA256
        or inherited.get("sole_scientific_change")
        != "independent_finalized_reference_processing_identity"
        or inherited.get("old_registration_or_result_mutated") is not False
    ):
        raise StageTwoError("EXP-0011 inherited contract changed")

    processing = legacy._object(
        registration.get("independent_reference_processing"),
        "EXP-0011 reference processing",
    )
    expected_processing: JsonObject = {
        "identity": REFERENCE_IDENTITY,
        "evaluator_identity": EVALUATOR_IDENTITY,
        "result_schema": RESULT_SCHEMA,
        "runtime": {
            "python": "3.14",
            "numpy": "2.5.2",
            "scipy": "1.18.0",
            "obspy": "1.5.0",
        },
        "input": "exact_record_aware_uninterrupted_raw_count_segment",
        "output_unit_by_station": {"GSC": "ACC", "PASC": "VEL"},
        "fft_identity": ORIGINAL_FFT_IDENTITY,
        "fft_padding_minimum_factor": 2,
        "evalresp_identity": ORIGINAL_EVALRESP_IDENTITY,
        "target_high_pass_order": FILTER_ORDER,
        "target_high_pass_hz": HIGH_PASS_HZ,
        "target_low_pass_order": FILTER_ORDER,
        "target_low_pass_hz": LOW_PASS_HZ,
        "target_design_identity": TARGET_DESIGN_IDENTITY,
        "known_residual_delay_source": "production_declared_no_fit",
        "combined_transfer_equation": (
            "C_f_equals_H_highpass_f_times_H_lowpass_f_times_exp_minus_i_2pi_f_"
            "residual_delay_divided_by_evalresp_R_f"
        ),
        "dc_combined_transfer": 0,
        "nonzero_response_bins_must_be_finite_and_nonzero": True,
        "combined_transfer_and_output_must_be_finite": True,
        "nyquist_imaginary_relative_tolerance": (NYQUIST_IMAGINARY_RELATIVE_TOLERANCE),
        "nyquist_output_made_exactly_real_after_tolerance_check": True,
        "water_level": None,
        "pre_filt_hz": None,
        "zero_mean": False,
        "time_taper": False,
        "frequency_taper": False,
        "response_inverse_materialized_before_target": False,
        "production_coefficients_used_by_reference": False,
        "production_values_used_by_reference": False,
        "anti_alias_taps": ANTI_ALIAS_TAPS,
        "anti_alias_window": "hamming",
        "anti_alias_cutoff_hz": LOW_PASS_HZ,
        "anti_alias_identity": ANTI_ALIAS_IDENTITY,
        "decimation_identity": ("causal_100_to_50_semantic_index_factor_two/1"),
        "orientation_identity": "StationXML-azimuth-dip-direction-rows-only/1",
        "finalized_noncausal_reference": True,
        "production_runtime_fallback": False,
    }
    if processing != expected_processing:
        raise StageTwoError("EXP-0011 independent reference processing changed")

    production = legacy._object(
        registration.get("production_candidate"), "EXP-0011 production candidate"
    )
    if (
        production.get("scientific_chain_changed") is not False
        or production.get("export_schema") != "eew.gate-a-coverage-export/9"
        or production.get("exporter_identity") != "eew-core/gate-a-coverage-export/9"
        or production.get("native_sample_period_nanos") != 10_000_000
        or production.get("output_sample_period_nanos") != 20_000_000
        or production.get("resampling_factor") != 2
    ):
        raise StageTwoError("EXP-0011 production candidate changed")

    alignment = legacy._object(
        registration.get("reference_alignment"), "EXP-0011 alignment"
    )
    if (
        alignment.get("identity") != record.ALIGNMENT_IDENTITY
        or alignment.get("one_to_one_mapping_required_for_every_candidate") is not True
        or alignment.get("full_decode_must_reproduce_header_only_topology") is not True
        or alignment.get("transport_record_boundary_resets_signal_state") is not False
        or alignment.get("waveform_interpolation") is not False
        or alignment.get("fractional_grid_shift") is not False
        or alignment.get("fitted_shift") is not False
        or alignment.get("timestamp_relabeling") is not False
        or alignment.get("outcome_selected_exclusion") is not False
        or alignment.get("added_reference_signal_delay_nanos") != 0
    ):
        raise StageTwoError("EXP-0011 reference alignment changed")

    topology = legacy._object(
        registration.get("reference_segment_topology"), "EXP-0011 topology"
    )
    if (
        topology.get("identity") != record.SEGMENT_IDENTITY
        or topology.get(
            "identity_to_processed_segment_index_table_hashed_before_amplitude_access"
        )
        is not True
        or topology.get("amplitude_mutation_changes_plan_hash") is not False
    ):
        raise StageTwoError("EXP-0011 reference topology changed")

    data = legacy._object(
        registration.get("data_and_splits"), "EXP-0011 data and splits"
    )
    if (
        data.get("receipt_sha256")
        != "8322683c85aacc2711308d1e5b23e0e3cfa9ab43148f0264b0276bbdede89185"
        or data.get("run_configuration_sha256")
        != "6edd782110e7a11f3ea6b54f84838f897eb4cd6ce3f91bf61399824d886687cd"
        or data.get("native_sample_rate_hz") != 100
        or data.get("target_sample_rate_hz") != 50
        or data.get("protected_holdout") is not False
        or data.get("new_object_listing_download_substitution_or_expansion_authorized")
        is not False
    ):
        raise StageTwoError("EXP-0011 data contract changed")

    limits = legacy._object(
        registration.get("natural_record_limits"), "EXP-0011 natural limits"
    )
    if (
        limits.get("all_candidate_targets_must_map_exactly_once") is not True
        or limits.get("candidate_samples_per_station") != 30_000
        or limits.get("reference_rms_floor") != 1.0e-20
        or limits.get("normalized_rmse_maximum") != 0.02
        or limits.get("rms_ratio") != [0.98, 1.02]
        or limits.get("absolute_peak_ratio") != [0.95, 1.05]
        or limits.get("zero_lag_pearson_minimum") != 0.995
        or limits.get("cross_correlation_lags") != [-2, -1, 0, 1, 2]
        or limits.get("best_lag") != 0
        or limits.get("finite_values_required") is not True
        or limits.get("unchanged_from_exp0010_except_reference_processing_identity")
        is not True
    ):
        raise StageTwoError("EXP-0011 natural limits changed")

    execution = legacy._object(
        registration.get("resource_and_execution_boundary"),
        "EXP-0011 execution boundary",
    )
    if (
        execution.get("registration_before_implementation") is not True
        or execution.get(
            "public_implementation_and_cross_language_fixture_must_merge_before_binding"
        )
        is not True
        or execution.get("production_export_invocations_per_bound_attempt") != 1
        or execution.get("offline_evaluator_invocations_per_bound_attempt") != 1
        or execution.get("partial_output_inspection") is not False
        or execution.get("network_access_during_scientific_execution") is not False
        or execution.get("maximum_total_private_artifact_bytes") != 268_435_456
        or execution.get("old_exp0008_exp0009_or_exp0010_artifact_reuse") is not False
    ):
        raise StageTwoError("EXP-0011 execution boundary changed")
    record._exact_false_claims(
        registration.get("claim_limits"), "EXP-0011 claim limits"
    )


def validate_registration_correction(correction: JsonObject) -> None:
    """Reject any broadening of the additive ADR-0052 correction."""
    record._require_exact_fields(
        correction,
        {
            "schema_version",
            "experiment_id",
            "date_registered",
            "status",
            "durable_decision",
            "source_registration",
            "invalid_attempt",
            "contradiction",
            "public_counterexample",
            "pre_corrected_implementation_state",
            "execution_rule",
            "claim_limits",
        },
        "EXP-0011 registration correction",
    )
    if (
        correction.get("schema_version") != REGISTRATION_CORRECTION_SCHEMA
        or correction.get("experiment_id") != "EXP-0011"
        or correction.get("date_registered") != "2026-08-25"
        or correction.get("status")
        != "registered_after_invalid_pre_metric_attempt_before_corrected_"
        "implementation_or_private_reaccess"
        or correction.get("durable_decision") != "ADR-0052"
    ):
        raise StageTwoError("EXP-0011 registration correction identity changed")

    record._exact_object(
        correction.get("source_registration"),
        {
            "schema_version": REGISTRATION_SCHEMA,
            "sha256": REGISTRATION_SHA256,
            "immutable": True,
        },
        "EXP-0011 corrected source registration",
    )
    record._exact_object(
        correction.get("contradiction"),
        {
            "field_path": "independent_reference_processing.fft_identity",
            "original_value": ORIGINAL_FFT_IDENTITY,
            "effective_value": FFT_IDENTITY,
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
            "nyquist_imaginary_relative_tolerance": (
                NYQUIST_IMAGINARY_RELATIVE_TOLERANCE
            ),
            "thresholds_changed": False,
            "production_science_changed": False,
            "corpus_or_slice_changed": False,
            "combined_transfer_equation_changed": False,
            "reference_response_target_or_delay_changed": False,
            "edge_review_or_claim_changed": False,
        },
        "EXP-0011 corrected FFT contradiction",
    )
    record._exact_object(
        correction.get("public_counterexample"),
        {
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
        "EXP-0011 public odd-grid counterexample",
    )
    attempt = legacy._object(
        correction.get("invalid_attempt"), "EXP-0011 invalid attempt"
    )
    if (
        attempt.get("execution_binding_sha256")
        != "3882d5e50f64969eb50ffb23f43801045dd00c14b5e53de6bd9a6cb1a0415ad5"
        or attempt.get("production_export_invocations") != 1
        or attempt.get("production_export_exit") != 0
        or attempt.get("production_export_sealed_and_nonreusable") is not True
        or attempt.get("offline_evaluator_invocations") != 1
        or attempt.get("offline_evaluator_exit") != 1
        or attempt.get("typed_error")
        != "evalresp did not return the exact registered FFT grid"
        or attempt.get("aggregate_created") is not False
        or attempt.get("diagnostic_directory_created") is not False
        or attempt.get("metric_or_mapping_report_observed") is not False
        or attempt.get("scientific_result") is not False
    ):
        raise StageTwoError("EXP-0011 invalid-attempt boundary changed")
    execution = legacy._object(
        correction.get("execution_rule"), "EXP-0011 corrected execution rule"
    )
    if (
        execution.get("original_registration_and_correction_both_required") is not True
        or execution.get("exact_hash_binding_required") is not True
        or execution.get(
            "corrected_public_implementation_and_gate_must_merge_before_rebinding"
        )
        is not True
        or execution.get(
            "new_additive_execution_binding_must_merge_before_private_reaccess"
        )
        is not True
        or execution.get("entirely_new_verified_empty_no_clobber_parent_required")
        is not True
        or execution.get("invalid_production_export_reuse") is not False
        or execution.get("unlisted_field_change_authorized") is not False
        or execution.get("same_exp0011_identity_retained") is not True
    ):
        raise StageTwoError("EXP-0011 corrected execution rule changed")
    record._exact_object(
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
        "EXP-0011 correction claim limits",
    )


def validate_registration_correction_2(correction: JsonObject) -> None:
    """Reject any broadening of the additive ADR-0053 correction."""
    record._require_exact_fields(
        correction,
        {
            "schema_version",
            "experiment_id",
            "date_registered",
            "status",
            "durable_decision",
            "source_registration",
            "source_correction_1",
            "second_invalid_attempt",
            "contradiction",
            "public_counterexample",
            "pre_exact_frequency_implementation_state",
            "execution_rule",
            "claim_limits",
        },
        "EXP-0011 registration correction 2",
    )
    if (
        correction.get("schema_version") != REGISTRATION_CORRECTION_2_SCHEMA
        or correction.get("experiment_id") != "EXP-0011"
        or correction.get("date_registered") != "2026-08-25"
        or correction.get("status")
        != "registered_after_second_invalid_pre_metric_attempt_before_exact_"
        "frequency_implementation_or_private_reaccess"
        or correction.get("durable_decision") != "ADR-0053"
    ):
        raise StageTwoError("EXP-0011 registration correction 2 identity changed")

    record._exact_object(
        correction.get("source_registration"),
        {
            "schema_version": REGISTRATION_SCHEMA,
            "sha256": REGISTRATION_SHA256,
            "immutable": True,
        },
        "EXP-0011 correction 2 source registration",
    )
    record._exact_object(
        correction.get("source_correction_1"),
        {
            "schema_version": REGISTRATION_CORRECTION_SCHEMA,
            "sha256": REGISTRATION_CORRECTION_SHA256,
            "immutable": True,
            "effective_fft_identity_retained": FFT_IDENTITY,
        },
        "EXP-0011 correction 2 source correction",
    )
    attempt = legacy._object(
        correction.get("second_invalid_attempt"), "EXP-0011 second invalid attempt"
    )
    if (
        attempt.get("execution_binding_sha256")
        != "215b3ac3185c2772a5984fb10e2caa0969ebed4ee40dc5077956c59ef39bfdcc"
        or attempt.get("corrected_public_merge_commit")
        != "7d8eb48bad28e07d78ce0e8579a846bd6a3e76f3"
        or attempt.get("corrected_public_tree")
        != "51dc419a1995cfaf376dc8f59a808d1c2c1c0b6d"
        or attempt.get("fresh_parent_verified_empty_before_execution") is not True
        or attempt.get("receipt_stage_one_and_33_objects_reverified") is not True
        or attempt.get("production_export_invocations") != 1
        or attempt.get("production_export_exit") != 0
        or attempt.get("production_export_freshly_generated") is not True
        or attempt.get("production_export_matches_prior_deterministic_hash") is not True
        or attempt.get("prior_invalid_production_export_reused") is not False
        or attempt.get("production_export_sealed_and_nonreusable") is not True
        or attempt.get("offline_evaluator_invocations") != 1
        or attempt.get("offline_evaluator_exit") != 1
        or attempt.get("typed_error")
        != "evalresp did not return the exact registered FFT grid"
        or attempt.get("aggregate_created") is not False
        or attempt.get("diagnostic_directory_created") is not False
        or attempt.get("metric_or_mapping_report_observed") is not False
        or attempt.get("private_waveform_value_or_segment_length_inspected")
        is not False
        or attempt.get("old_sealed_artifact_opened_or_reused") is not False
        or attempt.get("network_access_used") is not False
        or attempt.get("scientific_result") is not False
    ):
        raise StageTwoError("EXP-0011 second invalid-attempt boundary changed")
    record._exact_object(
        correction.get("contradiction"),
        {
            "field_path": "independent_reference_processing.evalresp_identity",
            "original_value": ORIGINAL_EVALRESP_IDENTITY,
            "effective_value": EVALRESP_IDENTITY,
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
            "nyquist_imaginary_relative_tolerance": (
                NYQUIST_IMAGINARY_RELATIVE_TOLERANCE
            ),
            "thresholds_changed": False,
            "production_science_changed": False,
            "corpus_or_slice_changed": False,
            "combined_transfer_equation_changed": False,
            "reference_response_target_or_delay_changed": False,
            "edge_review_or_claim_changed": False,
        },
        "EXP-0011 exact-frequency contradiction",
    )
    record._exact_object(
        correction.get("public_counterexample"),
        {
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
        "EXP-0011 public frequency-constructor counterexample",
    )
    record._exact_object(
        correction.get("pre_exact_frequency_implementation_state"),
        {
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
        "EXP-0011 pre-exact-frequency state",
    )
    record._exact_object(
        correction.get("execution_rule"),
        {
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
        "EXP-0011 exact-frequency execution rule",
    )
    record._exact_object(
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
        "EXP-0011 correction 2 claim limits",
    )


@dataclass
class _ProcessingCounter:
    calls: int = 0
    native_samples: int = 0
    fft_lengths: list[int] = field(default_factory=list)

    def __call__(
        self,
        work: Any,
        inventory: Any,
        output_unit: str,
        residual_delay_seconds: float,
    ) -> tuple[FloatArray, list[str]]:
        size = int(np.asarray(work.data).size)
        self.calls += 1
        self.native_samples += size
        self.fft_lengths.append(_even_next_fast_len(size))
        return process_reference_trace(
            work,
            inventory,
            output_unit,
            residual_delay_seconds,
        )


def run(args: argparse.Namespace) -> JsonObject:
    """Execute one exact-bound, fresh, offline EXP-0011 comparison."""
    _require_runtime()
    _require_exact_sha(
        args.registration_sha256,
        REGISTRATION_SHA256,
        "EXP-0011 registration SHA-256",
    )
    _require_exact_sha(
        args.registration_correction_sha256,
        REGISTRATION_CORRECTION_SHA256,
        "EXP-0011 registration correction SHA-256",
    )
    _require_exact_sha(
        args.registration_correction_2_sha256,
        REGISTRATION_CORRECTION_2_SHA256,
        "EXP-0011 registration correction 2 SHA-256",
    )
    _require_exact_sha(
        args.exp0010_registration_sha256,
        EXP0010_REGISTRATION_SHA256,
        "EXP-0010 registration SHA-256",
    )
    _require_exact_sha(
        args.exp0010_registration_correction_sha256,
        EXP0010_CORRECTION_SHA256,
        "EXP-0010 correction SHA-256",
    )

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
    old_registration_path = legacy._absolute_argument_path(
        args.exp0010_registration, "EXP-0010 registration"
    )
    old_correction_path = legacy._absolute_argument_path(
        args.exp0010_registration_correction, "EXP-0010 registration correction"
    )
    registration_path = legacy._absolute_argument_path(
        args.registration, "EXP-0011 registration"
    )
    registration_correction_path = legacy._absolute_argument_path(
        args.registration_correction, "EXP-0011 registration correction"
    )
    registration_correction_2_path = legacy._absolute_argument_path(
        args.registration_correction_2, "EXP-0011 registration correction 2"
    )
    output_path = legacy._absolute_argument_path(args.output, "EXP-0011 output")
    diagnostic_directory = legacy._absolute_argument_path(
        args.diagnostic_directory, "EXP-0011 diagnostic directory"
    )
    for path, label in (
        (object_root, "object root"),
        (receipt_path, "receipt"),
        (evaluation_path, "Stage-1 evaluation"),
        (production_path, "production export"),
    ):
        legacy._require_private_path(path, label, existing=True)
    legacy._require_private_path(output_path, "EXP-0011 output", existing=False)
    legacy._require_private_path(
        diagnostic_directory, "EXP-0011 diagnostic directory", existing=False
    )
    if output_path.exists() or diagnostic_directory.exists():
        raise StageTwoError("EXP-0011 output targets must be new and no-clobber")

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
    old_registration = legacy._read_bound_json(
        old_registration_path,
        args.exp0010_registration_sha256,
        "EXP-0010 registration",
    )
    old_correction = legacy._read_bound_json(
        old_correction_path,
        args.exp0010_registration_correction_sha256,
        "EXP-0010 registration correction",
    )
    registration = legacy._read_bound_json(
        registration_path,
        args.registration_sha256,
        "EXP-0011 registration",
    )
    registration_correction = legacy._read_bound_json(
        registration_correction_path,
        args.registration_correction_sha256,
        "EXP-0011 registration correction",
    )
    registration_correction_2 = legacy._read_bound_json(
        registration_correction_2_path,
        args.registration_correction_2_sha256,
        "EXP-0011 registration correction 2",
    )
    legacy.validate_criteria(criteria)
    record.validate_registration(old_registration)
    record.validate_registration_correction(old_correction)
    validate_registration(registration)
    validate_registration_correction(registration_correction)
    validate_registration_correction_2(registration_correction_2)
    record._validate_lineage(
        production_export,
        configuration,
        args.configuration_sha256,
        receipt,
        args.receipt_sha256,
        evaluation,
        args.stage_one_evaluation_sha256,
        old_registration,
    )
    inherited = legacy._object(registration.get("data_and_splits"), "EXP-0011 data")
    if (
        inherited.get("receipt_sha256") != args.receipt_sha256
        or inherited.get("run_configuration_sha256") != args.configuration_sha256
    ):
        raise StageTwoError("EXP-0011 registration input lineage disagrees")
    for design_value in legacy._array(
        production_export.get("stream_designs"), "stream designs"
    ):
        legacy._validate_stream_design(legacy._object(design_value, "stream design"))

    production = legacy.production_station_data(production_export, configuration)
    processor = _ProcessingCounter()
    reference, alignment = record.record_reference_streams(
        production_export,
        configuration,
        receipt,
        object_root,
        production,
        reference_processor=processor,
    )
    segment_count = legacy._integer(alignment.get("segment_count"), "segment count")
    if processor.calls != segment_count:
        raise StageTwoError("EXP-0011 processor did not run once per segment")
    response = legacy.response_comparisons(
        production_export, configuration, receipt, object_root
    )
    natural, canonical_reference = legacy.natural_comparisons(
        configuration,
        production,
        reference,
        missing_reason=record.MISSING_REASON,
        missing_count_field="missing_record_sample_mappings",
    )
    review = legacy.select_review_slices(criteria, configuration, production)
    plots = legacy.write_review_plots(
        diagnostic_directory,
        review,
        production,
        reference,
        canonical_reference,
        experiment_label="EXP-0011",
        evaluator_identity=EVALUATOR_IDENTITY,
        missing_reason=record.MISSING_REASON,
    )
    try:
        numerical_verdict = record._scientific_verdict(response, natural, alignment)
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
                "registered offline raw-record/source-sample bounded-target response "
                "and natural-record comparison; no detector accuracy, latency, "
                "warning, protected, or operational qualification"
            ),
            "input_sha256": {
                "configuration": args.configuration_sha256,
                "receipt": args.receipt_sha256,
                "stage_one_evaluation": args.stage_one_evaluation_sha256,
                "production_export": args.production_export_sha256,
                "exp0008_criteria": args.criteria_sha256,
                "exp0010_registration": args.exp0010_registration_sha256,
                "exp0010_registration_correction": (
                    args.exp0010_registration_correction_sha256
                ),
                "exp0011_registration": args.registration_sha256,
                "exp0011_registration_correction": (
                    args.registration_correction_sha256
                ),
                "exp0011_registration_correction_2": (
                    args.registration_correction_2_sha256
                ),
            },
            "runtime": {
                **legacy._runtime_versions(),
                "platform": platform.platform(),
                "network_access_used": False,
            },
            "reference_processing": {
                **processing_contract(),
                "processor_invocations": processor.calls,
                "processed_native_samples": processor.native_samples,
                "minimum_fft_length": min(processor.fft_lengths),
                "maximum_fft_length": max(processor.fft_lengths),
                "processor_invocations_equal_segment_count": True,
                "response_inverse_materialized_before_target": False,
                "production_coefficients_used": False,
                "production_values_used": False,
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
    """Build the strict hash-bound EXP-0011 scientific command line."""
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
    parser.add_argument("--exp0010-registration", required=True)
    parser.add_argument("--exp0010-registration-sha256", required=True)
    parser.add_argument("--exp0010-registration-correction", required=True)
    parser.add_argument("--exp0010-registration-correction-sha256", required=True)
    parser.add_argument("--registration", required=True)
    parser.add_argument("--registration-sha256", required=True)
    parser.add_argument("--registration-correction", required=True)
    parser.add_argument("--registration-correction-sha256", required=True)
    parser.add_argument("--registration-correction-2", required=True)
    parser.add_argument("--registration-correction-2-sha256", required=True)
    parser.add_argument("--diagnostic-directory", required=True)
    parser.add_argument("--output", required=True)
    return parser


def main() -> int:
    """CLI entry point for the sole frozen EXP-0011 scientific attempt."""
    try:
        result = run(build_parser().parse_args())
    except (OSError, StageTwoError, ValueError) as error:
        print(f"EXP-0011 comparison failed: {error}", file=sys.stderr)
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
