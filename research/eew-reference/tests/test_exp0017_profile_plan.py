"""Public composition tests for the EXP-0017/0018 value-free Rust commands."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import subprocess
from dataclasses import replace
from pathlib import Path

import pytest
from obspy import UTCDateTime  # type: ignore[import-untyped]
from obspy.core.inventory import (  # type: ignore[import-untyped]
    Channel,
    Inventory,
    Network,
    Site,
    Station,
)
from obspy.core.inventory.response import (  # type: ignore[import-untyped]
    InstrumentSensitivity,
    Response,
)

from eew_reference import (
    exp0017_observed_profile_qualified_admitted_sample_diagnostic as diagnostic,
)
from eew_reference import (
    exp0017_observed_profile_qualified_admitted_sample_evaluation as evaluation,
)
from eew_reference import (
    exp0017_observed_profile_qualified_admitted_sample_review as review_aid,
)
from eew_reference import exp0018_qualified_count_domain_plan as count_plan
from eew_reference import gate_a_native_passband as base
from eew_reference import gate_a_stage_two as stage_two

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
REGISTRATION_SHA256 = "036c623dfbfcec54c08e061abf0d91327c70fc260f468216b8f01a356ec8bed2"
EXP0018_REGISTRATION_SHA256 = (
    "ba15e7a1306cdc84acd135bdfa719c0b33eb527b2c0d1ad2086f75eb0f3df664"
)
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
PRODUCTION_SCHEMA = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-typed-production/1"
)
PRODUCTION_IDENTITY = (
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-typed-"
    "production-export/1"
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


def _synthetic_registration() -> evaluation.JsonObject:
    registration: evaluation.JsonObject = {
        field: None for field in evaluation.REGISTRATION_FIELDS
    }
    registration.update(
        {
            "schema_version": base.EXP0017_REGISTRATION_SCHEMA,
            "experiment_id": "EXP-0017",
            "status": base.EXP0017_REGISTRATION_STATUS,
            "immutable_development_inputs": {
                "receipt_sha256": base.RECEIPT_SHA256,
                "run_configuration_sha256": base.CONFIGURATION_SHA256,
                "protected_access_authorized": False,
            },
            "fresh_candidate_identities": dict(evaluation.FRESH_IDENTITIES),
            "registered_command_identities": dict(evaluation.REGISTERED_COMMANDS),
            "qualified_profile_contract": {
                "required_signatures": [
                    {"signature_id": signature}
                    for signature in sorted(base.EXP0017_PROFILE_IDS)
                ],
                "required_signature_count": 6,
                (
                    "all_private_records_must_match_one_exact_signature_and_"
                    "secondary_domain"
                ): True,
                "reserved_octet_70_interpreted_semantically": False,
                "reserved_octet_70_called_FDSN_conformant": False,
            },
        }
    )
    return registration


def test_exp0017_registration_reader_rejects_predecessor_identity_reuse() -> None:
    registration = _synthetic_registration()
    evaluation._validate_registration(registration)
    changed = json.loads(json.dumps(registration))
    changed["fresh_candidate_identities"][
        "predecessor_artifact_accepted_as_EXP_0017_input"
    ] = True
    with pytest.raises(evaluation.NativePassbandError, match="fresh candidate"):
        evaluation._validate_registration(changed)


def test_exp0017_sidecar_summary_uses_exact_rust_float_serialization() -> None:
    core = b'{"candidate_values":[1e-7,-2.5e-12,3.0]}'
    summary = hashlib.sha256(evaluation.CANDIDATE_HASH_DOMAIN + core).hexdigest()
    artifact = (
        core[:-1]
        + evaluation.SERIALIZED_SUMMARY_FIELD_PREFIX
        + summary.encode("ascii")
        + evaluation.SERIALIZED_SUMMARY_SUFFIX
    )
    parsed = json.loads(artifact)

    evaluation._validate_serialized_sidecar_summary(
        artifact,
        evaluation.CANDIDATE_HASH_DOMAIN,
        parsed["deterministic_summary_sha256"],
        "public scientific-notation candidate",
    )
    python_core = {"candidate_values": parsed["candidate_values"]}
    assert (
        base._rust_ordered_domain_hash(evaluation.CANDIDATE_HASH_DOMAIN, python_core)
        != summary
    )

    rewritten = artifact.replace(b"1e-7", b"1e-07")
    with pytest.raises(evaluation.NativePassbandError, match="summary hash disagrees"):
        evaluation._validate_serialized_sidecar_summary(
            rewritten,
            evaluation.CANDIDATE_HASH_DOMAIN,
            json.loads(rewritten)["deterministic_summary_sha256"],
            "rewritten scientific-notation candidate",
        )


def test_exp0017_adjacent_epochs_use_the_selected_channel_response(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def channel(start: int, end: int, sensitivity: float) -> Channel:
        return Channel(
            code="HHZ",
            location_code="00",
            latitude=34.0,
            longitude=-118.0,
            elevation=100.0,
            depth=0.0,
            sample_rate=100.0,
            start_date=UTCDateTime(start),
            end_date=UTCDateTime(end),
            response=Response(
                instrument_sensitivity=InstrumentSensitivity(
                    sensitivity, 1.0, "M/S", "COUNTS"
                )
            ),
        )

    inventory = Inventory(
        networks=[
            Network(
                code="CI",
                stations=[
                    Station(
                        code="PASC",
                        latitude=34.0,
                        longitude=-118.0,
                        elevation=100.0,
                        site=Site(name="public adjacent-epoch fixture"),
                        channels=[channel(0, 10, 2_000.0), channel(10, 20, 4_000.0)],
                    )
                ],
            )
        ],
        source="public EXP-0017 adjacent-epoch fixture",
    )

    def reject_global_lookup(*_: object, **__: object) -> object:
        raise AssertionError("epoch-local parsing must not perform a global lookup")

    monkeypatch.setattr(inventory, "get_response", reject_global_lookup)
    epochs = base._exp0014_stationxml_epochs(
        inventory,
        "a" * 64,
        "CI.PASC.00.HHZ",
        base.EXP0017_SPEC,
    )

    assert [epoch["sensitivity_value"] for epoch in epochs] == [2_000.0, 4_000.0]
    assert [epoch["sensitivity_frequency_hz"] for epoch in epochs] == [1.0, 1.0]


def _rewrite_steim2_records(source: bytes, *, station: str) -> bytes:
    if len(source) == 0 or len(source) % 512 != 0:
        raise AssertionError("public vertical fixture is not 512-byte recordized")
    rewritten = bytearray(source)
    for offset in range(0, len(rewritten), 512):
        record = memoryview(rewritten)[offset : offset + 512]
        record[8:13] = station.ljust(5).encode("ascii")
        if station in {"AAA", "GSC"}:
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
def exp0018_public_fixture(
    exp0017_public_fixture: Path, tmp_path_factory: pytest.TempPathFactory
) -> Path:
    """Retarget the authored two-family fixture to exact GSC/PASC identities."""
    root = tmp_path_factory.mktemp("exp0018-profile") / "bundle"
    shutil.copytree(exp0017_public_fixture, root)
    configuration_path = root / "configuration.json"
    receipt_path = root / "receipt.json"
    configuration = json.loads(configuration_path.read_text(encoding="utf-8"))
    receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
    receipt_by_key = {item["key"]: item for item in receipt["objects"]}
    station_names = {"AAA": "GSC", "BBB": "PASC"}
    for station in configuration["stations"]:
        old_station = station["station_id"]
        new_station = station_names[old_station]
        station["station_id"] = new_station
        station["group"] = station["group"].replace(old_station, new_station)
        stationxml_key = station["stationxml_key"]
        stationxml_path = root / "inputs" / stationxml_key
        stationxml = stationxml_path.read_bytes().replace(
            f'code="{old_station}"'.encode("ascii"),
            f'code="{new_station}"'.encode("ascii"),
        )
        stationxml_path.write_bytes(stationxml)
        stationxml_sha = _sha256(stationxml_path)
        station["stationxml_sha256"] = stationxml_sha
        receipt_by_key[stationxml_key]["content_sha256"] = stationxml_sha
        receipt_by_key[stationxml_key]["received_size_bytes"] = len(stationxml)
        for stream in station["streams"]:
            stream["fdsn"] = stream["fdsn"].replace(old_station, new_station)
            if stream["role"] != "vertical":
                continue
            for configured in stream["objects"]:
                key = configured["key"]
                path = root / "inputs" / key
                rewritten = _rewrite_steim2_records(
                    path.read_bytes(), station=new_station
                )
                path.write_bytes(rewritten)
                digest = _sha256(path)
                configured["content_sha256"] = digest
                receipt_by_key[key]["content_sha256"] = digest
                receipt_by_key[key]["received_size_bytes"] = len(rewritten)
    for run in configuration["required_runs"]:
        for old_station, new_station in station_names.items():
            run["run_id"] = run["run_id"].replace(old_station, new_station)
        run["station_order"] = [station_names[value] for value in run["station_order"]]
    _write_json(receipt_path, receipt)
    configuration["corpus"]["acquisition_receipt_sha256"] = _sha256(receipt_path)
    _write_json(configuration_path, configuration)
    return root


@pytest.fixture(scope="session")
def exp0018_preflight(exp0018_public_fixture: Path) -> Path:
    """Run the fresh EXP-0018 header-only preflight once."""
    parent = exp0018_public_fixture.parent / "attempt"
    parent.mkdir()
    output = parent / "profile-preflight.json"
    configuration = exp0018_public_fixture / "configuration.json"
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0018_PROFILE_PREFLIGHT_PATH"] = str(output)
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
            "event-rich-exp0018-qualified-count-profile-preflight",
            str(exp0018_public_fixture / "inputs"),
            str(exp0018_public_fixture / "receipt.json"),
            str(configuration),
            _sha256(configuration),
            EXP0018_REGISTRATION_SHA256,
        ],
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    return output


@pytest.fixture(scope="session")
def exp0018_plan(exp0018_public_fixture: Path, exp0018_preflight: Path) -> Path:
    """Run the fresh EXP-0018 compact count-domain planner once."""
    output = exp0018_preflight.parent / "plan.json"
    configuration = exp0018_public_fixture / "configuration.json"
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0018_PLAN_PATH"] = str(output)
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
            "event-rich-exp0018-qualified-count-domain-plan",
            str(exp0018_public_fixture / "inputs"),
            str(exp0018_public_fixture / "receipt.json"),
            str(configuration),
            _sha256(configuration),
            str(exp0018_preflight),
            _sha256(exp0018_preflight),
            EXP0018_REGISTRATION_SHA256,
        ],
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    return output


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


@pytest.fixture(scope="session")
def exp0017_plan(exp0017_public_fixture: Path, exp0017_preflight: Path) -> Path:
    """Run the compact value-free planner over the composed fixture."""
    output = exp0017_preflight.parent / "plan.json"
    configuration = exp0017_public_fixture / "configuration.json"
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0017_PLAN_PATH"] = str(output)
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
            "event-rich-exp0017-observed-profile-qualified-admitted-sample-plan",
            str(exp0017_public_fixture / "inputs"),
            str(exp0017_public_fixture / "receipt.json"),
            str(configuration),
            _sha256(configuration),
            str(exp0017_preflight),
            _sha256(exp0017_preflight),
            REGISTRATION_SHA256,
        ],
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    return output


@pytest.fixture(scope="session")
def exp0017_production(
    exp0017_public_fixture: Path,
    exp0017_preflight: Path,
    exp0017_plan: Path,
) -> Path:
    """Run the fresh Rust production exporter once over public samples."""
    output = exp0017_preflight.parent / "production"
    configuration = exp0017_public_fixture / "configuration.json"
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0017_PRODUCTION_DIRECTORY"] = str(output)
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
            "event-rich-exp0017-observed-profile-qualified-admitted-sample-export",
            str(exp0017_public_fixture / "inputs"),
            str(exp0017_public_fixture / "receipt.json"),
            str(configuration),
            _sha256(configuration),
            str(exp0017_preflight),
            _sha256(exp0017_preflight),
            str(exp0017_plan),
            _sha256(exp0017_plan),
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
    exp0017_plan: Path,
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

    output = exp0017_plan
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


def test_exp0017_production_uses_fresh_split_artifact_identities(
    exp0017_public_fixture: Path,
    exp0017_preflight: Path,
    exp0017_plan: Path,
    exp0017_production: Path,
) -> None:
    manifest_path = exp0017_production / "manifest.json"
    admitted_path = exp0017_production / "admitted-integers.json"
    candidate_path = exp0017_production / "candidate-values.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    admitted = json.loads(admitted_path.read_text(encoding="utf-8"))
    candidate = json.loads(candidate_path.read_text(encoding="utf-8"))
    plan = json.loads(exp0017_plan.read_text(encoding="utf-8"))

    assert manifest["schema_version"] == PRODUCTION_SCHEMA
    assert manifest["exporter_identity"] == PRODUCTION_IDENTITY
    assert manifest["exp0017_registration_sha256"] == REGISTRATION_SHA256
    assert manifest["plan_record_rows_count"] == plan["record_rows_count"] == 16
    assert manifest["plan_record_rows_sha256"] == plan["record_rows_sha256"]
    assert admitted["schema_version"] == evaluation.ADMITTED_SCHEMA
    assert admitted["reference_input_identity"] == evaluation.ADMITTED_IDENTITY
    assert admitted["production_scalar_or_filter_values_present"] is False
    assert candidate["schema_version"] == evaluation.CANDIDATE_SCHEMA
    assert candidate["candidate_identity"] == evaluation.CANDIDATE_IDENTITY
    assert candidate["reference_input_present"] is False
    assert (
        sum(path.stat().st_size for path in exp0017_production.iterdir()) < 128 * 2**20
    )
    assert all(
        run["object_content_sha256"]
        for stream in admitted["streams"]
        for frame in stream["frames"]
        for run in frame["owner_runs"]
    )

    predecessor = json.loads(json.dumps(admitted))
    predecessor["exp0014_registration_sha256"] = predecessor.pop(
        "exp0017_registration_sha256"
    )
    with pytest.raises((evaluation.NativePassbandError, stage_two.StageTwoError)):
        evaluation._validate_sidecar(
            predecessor,
            admitted=True,
            configuration_sha256=admitted["configuration_sha256"],
            profile_preflight_sha256=admitted["profile_preflight_sha256"],
            plan_sha256=admitted["plan_sha256"],
            plan=plan,
        )

    before = {path.name: path.read_bytes() for path in exp0017_production.iterdir()}
    configuration = exp0017_public_fixture / "configuration.json"
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0017_PRODUCTION_DIRECTORY"] = str(exp0017_production)
    refused = subprocess.run(
        [
            "cargo",
            "run",
            "--locked",
            "-p",
            "eew-core",
            "--example",
            "gate_a_coverage",
            "--",
            "event-rich-exp0017-observed-profile-qualified-admitted-sample-export",
            str(exp0017_public_fixture / "inputs"),
            str(exp0017_public_fixture / "receipt.json"),
            str(configuration),
            _sha256(configuration),
            str(exp0017_preflight),
            _sha256(exp0017_preflight),
            str(exp0017_plan),
            _sha256(exp0017_plan),
            REGISTRATION_SHA256,
        ],
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=False,
        capture_output=True,
        text=True,
    )
    assert refused.returncode != 0
    assert {
        path.name: path.read_bytes() for path in exp0017_production.iterdir()
    } == before


def test_exp0017_independent_evaluator_freezes_reference_before_candidate(
    exp0017_public_fixture: Path,
    exp0017_preflight: Path,
    exp0017_plan: Path,
    exp0017_production: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    configuration_path = exp0017_public_fixture / "configuration.json"
    receipt_path = exp0017_public_fixture / "receipt.json"
    registration_path = tmp_path / "registration.json"
    criteria_path = tmp_path / "criteria.json"
    registration_path.write_text("{}\n", encoding="utf-8")
    criteria_path.write_text("{}\n", encoding="utf-8")
    original_read_bound_json = stage_two._read_bound_json

    def read_bound_json_for_public_fixture(
        path: Path, expected_sha256: str, label: str
    ) -> evaluation.JsonObject:
        if path in {registration_path, criteria_path}:
            return {}
        return original_read_bound_json(path, expected_sha256, label)

    monkeypatch.setattr(
        stage_two, "_read_bound_json", read_bound_json_for_public_fixture
    )
    monkeypatch.setattr(evaluation, "_validate_registration", lambda _: None)
    monkeypatch.setattr(base, "_require_registered_corpus_hashes", lambda *_: None)
    configuration = json.loads(configuration_path.read_text(encoding="utf-8"))
    interval_ids = [item["interval_id"] for item in configuration["intervals"]]
    monkeypatch.setattr(
        base,
        "_validate_review_criteria",
        lambda _: {"non_catalog_interval_ids": interval_ids, "catalog_contexts": []},
    )
    public_spec = replace(
        base.EXP0017_SPEC,
        registered_units={
            "CI.AAA.--.HNZ": "M/S**2",
            "CI.BBB.00.HHZ": "M/S",
        },
    )
    monkeypatch.setattr(base, "EXP0017_SPEC", public_spec)
    monkeypatch.setattr(
        base,
        "REGISTERED_STREAMS",
        {"AAA": "CI.AAA.--.HNZ", "BBB": "CI.BBB.00.HHZ"},
    )
    evaluation_order: list[str] = []
    original_read_sidecar = base._read_exp0014_sidecar
    original_build_references = base._build_exp0014_references

    def tracked_read_sidecar(
        path: Path, descriptor: evaluation.JsonObject, label: str
    ) -> tuple[evaluation.JsonObject, str, int]:
        evaluation_order.append(path.name)
        return original_read_sidecar(path, descriptor, label)

    def tracked_build_references(
        admitted_artifact: evaluation.JsonObject,
        admitted_sha256: str,
        plan_document: evaluation.JsonObject,
        run_configuration: evaluation.JsonObject,
        inventories: dict[str, Inventory],
        *,
        spec: base.NativePassbandSpec | None = None,
        plan_rows_override: list[evaluation.JsonObject] | None = None,
    ) -> tuple[
        dict[
            tuple[str, str],
            dict[tuple[str, int], base.ReferenceSample],
        ],
        evaluation.JsonObject,
    ]:
        built = original_build_references(
            admitted_artifact,
            admitted_sha256,
            plan_document,
            run_configuration,
            inventories,
            spec=spec,
            plan_rows_override=plan_rows_override,
        )
        evaluation_order.append("reference-frozen")
        return built

    monkeypatch.setattr(base, "_read_exp0014_sidecar", tracked_read_sidecar)
    monkeypatch.setattr(base, "_build_exp0014_references", tracked_build_references)
    manifest_path = exp0017_production / "manifest.json"
    diagnostics = exp0017_preflight.parent / "diagnostics"
    result_path = exp0017_preflight.parent / "result.json"
    result = evaluation.evaluate_run(
        argparse.Namespace(
            object_root=str(exp0017_public_fixture / "inputs"),
            receipt=str(receipt_path),
            receipt_sha256=_sha256(receipt_path),
            configuration=str(configuration_path),
            configuration_sha256=_sha256(configuration_path),
            registration=str(registration_path),
            registration_sha256=REGISTRATION_SHA256,
            review_criteria=str(criteria_path),
            review_criteria_sha256=base.REVIEW_CRITERIA_SHA256,
            profile_preflight=str(exp0017_preflight),
            profile_preflight_sha256=_sha256(exp0017_preflight),
            plan=str(exp0017_plan),
            plan_sha256=_sha256(exp0017_plan),
            production_export=str(manifest_path),
            production_export_sha256=_sha256(manifest_path),
            diagnostic_directory=str(diagnostics),
            output=str(result_path),
        )
    )
    assert result["schema_version"] == base.EXP0017_RESULT_SCHEMA
    assert result["evaluator_identity"] == base.EXP0017_EVALUATOR_IDENTITY
    assert result["record_plan"]["record_rows_reconstructed_from_admitted_provenance"]
    assert (
        result["reference_order"]["independent_private_raw_decode_performed"] is False
    )
    assert result["review_selection"]["diagnostic_schema_version"] == (
        diagnostic.SCHEMA_VERSION
    )
    assert result["review_selection"]["review_aid_identity"] == (review_aid.IDENTITY)
    assert evaluation_order == [
        "admitted-integers.json",
        "reference-frozen",
        "candidate-values.json",
    ]
    assert result_path.is_file()
    assert diagnostics.is_dir()


def test_exp0018_preflight_and_plan_are_fresh_bounded_count_contracts(
    exp0018_preflight: Path, exp0018_plan: Path
) -> None:
    validation = count_plan.validate_pair(exp0018_preflight, exp0018_plan)
    preflight = json.loads(exp0018_preflight.read_text(encoding="utf-8"))
    plan = json.loads(exp0018_plan.read_text(encoding="utf-8"))
    assert validation["verdict"] == "pass"
    assert validation["waveform_amplitudes_accessed"] is False
    assert validation["combined_bytes"] <= 8_388_608
    assert preflight["schema_version"] == count_plan.PROFILE_SCHEMA
    assert preflight["inspector_identity"] == count_plan.PROFILE_IDENTITY
    assert preflight["exp0018_registration_sha256"] == EXP0018_REGISTRATION_SHA256
    assert preflight["required_streams"] == ["CI.GSC.--.HNZ", "CI.PASC.00.HHZ"]
    assert preflight["output_value_domain"] == "digital_counts"
    assert preflight["records_inspected"] == preflight["qualified_records"] == 16
    assert preflight["observed_profile_counts"] == {RESERVED_ZERO_SIGNATURE: 16}
    assert plan["schema_version"] == count_plan.PLAN_SCHEMA
    assert plan["planner_identity"] == count_plan.PLAN_IDENTITY
    assert plan["exp0018_registration_sha256"] == EXP0018_REGISTRATION_SHA256
    assert plan["record_rows_emitted"] is False
    assert plan["record_rows_count"] == 16
    assert plan["declared_input_unit_by_stream"] == {
        "CI.GSC.--.HNZ": "M/S**2",
        "CI.PASC.00.HHZ": "M/S",
    }
    assert plan["declared_output_unit_by_stream"] == {
        "CI.GSC.--.HNZ": "COUNTS",
        "CI.PASC.00.HHZ": "COUNTS",
    }
    assert plan["output_value_domain_by_stream"] == {
        "CI.GSC.--.HNZ": "digital_counts",
        "CI.PASC.00.HHZ": "digital_counts",
    }
    assert plan["profile_classification_before_amplitudes"] is True
    assert plan["full_sample_decode_used"] is False
    assert plan["waveform_amplitudes_used"] is False
    assert plan["integer_values_emitted"] is False
    assert plan["sensitivity_applied_to_values"] is False
    assert plan["warmup_samples"] == 150
    assert plan["lookahead_samples"] == 0


def test_exp0018_preflight_and_plan_are_deterministic_and_no_clobber(
    exp0018_public_fixture: Path,
    exp0018_preflight: Path,
    exp0018_plan: Path,
    tmp_path: Path,
) -> None:
    parent = tmp_path / "attempt"
    parent.mkdir()
    second_preflight = parent / "profile-preflight.json"
    configuration = exp0018_public_fixture / "configuration.json"
    preflight_command = [
        "cargo",
        "run",
        "--locked",
        "-p",
        "eew-core",
        "--example",
        "gate_a_coverage",
        "--",
        "event-rich-exp0018-qualified-count-profile-preflight",
        str(exp0018_public_fixture / "inputs"),
        str(exp0018_public_fixture / "receipt.json"),
        str(configuration),
        _sha256(configuration),
        EXP0018_REGISTRATION_SHA256,
    ]
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0018_PROFILE_PREFLIGHT_PATH"] = str(second_preflight)
    subprocess.run(
        preflight_command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    assert second_preflight.read_bytes() == exp0018_preflight.read_bytes()
    before = second_preflight.read_bytes()
    refused = subprocess.run(
        preflight_command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=False,
        capture_output=True,
        text=True,
    )
    assert refused.returncode != 0
    assert second_preflight.read_bytes() == before

    second_plan = parent / "plan.json"
    plan_command = [
        "cargo",
        "run",
        "--locked",
        "-p",
        "eew-core",
        "--example",
        "gate_a_coverage",
        "--",
        "event-rich-exp0018-qualified-count-domain-plan",
        str(exp0018_public_fixture / "inputs"),
        str(exp0018_public_fixture / "receipt.json"),
        str(configuration),
        _sha256(configuration),
        str(second_preflight),
        _sha256(second_preflight),
        EXP0018_REGISTRATION_SHA256,
    ]
    environment["EEW_GATE_A_EXP0018_PLAN_PATH"] = str(second_plan)
    subprocess.run(
        plan_command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=True,
        capture_output=True,
        text=True,
    )
    assert second_plan.read_bytes() == exp0018_plan.read_bytes()
    before = second_plan.read_bytes()
    refused = subprocess.run(
        plan_command,
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=False,
        capture_output=True,
        text=True,
    )
    assert refused.returncode != 0
    assert second_plan.read_bytes() == before


def test_exp0018_strict_reader_rejects_claim_mutation(
    exp0018_preflight: Path,
    exp0018_plan: Path,
    tmp_path: Path,
) -> None:
    preflight = tmp_path / "profile-preflight.json"
    plan = tmp_path / "plan.json"
    shutil.copyfile(exp0018_preflight, preflight)
    mutated = json.loads(exp0018_plan.read_text(encoding="utf-8"))
    mutated["sensitivity_applied_to_values"] = True
    _write_json(plan, mutated)

    with pytest.raises(
        count_plan.QualifiedCountPlanError,
        match="identity or claims changed",
    ):
        count_plan.validate_pair(preflight, plan)


def test_exp0018_rejects_predecessor_artifacts_and_wrong_streams(
    exp0017_public_fixture: Path,
    exp0017_preflight: Path,
    exp0017_plan: Path,
    tmp_path: Path,
) -> None:
    with pytest.raises(count_plan.QualifiedCountPlanError, match="changed"):
        count_plan.validate_pair(exp0017_preflight, exp0017_plan)

    parent = tmp_path / "attempt"
    parent.mkdir()
    output = parent / "profile-preflight.json"
    configuration = exp0017_public_fixture / "configuration.json"
    environment = dict(os.environ)
    environment["EEW_GATE_A_EXP0018_PROFILE_PREFLIGHT_PATH"] = str(output)
    refused = subprocess.run(
        [
            "cargo",
            "run",
            "--locked",
            "-p",
            "eew-core",
            "--example",
            "gate_a_coverage",
            "--",
            "event-rich-exp0018-qualified-count-profile-preflight",
            str(exp0017_public_fixture / "inputs"),
            str(exp0017_public_fixture / "receipt.json"),
            str(configuration),
            _sha256(configuration),
            EXP0018_REGISTRATION_SHA256,
        ],
        cwd=REPOSITORY_ROOT,
        env=environment,
        check=False,
        capture_output=True,
        text=True,
    )
    assert refused.returncode != 0
    assert not output.exists()
