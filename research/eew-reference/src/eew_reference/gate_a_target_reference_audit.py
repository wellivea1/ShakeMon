"""Public synthetic EXP-0011 bounded-target contract audit.

The audit uses only project-authored signals and the three already registered
bounded-full response families.  Rust remains bound through the immutable
ADR-0050 cross-language vectors, while this module exercises the exact
EXP-0011 combined-transfer processor and the unchanged natural metric limits.
It is component/fault-injection evidence, not a natural-record Gate-A result.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from dataclasses import asdict
from pathlib import Path
from typing import Any, Final

import numpy as np
import obspy  # type: ignore[import-untyped]
import scipy  # type: ignore[import-untyped]
from obspy import Trace, UTCDateTime

from eew_reference import gate_a_contract_audit as predecessor
from eew_reference import gate_a_record_reference as record
from eew_reference import gate_a_target_reference as target
from eew_reference.canonical import canonical_sha256

JsonObject = dict[str, Any]
FloatArray = predecessor.FloatArray

SCHEMA_VERSION: Final = "eew.exp0011-public-bounded-target-contract/3"
AUDIT_IDENTITY: Final = "eew-reference/exp0011-public-bounded-target-audit/3"
EVIDENCE_CLASS: Final = "registered_project_authored_synthetic_fault_injection"
HASH_DOMAIN: Final = b"eew-exp0011-public-bounded-target-audit-v3\0"
V2_SCHEMA_VERSION: Final = "eew.exp0011-public-bounded-target-contract/2"
V2_AUDIT_IDENTITY: Final = "eew-reference/exp0011-public-bounded-target-audit/2"
V2_HASH_DOMAIN: Final = b"eew-exp0011-public-bounded-target-audit-v2\0"
V1_SCHEMA_VERSION: Final = "eew.exp0011-public-bounded-target-contract/1"
V1_AUDIT_IDENTITY: Final = "eew-reference/exp0011-public-bounded-target-audit/1"
V1_HASH_DOMAIN: Final = b"eew-exp0011-public-bounded-target-audit-v1\0"
SOURCE_FIXTURE_SHA256: Final = (
    "4e6555f8d2b819baeffbe7db1cab1d425b6b3465d94ebb9575c5ebc18a830a7c"
)
SOURCE_SUMMARY_SHA256: Final = (
    "a8ae3bd3b6bd45189f29c4765bbc3ef981db34d506a2cd9f48edba45cebcf261"
)
MAXIMUM_BYTES: Final = 8 * 1_048_576
SOURCE_FIXTURE_PATH: Final = (
    Path(__file__).resolve().parents[4]
    / "tests/fixtures/gate-a-contract-audit/v1/reference.json"
)


class _AnalyticResponse:
    def __init__(self, family: predecessor._Family, scale: float = 1.0) -> None:
        self.family = family
        self.scale = scale

    def get_evalresp_response_for_frequencies(
        self, frequencies: np.ndarray[Any, Any], *, output: str
    ) -> np.ndarray[Any, Any]:
        if output != "ACC":
            raise RuntimeError("synthetic evalresp boundary changed")
        response = predecessor._observed_response(self.family, frequencies)
        return np.asarray(response * self.scale, dtype=np.complex128)


class _AnalyticInventory:
    def __init__(self, response: _AnalyticResponse) -> None:
        self.response = response

    def get_response(self, seed_id: str, at: UTCDateTime) -> _AnalyticResponse:
        if seed_id != "XF.S001.00.HHZ" or int(at.ns) != 0:
            raise RuntimeError("synthetic response lookup identity changed")
        return self.response


def _trace(values: FloatArray) -> Trace:
    return Trace(
        data=np.asarray(values, dtype=np.float64),
        header={
            "network": "XF",
            "station": "S001",
            "location": "00",
            "channel": "HHZ",
            "starttime": UTCDateTime(ns=0),
            "sampling_rate": predecessor.SAMPLE_RATE_HZ,
        },
    )


def _signals() -> dict[str, FloatArray]:
    inherited = predecessor._audit_signals()
    impulse = np.zeros(predecessor.AUDIT_NATIVE_SAMPLES, dtype=np.float64)
    impulse[len(impulse) // 2] = 1.0
    step = np.zeros(predecessor.AUDIT_NATIVE_SAMPLES, dtype=np.float64)
    step[len(step) // 2 :] = 1.0
    return {
        "impulse": impulse,
        "step": step,
        "passband_multitone": inherited["passband"],
        "low_transition": inherited["low_transition"],
        "high_transition": inherited["high_transition"],
        "deterministic_broadband": inherited["broadband"],
    }


def _bounded_reference(
    family: predecessor._Family,
    raw: FloatArray,
    *,
    response_scale: float = 1.0,
    target_gain: float = 1.0,
) -> FloatArray:
    processed, observed_warnings = target.process_reference_trace(
        _trace(raw),
        _AnalyticInventory(_AnalyticResponse(family, response_scale)),
        "ACC",
        predecessor.RESIDUAL_DELAY_SECONDS,
    )
    if observed_warnings:
        raise RuntimeError("synthetic analytic response unexpectedly warned")
    return np.asarray(processed[::2] * target_gain, dtype=np.float64)


def _family_result(
    family: predecessor._Family, signals: dict[str, FloatArray]
) -> JsonObject:
    target_sections = predecessor._target_sections()
    base = predecessor._build_base_sections(family, target_sections)
    taps, tap_count, ridge_exponent, validation = predecessor._select_candidate(
        family, base, target_sections
    )
    anti_alias = predecessor._anti_alias_taps()
    cases: JsonObject = {}
    for name, physical in signals.items():
        raw = predecessor._forward_instrument(family, physical)
        _, production = predecessor._production(raw, base, taps, anti_alias)
        bounded = _bounded_reference(family, raw)
        response_mutation = _bounded_reference(family, raw, response_scale=1.10)
        target_mutation = _bounded_reference(family, raw, target_gain=1.10)
        case: JsonObject = {
            "physical_signal_sha256": canonical_sha256(physical.tolist()),
            "raw_signal_sha256": canonical_sha256(raw.tolist()),
            "rust_bound_production_output_sha256": canonical_sha256(
                production.tolist()
            ),
            "bounded_target_reference_sha256": canonical_sha256(bounded.tolist()),
            "registered_comparison": asdict(
                predecessor._metric(production, bounded, len(raw))
            ),
            "response_gain_mutation_comparison": asdict(
                predecessor._metric(production, response_mutation, len(raw))
            ),
            "target_gain_mutation_comparison": asdict(
                predecessor._metric(production, target_mutation, len(raw))
            ),
        }
        if name == "low_transition":
            old_reference = predecessor._finalized_reference(
                family,
                raw,
                anti_alias,
                spectral_prefilter=True,
                time_preprocess=True,
            )
            case["old_permanent_prefilter_comparison"] = asdict(
                predecessor._metric(production, old_reference, len(raw))
            )
        cases[name] = case
    return {
        "family": family.identity,
        "selected_tap_count": tap_count,
        "selected_ridge_exponent": ridge_exponent,
        "fine_validation": asdict(validation),
        "cases": cases,
    }


def build_audit() -> JsonObject:
    """Build the deterministic public-only EXP-0011 contract evidence."""
    target._require_runtime()
    # This names immutable Rust-bound evidence, not a new calculation whose
    # floating-point bytes can differ between platform math libraries.
    with SOURCE_FIXTURE_PATH.open("rb") as stream:
        source_bytes = stream.read(MAXIMUM_BYTES + 1)
    if len(source_bytes) > MAXIMUM_BYTES:
        raise RuntimeError("ADR-0050 source fixture exceeds its artifact cap")
    if hashlib.sha256(source_bytes).hexdigest() != SOURCE_FIXTURE_SHA256:
        raise RuntimeError("ADR-0050 source fixture identity changed")
    source = json.loads(source_bytes)
    if source["deterministic_summary_sha256"] != SOURCE_SUMMARY_SHA256:
        raise RuntimeError("ADR-0050 source summary changed")

    signals = _signals()
    families = [_family_result(family, signals) for family in predecessor.FAMILIES]
    registered = [
        case["registered_comparison"]
        for family in families
        for case in family["cases"].values()
    ]
    response_mutations = [
        case["response_gain_mutation_comparison"]
        for family in families
        for case in family["cases"].values()
    ]
    target_mutations = [
        case["target_gain_mutation_comparison"]
        for family in families
        for case in family["cases"].values()
    ]
    old_low = [
        family["cases"]["low_transition"]["old_permanent_prefilter_comparison"]
        for family in families
    ]
    if (
        any(case["verdict"] != "pass" for case in registered)
        or any(case["verdict"] != "fail" for case in response_mutations)
        or any(case["verdict"] != "fail" for case in target_mutations)
        or any(case["verdict"] != "fail" for case in old_low)
    ):
        raise RuntimeError("EXP-0011 public comparison controls changed")

    result: JsonObject = {
        "schema_version": SCHEMA_VERSION,
        "audit_identity": AUDIT_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "qualification": (
            "project-authored public combined-transfer, Rust-bound production, and "
            "record/sample contract evidence only; not a provider natural-record, "
            "detector, latency, warning, or operational result"
        ),
        "runtime": {
            "python": "3.14",
            "numpy": np.__version__,
            "scipy": scipy.__version__,
            "obspy": obspy.__version__,
            "network_access_used": False,
        },
        "source_contracts": {
            "rust_stage_contract": {
                "schema_version": predecessor.SCHEMA_VERSION,
                "audit_identity": predecessor.AUDIT_IDENTITY,
                "serialized_sha256": SOURCE_FIXTURE_SHA256,
                "deterministic_summary_sha256": SOURCE_SUMMARY_SHA256,
                "rust_binding_test": (
                    "response_correction::tests::adr0050_public_contract_vectors_"
                    "bind_every_registered_rust_family"
                ),
            },
            "record_sample_contract": {
                "generator_identity": record_generator_identity(),
                "evaluator_identity": (
                    "eew-reference/exp0010-public-cross-language-evaluator/1"
                ),
                "alignment_identity": record.ALIGNMENT_IDENTITY,
                "segment_identity": record.SEGMENT_IDENTITY,
                "candidate_target_count": 60,
                "provider_data": False,
            },
        },
        "registration_correction": {
            "schema_version": target.REGISTRATION_CORRECTION_SCHEMA,
            "sha256": target.REGISTRATION_CORRECTION_SHA256,
            "durable_decision": "ADR-0052",
            "original_fft_identity": target.ORIGINAL_FFT_IDENTITY,
            "effective_fft_identity": target.FFT_IDENTITY,
            "first_even_next_fast_length_required": True,
            "public_odd_length_counterexample_native_samples": 257,
            "public_odd_default_next_fast_length": 525,
            "corrected_even_next_fast_length": target._even_next_fast_len(257),
            "private_value_or_segment_length_used": False,
        },
        "registration_correction_2": {
            "schema_version": target.REGISTRATION_CORRECTION_2_SCHEMA,
            "sha256": target.REGISTRATION_CORRECTION_2_SHA256,
            "durable_decision": "ADR-0053",
            "original_evalresp_identity": target.ORIGINAL_EVALRESP_IDENTITY,
            "effective_evalresp_identity": target.EVALRESP_IDENTITY,
            "one_exact_numpy_rfftfreq_array_required": True,
            "frequency_tolerance_or_ulp_acceptance": False,
            "frequency_interpolation": False,
            "public_scan_native_lengths": 100_000,
            "public_scan_distinct_even_nfft": 1_197,
            "public_scan_mismatching_even_nfft": 344,
            "first_public_counterexample_native_samples": 7,
            "first_public_counterexample_nfft": 14,
            "private_value_or_segment_length_used": False,
        },
        "processing_contract": target.processing_contract(),
        "frozen_natural_limits": {
            "normalized_rmse_maximum": predecessor.NATURAL_NRMSE_MAXIMUM,
            "rms_ratio": list(predecessor.NATURAL_RMS_RATIO),
            "absolute_peak_ratio": list(predecessor.NATURAL_PEAK_RATIO),
            "zero_lag_pearson_minimum": predecessor.NATURAL_PEARSON_MINIMUM,
            "best_lag": 0,
        },
        "signals": list(signals),
        "families": families,
        "inherited_stage_boundaries": {
            "transport_boundary_state_preservation": True,
            "gap_and_overlap_reset": True,
            "warmup_and_resampling_validity": True,
            "causal_anti_alias_and_decimation": True,
            "oblique_orientation": True,
            "bound_by_source_fixture_and_rust_test": True,
        },
        "aggregate": {
            "family_count": len(families),
            "signal_count": len(signals),
            "comparison_count": len(registered),
            "all_registered_root_families_covered": {
                family["family"] for family in families
            }
            == {"0/4", "2/4", "4/6"},
            "all_required_signals_covered": list(signals)
            == [
                "impulse",
                "step",
                "passband_multitone",
                "low_transition",
                "high_transition",
                "deterministic_broadband",
            ],
            "all_combined_target_comparisons_pass": True,
            "all_old_prefilter_low_transition_controls_fail": True,
            "all_response_mutation_controls_fail": True,
            "all_target_mutation_controls_fail": True,
            "rust_stage_contract_bound": True,
            "record_sample_contract_bound": True,
            "even_fft_grid_correction_bound": True,
            "exact_frequency_array_correction_bound": True,
            "private_exp0010_or_exp0011_values_used": False,
            "scientific_gate_result": False,
        },
        "claim_limits": {
            "production_authority_proven": False,
            "reference_authority_proven": False,
            "detector_threshold_tuning": False,
            "detector_or_picker_selection": False,
            "protected_comparison": False,
            "captured_or_modeled_latency": False,
            "warning_time": False,
            "warning_capability": False,
            "operational_qualification": False,
        },
        "deterministic_summary_sha256": "0" * 64,
    }
    result["deterministic_summary_sha256"] = hashlib.sha256(
        HASH_DOMAIN + canonical_sha256(result).encode("ascii")
    ).hexdigest()
    return result


def record_generator_identity() -> str:
    """Return the inherited Rust record/sample fixture identity."""
    return "eew-core/exp0010-public-cross-language-fixture/1"


def serialized_audit() -> bytes:
    """Return bounded deterministic fixture bytes."""
    encoded = (json.dumps(build_audit(), indent=2, sort_keys=True) + "\n").encode()
    if len(encoded) > MAXIMUM_BYTES:
        raise RuntimeError("EXP-0011 public audit exceeds its artifact cap")
    return encoded


def build_audit_v2() -> JsonObject:
    """Rebuild the immutable even-grid v2 fixture for compatibility."""
    result = build_audit()
    result["schema_version"] = V2_SCHEMA_VERSION
    result["audit_identity"] = V2_AUDIT_IDENTITY
    result.pop("registration_correction_2")
    processing = result["processing_contract"]
    assert isinstance(processing, dict)
    processing["evalresp_identity"] = target.ORIGINAL_EVALRESP_IDENTITY
    aggregate = result["aggregate"]
    assert isinstance(aggregate, dict)
    aggregate.pop("exact_frequency_array_correction_bound")
    result["deterministic_summary_sha256"] = "0" * 64
    result["deterministic_summary_sha256"] = hashlib.sha256(
        V2_HASH_DOMAIN + canonical_sha256(result).encode("ascii")
    ).hexdigest()
    return result


def serialized_audit_v2() -> bytes:
    """Return the immutable even-grid v2 fixture bytes."""
    encoded = (json.dumps(build_audit_v2(), indent=2, sort_keys=True) + "\n").encode()
    if len(encoded) > MAXIMUM_BYTES:
        raise RuntimeError("EXP-0011 v2 public audit exceeds its artifact cap")
    return encoded


def build_audit_v1() -> JsonObject:
    """Rebuild the immutable pre-correction v1 fixture for compatibility."""
    result = build_audit_v2()
    result["schema_version"] = V1_SCHEMA_VERSION
    result["audit_identity"] = V1_AUDIT_IDENTITY
    result.pop("registration_correction")
    processing = result["processing_contract"]
    assert isinstance(processing, dict)
    processing["fft_identity"] = target.ORIGINAL_FFT_IDENTITY
    processing.pop("fft_length_even_required")
    aggregate = result["aggregate"]
    assert isinstance(aggregate, dict)
    aggregate.pop("even_fft_grid_correction_bound")
    result["deterministic_summary_sha256"] = "0" * 64
    result["deterministic_summary_sha256"] = hashlib.sha256(
        V1_HASH_DOMAIN + canonical_sha256(result).encode("ascii")
    ).hexdigest()
    return result


def serialized_audit_v1() -> bytes:
    """Return the immutable pre-correction v1 fixture bytes."""
    encoded = (json.dumps(build_audit_v1(), indent=2, sort_keys=True) + "\n").encode()
    if len(encoded) > MAXIMUM_BYTES:
        raise RuntimeError("EXP-0011 v1 public audit exceeds its artifact cap")
    return encoded


def build_parser() -> argparse.ArgumentParser:
    """Build the no-network audit generator/checker command line."""
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--output", type=Path)
    mode.add_argument("--check", type=Path)
    return parser


def main() -> int:
    """Generate or verify the public EXP-0011 machine audit."""
    try:
        arguments = build_parser().parse_args()
        encoded = serialized_audit()
        if arguments.check is not None:
            observed = arguments.check.read_bytes()
            if observed != encoded:
                raise RuntimeError("EXP-0011 public audit fixture is stale")
        else:
            output: Path = arguments.output
            if output.exists():
                raise RuntimeError("EXP-0011 public audit output must be new")
            output.parent.mkdir(parents=True, exist_ok=True)
            with output.open("xb") as stream:
                stream.write(encoded)
    except (OSError, RuntimeError, ValueError, target.StageTwoError) as error:
        print(f"EXP-0011 public audit failed: {error}", file=sys.stderr)
        return 1
    result = json.loads(encoded)
    print(
        json.dumps(
            {
                "schema_version": result["schema_version"],
                "audit_identity": result["audit_identity"],
                "all_combined_target_comparisons_pass": result["aggregate"][
                    "all_combined_target_comparisons_pass"
                ],
                "deterministic_summary_sha256": result["deterministic_summary_sha256"],
                "scientific_gate_result": False,
            },
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
