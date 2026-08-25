from __future__ import annotations

import json
import shutil
import subprocess
import sys
from dataclasses import replace
from pathlib import Path
from typing import Any, Protocol, cast

import numpy as np
import pytest

from eew_reference import gate_a_record_reference as record_reference
from eew_reference import gate_a_stage_two as legacy
from eew_reference.gate_a_record_reference import (
    ALIGNMENT_IDENTITY,
    MAX_PUBLIC_JSON_BYTES,
    NATIVE_PERIOD_NANOS,
    FloatArray,
    RecordTarget,
    ReferenceRecord,
    StageTwoError,
    build_record_alignment_plan,
    evaluate_public_fixture,
)

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]


class _TraceLike(Protocol):
    data: object


@pytest.fixture(scope="session")
def public_fixture(tmp_path_factory: pytest.TempPathFactory) -> Path:
    root = tmp_path_factory.mktemp("exp0010-rust") / "fixture"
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
    return root


def _production(root: Path) -> dict[str, Any]:
    return cast(
        dict[str, Any],
        json.loads((root / "production.json").read_text(encoding="utf-8")),
    )


def _first_channel(root: Path) -> dict[str, Any]:
    return cast(
        dict[str, Any],
        _production(root)["intervals"][0]["frames"][0]["channels"][0],
    )


def _first_object(root: Path) -> tuple[dict[str, Any], bytes]:
    channel = _first_channel(root)
    path = root / channel["waveform_object_relative_path"]
    return channel, path.read_bytes()


def _reference_record() -> ReferenceRecord:
    return ReferenceRecord(
        interval_id="interval-a",
        fdsn="XF.S001.00.HHZ",
        object_identity="b" * 64,
        ordinal=0,
        raw_offset=0,
        record_length=512,
        record_sha256="a" * 64,
        start_nanos=1_000_000_000,
        sample_count=6,
        sample_period_nanos=NATIVE_PERIOD_NANOS,
        timing_precision_basis="mini_seed2_fixed_header",
        timing_quantum_nanos=100_000,
        encoding_code=3,
        byte_order_code=0,
        segment_id="c" * 64,
        segment_sample_offset=0,
    )


def _target() -> RecordTarget:
    return RecordTarget(
        station_id="S001",
        interval_id="interval-a",
        fdsn="XF.S001.00.HHZ",
        window_index=1,
        output_index=1,
        native_index=2,
        production_timestamp=1_020_000_000,
        capture_record_id="a" * 64,
        source_sample_index=2,
        expected_record_start_nanos=1_000_000_000,
        expected_record_precision_basis="mini_seed2_fixed_header",
        expected_record_quantum_nanos=100_000,
        expected_reference_timestamp=1_020_000_000,
        signed_owner_residual_nanos=0,
        allowed_residual_nanos=200_001,
        precondition_failure=None,
    )


def _alignment_inputs(
    root: Path,
) -> tuple[list[RecordTarget], list[ReferenceRecord]]:
    production = _production(root)
    production["_fixture_root"] = str(root)
    targets, bindings, _ = record_reference._public_fixture_targets(production)
    records = [record for binding in bindings for record in binding.topology.records]
    return targets, records


def test_actual_rust_fixture_passes_and_is_deterministic(
    public_fixture: Path, tmp_path: Path
) -> None:
    first = evaluate_public_fixture(public_fixture)
    assert first["all_registered_public_invariants_pass"] is True
    assert first["expected_shape_pass"] is True
    assert first["expected_rows_pass"] is True
    assert first["value_mismatches"] == 0
    assert first["alignment"]["alignment_identity"] == ALIGNMENT_IDENTITY
    assert first["alignment"]["status_counts"] == {"mapped": 60}
    assert first["topology"] == {
        "record_count": 24,
        "segment_count": 12,
        "transport_record_boundaries": 12,
        "per_transport_record_signal_resets": 0,
        "header_only_and_full_decode_topology_equal": True,
        "warning_count": 24,
    }

    second_root = tmp_path / "second-fixture"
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
            str(second_root),
        ],
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    first_files = {
        path.relative_to(public_fixture): path.read_bytes()
        for path in public_fixture.rglob("*")
        if path.is_file()
    }
    second_files = {
        path.relative_to(second_root): path.read_bytes()
        for path in second_root.rglob("*")
        if path.is_file()
    }
    assert first_files == second_files
    assert evaluate_public_fixture(second_root) == first

    refused = subprocess.run(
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
            str(second_root),
        ],
        cwd=REPOSITORY_ROOT,
        check=False,
        capture_output=True,
        text=True,
    )
    assert refused.returncode != 0
    assert "new and no-clobber" in refused.stderr


def test_record_sample_plan_is_permutation_and_amplitude_independent(
    public_fixture: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    targets, records = _alignment_inputs(public_fixture)
    entries, original = build_record_alignment_plan(targets, records)
    permuted_entries, permuted = build_record_alignment_plan(
        list(reversed(targets)), list(reversed(records))
    )
    assert permuted_entries == entries
    assert permuted["plan_sha256"] == original["plan_sha256"]
    assert permuted["mapping_rows_sha256"] == original["mapping_rows_sha256"]

    baseline = evaluate_public_fixture(public_fixture)
    decode = record_reference._decode_record_header

    def amplitude_mutation(
        record: bytes,
        expected_fdsn: str,
        basis: str,
        quantum: int,
        *,
        headonly: bool,
    ) -> tuple[Any, int, int, tuple[str, ...]]:
        trace, start, count, warnings = decode(
            record, expected_fdsn, basis, quantum, headonly=headonly
        )
        if not headonly:
            trace = trace.copy()
            trace.data = np.asarray(trace.data) + 1
        return trace, start, count, warnings

    monkeypatch.setattr(record_reference, "_decode_record_header", amplitude_mutation)
    changed = evaluate_public_fixture(public_fixture)
    assert changed["alignment"]["plan_sha256"] == baseline["alignment"]["plan_sha256"]
    assert (
        changed["alignment"]["mapping_rows_sha256"]
        == baseline["alignment"]["mapping_rows_sha256"]
    )
    assert changed["value_mismatches"] == 60
    assert changed["all_registered_public_invariants_pass"] is False


def test_header_full_decode_disagreement_fails_public_gate(
    public_fixture: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    decode = record_reference._decode_record_header

    def changed_header(
        record: bytes,
        expected_fdsn: str,
        basis: str,
        quantum: int,
        *,
        headonly: bool,
    ) -> tuple[Any, int, int, tuple[str, ...]]:
        trace, start, count, warnings = decode(
            record, expected_fdsn, basis, quantum, headonly=headonly
        )
        if not headonly:
            start += 1
        return trace, start, count, warnings

    monkeypatch.setattr(record_reference, "_decode_record_header", changed_header)
    result = evaluate_public_fixture(public_fixture)
    assert result["topology"]["header_only_and_full_decode_topology_equal"] is False
    assert result["all_registered_public_invariants_pass"] is False


def test_signal_processing_runs_once_per_uninterrupted_segment(
    public_fixture: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    production = _production(public_fixture)
    production["_fixture_root"] = str(public_fixture)
    _, bindings, _ = record_reference._public_fixture_targets(production)
    calls: list[int] = []

    def process(
        trace: _TraceLike,
        inventory: object,
        output_unit: str,
        residual_delay_seconds: float,
    ) -> tuple[FloatArray, list[str]]:
        del inventory, output_unit, residual_delay_seconds
        values = np.asarray(trace.data, dtype=np.float64)
        calls.append(int(values.size))
        return values, []

    monkeypatch.setattr(legacy, "_process_reference_trace", process)
    for binding in bindings:
        processed, _ = record_reference._decoded_segments(binding, None, "ACC", 0.0)
        assert next(iter(processed.values())).size == 12
    assert calls == [12] * 12


@pytest.mark.parametrize("fraction_delta", [200, -200])
def test_gap_and_overlap_split_without_silent_bridge(
    public_fixture: Path, fraction_delta: int
) -> None:
    channel, source = _first_object(public_fixture)
    data = bytearray(source)
    second_fraction_offset = 512 + 28
    fraction = int.from_bytes(
        data[second_fraction_offset : second_fraction_offset + 2], "big"
    )
    changed = fraction + fraction_delta
    assert 0 <= changed <= 9_999
    data[second_fraction_offset : second_fraction_offset + 2] = changed.to_bytes(
        2, "big"
    )
    topology = record_reference._build_record_topology(
        bytes(data),
        interval_id="interval-a",
        fdsn=channel["fdsn"],
        object_identity=record_reference._sha256_bytes(bytes(data)),
        selection_start_nanos=legacy._utc_nanos(
            channel["selection_start_utc"], "selection start"
        ),
        selection_end_nanos=legacy._utc_nanos(
            channel["selection_end_exclusive_utc"], "selection end"
        ),
    )
    assert len(topology.records) == 2
    assert len(topology.segments) == 2


def test_wrong_owner_index_hash_header_and_duplicate_are_typed() -> None:
    record = _reference_record()
    entries, report = build_record_alignment_plan([_target()], [record])
    assert entries[0].status == "mapped"
    assert report["all_targets_mapped_once"] is True

    cases = [
        (replace(_target(), capture_record_id="d" * 64), "missing_reference_record"),
        (replace(_target(), source_sample_index=6), "source_sample_index_out_of_range"),
        (
            replace(_target(), expected_record_start_nanos=1_000_000_001),
            "record_header_mismatch",
        ),
    ]
    for target, expected in cases:
        observed, _ = build_record_alignment_plan([target], [record])
        assert observed[0].status == expected

    duplicate, _ = build_record_alignment_plan([_target()], [record, record])
    assert duplicate[0].status == "duplicate_reference_record"
    reused, _ = build_record_alignment_plan([_target(), _target()], [record])
    assert [entry.status for entry in reused] == [
        "duplicate_reference_reuse",
        "duplicate_reference_reuse",
    ]


def test_malformed_and_wrong_rate_records_fail_closed(public_fixture: Path) -> None:
    channel, source = _first_object(public_fixture)
    malformed = bytearray(source)
    malformed[:6] = b"ABCDEF"
    with pytest.raises(StageTwoError, match="miniSEED 2 data records"):
        record_reference._build_record_topology(
            bytes(malformed),
            interval_id="interval-a",
            fdsn=channel["fdsn"],
            object_identity="a" * 64,
            selection_start_nanos=0,
            selection_end_nanos=4_000_000_000_000_000_000,
        )

    wrong_rate = bytearray(source)
    wrong_rate[32:34] = (50).to_bytes(2, "big", signed=True)
    with pytest.raises(StageTwoError, match="not exactly 100 Hz"):
        record_reference._build_record_topology(
            bytes(wrong_rate),
            interval_id="interval-a",
            fdsn=channel["fdsn"],
            object_identity="b" * 64,
            selection_start_nanos=0,
            selection_end_nanos=4_000_000_000_000_000_000,
        )

    duplicate = source[:512] + source[:512]
    with pytest.raises(StageTwoError, match="repeats a raw-record identity"):
        record_reference._build_record_topology(
            duplicate,
            interval_id="interval-a",
            fdsn=channel["fdsn"],
            object_identity="c" * 64,
            selection_start_nanos=0,
            selection_end_nanos=4_000_000_000_000_000_000,
        )


def test_wrong_object_hash_is_rejected(public_fixture: Path, tmp_path: Path) -> None:
    root = tmp_path / "fixture"
    shutil.copytree(public_fixture, root)
    manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
    object_path = root / manifest["objects"][0]["relative_path"]
    changed = bytearray(object_path.read_bytes())
    changed[-1] ^= 1
    object_path.write_bytes(changed)
    with pytest.raises(StageTwoError, match="object evidence disagrees"):
        evaluate_public_fixture(root)


def test_public_evaluator_cli_is_atomic_no_clobber(
    public_fixture: Path, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "result.json"
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "eew-gate-a-record-reference-fixture",
            "--fixture-root",
            str(public_fixture),
            "--output",
            str(output),
        ],
    )
    assert record_reference.public_fixture_main() == 0
    retained = output.read_bytes()
    assert record_reference.public_fixture_main() == 1
    assert output.read_bytes() == retained


def test_public_json_artifact_cap_is_enforced(tmp_path: Path) -> None:
    root = tmp_path / "oversized"
    root.mkdir()
    (root / "manifest.json").write_bytes(b" " * (MAX_PUBLIC_JSON_BYTES + 1))
    with pytest.raises(StageTwoError, match="size is outside its bound"):
        evaluate_public_fixture(root)
