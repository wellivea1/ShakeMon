"""Public composition tests for the EXP-0017 value-free Rust commands."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
from pathlib import Path

import pytest

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
REGISTRATION_SHA256 = "036c623dfbfcec54c08e061abf0d91327c70fc260f468216b8f01a356ec8bed2"
PROFILE_SCHEMA = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-profile-preflight/1"
)
PROFILE_IDENTITY = (
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-profile-preflight/1"
)
PLAN_SCHEMA = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-typed-reference-plan/1"
)
PLAN_IDENTITY = (
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-plan-export/1"
)
RESERVED_ZERO_SIGNATURE = (
    "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f"
)


def _write_json(path: Path, value: object) -> None:
    path.write_text(
        json.dumps(value, indent=2, sort_keys=True, allow_nan=False) + "\n",
        encoding="utf-8",
        newline="\n",
    )


def _sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _rewrite_steim2_records(source: bytes, *, station: str) -> bytes:
    if len(source) == 0 or len(source) % 512 != 0:
        raise AssertionError("public vertical fixture is not 512-byte recordized")
    rewritten = bytearray(source)
    for offset in range(0, len(rewritten), 512):
        record = memoryview(rewritten)[offset : offset + 512]
        record[8:13] = station.ljust(5).encode("ascii")
        if station == "AAA":
            record[13:15] = b"  "
            record[15:18] = b"HNZ"
        else:
            record[13:15] = b"00"
            record[15:18] = b"HHZ"
        record[18:20] = b"CI"
        record[36] = 0
        record[37] = 0x20
        record[38] = 0
        record[60] = 100
        record[61] = 0
        record[62] = 0
        record[63] = 6
    return bytes(rewritten)


def _refresh_object_and_receipt_binding(root: Path, key: str) -> None:
    configuration_path = root / "configuration.json"
    receipt_path = root / "receipt.json"
    configuration = json.loads(configuration_path.read_text(encoding="utf-8"))
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    payload = root / "inputs" / key
    digest = _sha256(payload)
    receipt_entry = next(item for item in receipt["objects"] if item["key"] == key)
    receipt_entry["content_sha256"] = digest
    receipt_entry["received_size_bytes"] = payload.stat().st_size
    for station in configuration["stations"]:
        for stream in station["streams"]:
            for configured in stream["objects"]:
                if configured["key"] == key:
                    configured["content_sha256"] = digest
    _write_json(receipt_path, receipt)
    configuration["corpus"]["acquisition_receipt_sha256"] = _sha256(receipt_path)
    _write_json(configuration_path, configuration)


@pytest.fixture(scope="session")
def exp0017_public_fixture(tmp_path_factory: pytest.TempPathFactory) -> Path:
    """Build a path-free two-unit fixture with only an EXP-0017 profile."""
    generated = tmp_path_factory.mktemp("exp0017-base") / "bundle"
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
            str(generated),
        ],
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    root = tmp_path_factory.mktemp("exp0017-profile") / "bundle"
    shutil.copytree(generated, root)
    configuration_path = root / "configuration.json"
    receipt_path = root / "receipt.json"
    configuration = json.loads(configuration_path.read_text(encoding="utf-8"))
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    receipt_by_key = {item["key"]: item for item in receipt["objects"]}
    stations = {item["station_id"]: item for item in configuration["stations"]}
    for interval in ("window_01", "window_02"):
        source_key = f"continuous/AAA/HNZ-{interval}.mseed"
        source = (root / "inputs" / source_key).read_bytes()
        for station, channel in (("AAA", "HNZ"), ("BBB", "HHZ")):
            key = f"continuous/{station}/{channel}-{interval}.mseed"
            rewritten = _rewrite_steim2_records(source, station=station)
            destination = root / "inputs" / key
            destination.write_bytes(rewritten)
            digest = hashlib.sha256(rewritten).hexdigest()
            receipt_by_key[key]["content_sha256"] = digest
            receipt_by_key[key]["received_size_bytes"] = len(rewritten)
            vertical = next(
                stream
                for stream in stations[station]["streams"]
                if stream["role"] == "vertical"
            )
            configured = next(
                item for item in vertical["objects"] if item["interval_id"] == interval
            )
            configured["content_sha256"] = digest
    _write_json(receipt_path, receipt)
    configuration["corpus"]["acquisition_receipt_sha256"] = _sha256(receipt_path)
    _write_json(configuration_path, configuration)
    return root


@pytest.fixture(scope="session")
def exp0017_preflight(exp0017_public_fixture: Path) -> Path:
    """Run the fresh Rust preflight over the composed public fixture."""
    parent = exp0017_public_fixture.parent / "attempt"
    parent.mkdir()
    output = parent / "profile-preflight.json"
    configuration = exp0017_public_fixture / "configuration.json"
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0017_PROFILE_PREFLIGHT_PATH"] = str(output)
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
            "event-rich-exp0017-observed-profile-preflight",
            str(exp0017_public_fixture / "inputs"),
            str(exp0017_public_fixture / "receipt.json"),
            str(configuration),
            _sha256(configuration),
            REGISTRATION_SHA256,
        ],
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    return output


def test_exp0017_preflight_and_plan_are_fresh_value_free_identities(
    exp0017_public_fixture: Path,
    exp0017_preflight: Path,
) -> None:
    preflight = json.loads(exp0017_preflight.read_text(encoding="utf-8"))
    assert preflight["schema_version"] == PROFILE_SCHEMA
    assert preflight["inspector_identity"] == PROFILE_IDENTITY
    assert preflight["exp0017_registration_sha256"] == REGISTRATION_SHA256
    assert preflight["verdict"] == "pass"
    assert preflight["records_inspected"] == preflight["qualified_records"] == 16
    assert preflight["observed_profile_counts"] == {RESERVED_ZERO_SIGNATURE: 16}
    assert preflight["retained_failures"] == []
    assert all(value is False for value in preflight["claim_limits"].values())

    output = exp0017_preflight.parent / "plan.json"
    configuration = exp0017_public_fixture / "configuration.json"
    receipt = exp0017_public_fixture / "receipt.json"
    command = [
        "cargo",
        "run",
        "--locked",
        "-p",
        "eew-core",
        "--example",
        "gate_a_coverage",
        "--",
        "event-rich-exp0017-observed-profile-qualified-admitted-sample-plan",
        str(exp0017_public_fixture / "inputs"),
        str(receipt),
        str(configuration),
        _sha256(configuration),
        str(exp0017_preflight),
        _sha256(exp0017_preflight),
        REGISTRATION_SHA256,
    ]
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0017_PLAN_PATH"] = str(output)
    subprocess.run(
        command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    plan = json.loads(output.read_text(encoding="utf-8"))
    assert plan["schema_version"] == PLAN_SCHEMA
    assert plan["planner_identity"] == PLAN_IDENTITY
    assert plan["exp0017_registration_sha256"] == REGISTRATION_SHA256
    assert plan["profile_preflight_sha256"] == _sha256(exp0017_preflight)
    assert plan["profile_rows_sha256"] == preflight["profile_rows_sha256"]
    assert plan["profile_classification_before_amplitudes"] is True
    assert plan["full_sample_decode_used"] is False
    assert all(
        plan[field] is False
        for field in (
            "waveform_amplitudes_used",
            "coalesced_trace_identity_used",
            "interpolation_used",
            "fitted_shift_used",
            "timestamp_relabeling_used",
            "outcome_selected_exclusion_used",
        )
    )
    assert plan["record_rows_emitted"] is False
    assert plan["record_rows_count"] == 16
    assert len(plan["object_plan_summaries"]) == 4
    assert all(
        summary["profile_counts"] == {RESERVED_ZERO_SIGNATURE: 4}
        for summary in plan["object_plan_summaries"]
    )
    assert plan["physical_unit_by_stream"] == {
        "CI.AAA.--.HNZ": "M/S**2",
        "CI.BBB.00.HHZ": "M/S",
    }
    assert set(plan["candidate_valid_samples_by_stream"]) == {
        "CI.AAA.--.HNZ",
        "CI.BBB.00.HHZ",
    }
    assert exp0017_preflight.stat().st_size + output.stat().st_size <= 16 * 2**20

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


def test_exp0017_preflight_is_deterministic_and_no_clobber(
    exp0017_public_fixture: Path,
    exp0017_preflight: Path,
    tmp_path: Path,
) -> None:
    parent = tmp_path / "attempt"
    parent.mkdir()
    output = parent / "profile-preflight.json"
    configuration = exp0017_public_fixture / "configuration.json"
    command = [
        "cargo",
        "run",
        "--locked",
        "-p",
        "eew-core",
        "--example",
        "gate_a_coverage",
        "--",
        "event-rich-exp0017-observed-profile-preflight",
        str(exp0017_public_fixture / "inputs"),
        str(exp0017_public_fixture / "receipt.json"),
        str(configuration),
        _sha256(configuration),
        REGISTRATION_SHA256,
    ]
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0017_PROFILE_PREFLIGHT_PATH"] = str(output)
    subprocess.run(
        command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    assert output.read_bytes() == exp0017_preflight.read_bytes()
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


def test_exp0017_unknown_correction_reserved_pair_stops_before_amplitudes(
    exp0017_public_fixture: Path,
    tmp_path: Path,
) -> None:
    root = tmp_path / "fixture"
    shutil.copytree(exp0017_public_fixture, root)
    key = "continuous/AAA/HNZ-window_01.mseed"
    path = root / "inputs" / key
    changed = bytearray(path.read_bytes())
    changed[62] = 70
    path.write_bytes(changed)
    _refresh_object_and_receipt_binding(root, key)

    parent = tmp_path / "attempt"
    parent.mkdir()
    output = parent / "profile-preflight.json"
    configuration = root / "configuration.json"
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0017_PROFILE_PREFLIGHT_PATH"] = str(output)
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
            "event-rich-exp0017-observed-profile-preflight",
            str(root / "inputs"),
            str(root / "receipt.json"),
            str(configuration),
            _sha256(configuration),
            REGISTRATION_SHA256,
        ],
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    result = json.loads(output.read_text(encoding="utf-8"))
    assert result["verdict"] == "insufficient_evidence"
    assert result["records_inspected"] == 16
    assert result["qualified_records"] == 15
    assert result["retained_failures"][0]["reason"] == ("unqualified_profile_signature")
    assert result["claim_limits"]["waveform_amplitudes_accessed"] is False
    assert result["claim_limits"]["full_sample_decode_used"] is False
