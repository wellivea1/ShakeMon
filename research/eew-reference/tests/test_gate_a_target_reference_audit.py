from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any, cast

import pytest

from eew_reference import gate_a_target_reference as target
from eew_reference import gate_a_target_reference_audit as audit
from public_audit_conformance import assert_audit_conformance

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
FIXTURE_ROOT = (
    REPOSITORY_ROOT / "tests" / "fixtures" / "gate-a-bounded-target-reference"
)
V1_FIXTURE = FIXTURE_ROOT / "v1" / "reference.json"
V2_FIXTURE = FIXTURE_ROOT / "v2" / "reference.json"
FIXTURE = FIXTURE_ROOT / "v3" / "reference.json"


@pytest.fixture(scope="module")
def result() -> dict[str, Any]:
    return cast(dict[str, Any], json.loads(FIXTURE.read_text(encoding="utf-8")))


def test_source_fixture_identity_is_bound_to_frozen_bytes_and_cap(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = tmp_path / "source.json"
    source.write_bytes(b"{}\n")
    monkeypatch.setattr(audit, "SOURCE_FIXTURE_PATH", source)
    with pytest.raises(RuntimeError, match="source fixture identity changed"):
        audit.build_audit()
    monkeypatch.setattr(audit, "MAXIMUM_BYTES", 1)
    with pytest.raises(RuntimeError, match="source fixture exceeds"):
        audit.build_audit()


def test_generated_audit_conforms_to_committed_fixture() -> None:
    encoded = audit.serialized_audit()
    assert_audit_conformance(
        encoded,
        FIXTURE,
        "13c24835e8e86c710c91a1ef4f65c2eac59297970cde57baaa4ec0a4aadcffce",
        audit.HASH_DOMAIN,
    )
    parsed = json.loads(encoded)
    assert parsed["schema_version"] == audit.SCHEMA_VERSION
    assert parsed["audit_identity"] == audit.AUDIT_IDENTITY
    assert len(parsed["deterministic_summary_sha256"]) == 64


def test_pre_correction_v1_fixture_remains_numerically_reproducible() -> None:
    encoded = audit.serialized_audit_v1()
    assert_audit_conformance(
        encoded,
        V1_FIXTURE,
        "b6567b0d0c7e0e230ce758cee7b6c1feb7cb0b2ea982862eb5f49020d125ba10",
        audit.V1_HASH_DOMAIN,
    )
    parsed = json.loads(encoded)
    assert parsed["schema_version"] == audit.V1_SCHEMA_VERSION
    assert parsed["audit_identity"] == audit.V1_AUDIT_IDENTITY


def test_even_grid_v2_fixture_remains_numerically_reproducible() -> None:
    encoded = audit.serialized_audit_v2()
    assert_audit_conformance(
        encoded,
        V2_FIXTURE,
        "e2922ebb8d6a9295ef1fcdc24c309a94429570a23f86ea88703d6980d540e5f6",
        audit.V2_HASH_DOMAIN,
    )
    parsed = json.loads(encoded)
    assert parsed["schema_version"] == audit.V2_SCHEMA_VERSION
    assert parsed["audit_identity"] == audit.V2_AUDIT_IDENTITY


def test_every_registered_family_and_signal_passes(result: dict[str, Any]) -> None:
    assert result["signals"] == [
        "impulse",
        "step",
        "passband_multitone",
        "low_transition",
        "high_transition",
        "deterministic_broadband",
    ]
    assert {family["family"] for family in result["families"]} == {
        "0/4",
        "2/4",
        "4/6",
    }
    for family in result["families"]:
        assert set(family["cases"]) == set(result["signals"])
        for case in family["cases"].values():
            assert case["registered_comparison"]["verdict"] == "pass"
            assert case["registered_comparison"]["normalized_rmse"] < 0.001
            assert case["registered_comparison"]["best_lag"] == 0


def test_old_prefilter_and_mutation_controls_fail(result: dict[str, Any]) -> None:
    for family in result["families"]:
        low = family["cases"]["low_transition"]
        assert low["old_permanent_prefilter_comparison"]["verdict"] == "fail"
        for case in family["cases"].values():
            assert case["response_gain_mutation_comparison"]["verdict"] == "fail"
            assert case["target_gain_mutation_comparison"]["verdict"] == "fail"


def test_source_contracts_and_claim_limits_stay_closed(
    result: dict[str, Any],
) -> None:
    source = result["source_contracts"]
    assert source["rust_stage_contract"] == {
        "schema_version": "eew.adr0050-natural-signal-contract-audit/1",
        "audit_identity": "eew-reference/adr0050-public-stage-contract-audit/1",
        "serialized_sha256": audit.SOURCE_FIXTURE_SHA256,
        "deterministic_summary_sha256": audit.SOURCE_SUMMARY_SHA256,
        "rust_binding_test": (
            "response_correction::tests::adr0050_public_contract_vectors_"
            "bind_every_registered_rust_family"
        ),
    }
    assert source["record_sample_contract"]["candidate_target_count"] == 60
    assert source["record_sample_contract"]["provider_data"] is False
    assert result["registration_correction"] == {
        "schema_version": target.REGISTRATION_CORRECTION_SCHEMA,
        "sha256": target.REGISTRATION_CORRECTION_SHA256,
        "durable_decision": "ADR-0052",
        "original_fft_identity": target.ORIGINAL_FFT_IDENTITY,
        "effective_fft_identity": target.FFT_IDENTITY,
        "first_even_next_fast_length_required": True,
        "public_odd_length_counterexample_native_samples": 257,
        "public_odd_default_next_fast_length": 525,
        "corrected_even_next_fast_length": 528,
        "private_value_or_segment_length_used": False,
    }
    assert result["registration_correction_2"] == {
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
    }
    assert result["aggregate"] == {
        "family_count": 3,
        "signal_count": 6,
        "comparison_count": 18,
        "all_registered_root_families_covered": True,
        "all_required_signals_covered": True,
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
    }
    assert not any(result["claim_limits"].values())


def test_audit_cli_is_no_clobber(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "result.json"
    encoded = json.dumps(
        {
            "schema_version": audit.SCHEMA_VERSION,
            "audit_identity": audit.AUDIT_IDENTITY,
            "aggregate": {"all_combined_target_comparisons_pass": True},
            "deterministic_summary_sha256": "0" * 64,
        }
    ).encode()
    monkeypatch.setattr(audit, "serialized_audit", lambda: encoded)
    monkeypatch.setattr(
        sys,
        "argv",
        ["eew-gate-a-record-target-reference-audit", "--output", str(output)],
    )
    assert audit.main() == 0
    retained = output.read_bytes()
    assert audit.main() == 1
    assert output.read_bytes() == retained


def test_serialized_audit_enforces_artifact_cap(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(audit, "MAXIMUM_BYTES", 1)
    monkeypatch.setattr(audit, "build_audit", lambda: {"larger": True})
    with pytest.raises(RuntimeError, match="artifact cap"):
        audit.serialized_audit()
