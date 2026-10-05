"""Authored end-to-end checks for the explicitly separate development mode."""

from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import subprocess
from datetime import UTC, datetime
from pathlib import Path

import numpy as np
import pytest

from eew_reference import exp0018_qualified_count_domain_evaluation as count
from eew_reference import exp0018_qualified_count_domain_public_fixture as public
from eew_reference import qualified_count_development as development
from test_exp0017_profile_plan import (
    exp0017_public_fixture as exp0017_public_fixture,
)
from test_exp0017_profile_plan import (
    exp0018_public_fixture as exp0018_public_fixture,
)

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
CURRENT_DECODER = "miniseed-rs/0.2.1+eew-preflight/2+eew-steim/1"


def test_decoder_basis_binding_and_released_basis_reader(
    development_export: Path,
) -> None:
    admitted = json.loads((development_export / "admitted-integers.json").read_bytes())
    stream = admitted["streams"][0]
    entries = stream["input_bases"]
    count._basis_catalog(
        entries,
        stream["fdsn"],
        first_sample_anchor=True,
        miniseed_parser_identity=CURRENT_DECODER,
    )
    with pytest.raises(
        count.QualifiedCountEvaluationError, match="parser identity disagrees"
    ):
        count._basis_catalog(
            entries,
            stream["fdsn"],
            first_sample_anchor=True,
            miniseed_parser_identity="miniseed-rs/0.2.1+eew-preflight/1",
        )
    # Reproduce the released field shape and its own content identity.
    for entry in entries:
        del entry["basis"]["miniseed_parser_identity"]
        entry["basis_sha256"] = public._rust_ordered_domain_hash(
            count.INPUT_BASIS_HASH_DOMAIN, entry["basis"]
        )
    assert count._basis_catalog(entries, stream["fdsn"], first_sample_anchor=True)
    with pytest.raises(
        count.QualifiedCountEvaluationError, match="parser identity disagrees"
    ):
        count._basis_catalog(
            entries,
            stream["fdsn"],
            first_sample_anchor=True,
            miniseed_parser_identity=CURRENT_DECODER,
        )


@pytest.mark.parametrize("phase", [0, 8_393_000])
@pytest.mark.parametrize("defect", ["missing", "duplicate", "phase_jump"])
def test_review_windows_keep_native_phase_and_reject_broken_grids(
    monkeypatch: pytest.MonkeyPatch, phase: int, defect: str
) -> None:
    start = 1_483_228_800_000_000_000
    size = count.REVIEW_WINDOW_SAMPLES
    timestamps = (
        start + phase + np.arange(3 * size, dtype=np.int64) * count.SAMPLE_PERIOD_NANOS
    )
    values = np.repeat(np.asarray([1.0, 2.0, 0.0]), size)
    if defect == "missing":
        timestamps = np.delete(timestamps, 2 * size + 100)
        values = np.delete(values, 2 * size + 100)
    elif defect == "duplicate":
        timestamps[2 * size + 100] = timestamps[2 * size + 99]
    else:
        timestamps[2 * size + 100] += 1
    before = timestamps.copy()

    def valid_arrays(
        stream: count.ReferenceStream, interval: str
    ) -> tuple[count.Int64Array, count.FloatArray]:
        assert stream.station_id == "GSC" and interval == "review"
        return timestamps, values

    monkeypatch.setattr(count, "_valid_reference_arrays", valid_arrays)
    stream = count.ReferenceStream("GSC", "CI.GSC.--.HNZ", (), len(timestamps))
    references = count.ReferenceBundle(
        {stream.fdsn: stream}, (), "0" * 64, np.asarray([], dtype=np.float64), {}
    )
    selection = count._select_review_slices(
        {"non_catalog_interval_ids": ["review"], "catalog_contexts": []},
        {
            "intervals": [
                {
                    "interval_id": "review",
                    "start_unix_nanos": start,
                    "end_exclusive_unix_nanos": start + 3 * count.REVIEW_WINDOW_NANOS,
                }
            ]
        },
        references,
    )["by_station"]["GSC"]
    assert selection["eligible_quiet_noisy_windows"] == 2
    assert selection["quiet"]["start_unix_nanos"] == start
    assert selection["noisy"]["start_unix_nanos"] == start + count.REVIEW_WINDOW_NANOS
    np.testing.assert_array_equal(timestamps, before)


def _sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _write(path: Path, value: object) -> None:
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8", newline="\n")


@pytest.fixture(scope="session")
def development_inputs(
    exp0018_public_fixture: Path, tmp_path_factory: pytest.TempPathFactory
) -> Path:
    root = tmp_path_factory.mktemp("count-development") / "inputs-bundle"
    shutil.copytree(exp0018_public_fixture, root)
    configuration = json.loads((root / "configuration.json").read_bytes())
    days = sorted(
        {
            datetime.fromtimestamp(
                item["start_unix_nanos"] // 1_000_000_000, UTC
            ).strftime("%Y-%j")
            for item in configuration["intervals"]
        }
    )
    stations = []
    for station in configuration["stations"]:
        sources = [stream["fdsn"].split(".") for stream in station["streams"]]
        stations.append(
            {
                "station": station["station_id"],
                "split_role": "development",
                "location": "" if sources[0][2] == "--" else sources[0][2],
                "channels": [source[3] for source in sources],
            }
        )
    _write(
        root / "development-request.json",
        {
            "schema_version": "eew.scedc-corpus-plan.request/1",
            "stage": "gate_a_development",
            "plan_id": configuration["corpus"]["plan_id"],
            "stations": stations,
            "days": days,
        },
    )
    return root


def _export_command(root: Path, output: Path, request: Path | None = None) -> list[str]:
    configuration = root / "configuration.json"
    request = request or root / "development-request.json"
    return [
        "cargo",
        "run",
        "--locked",
        "-p",
        "eew-core",
        "--example",
        "gate_a_coverage",
        "--",
        "event-rich-qualified-count-development-export",
        str(root / "inputs"),
        str(root / "receipt.json"),
        str(configuration),
        _sha(configuration),
        str(request),
        _sha(request),
        str(output),
    ]


@pytest.fixture(scope="session")
def development_export(development_inputs: Path) -> Path:
    output = development_inputs.parent / "production"
    subprocess.run(
        _export_command(development_inputs, output),
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    return output


def _arguments(root: Path, production: Path, output: Path) -> argparse.Namespace:
    return argparse.Namespace(
        object_root=str(root / "inputs"),
        receipt=str(root / "receipt.json"),
        configuration=str(root / "configuration.json"),
        development_request=str(root / "development-request.json"),
        production_directory=str(production),
        manifest_sha256=_sha(production / "manifest.json"),
        output=str(output),
        review_criteria=None,
        review_criteria_sha256=None,
        diagnostic_directory=str(output.parent / "diagnostics"),
    )


def test_candidate_development_keeps_health_native_owners_and_unselected_methods(
    development_inputs: Path, tmp_path: Path
) -> None:
    output = tmp_path / "candidate-production"
    command = _export_command(development_inputs, output)
    command[command.index("event-rich-qualified-count-development-export")] = (
        "event-rich-qualified-count-candidate-development"
    )
    subprocess.run(
        command,
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
        timeout=120,
    )
    result_path = output / "result.json"
    result_hash = _sha(result_path)
    result = json.loads(result_path.read_bytes())
    assert result["schema_version"] == "eew.qualified-count-candidate-development/2"
    assert (
        result["input_pipeline_identity"] == "eew-core/qualified-count-detector-input/3"
    )
    assert result["configuration_sha256"] == _sha(
        development_inputs / "configuration.json"
    )
    assert result["development_only"] and not result["registered_experiment_run"]
    assert not result["phase_picking"] and not result["false_pick_rate_assessed"]
    assert not result["scientific_detector_selection"]
    assert not result["warning_capability"]
    expected = sum(row["valid_samples"] for row in result["upstream"])
    observed = sum(
        stream["requested_offered_samples"]
        + stream["requested_health_excluded_samples"]
        for stream in result["streams"].values()
    )
    assert observed == expected
    for stream in result["streams"].values():
        frames = stream["frames"]
        assert (
            stream["offered_interval_union_nanos"]
            <= stream["offered_sample_duration_nanos"]
        )
        assert stream["dsp_warmup_samples"] > 0
        assert stream["offered_samples"] == (
            stream["requested_offered_samples"]
            + stream["boundary_padding_offered_samples"]
        )
        assert {method["detector"] for method in stream["methods"]} == {
            "recursive-sta-lta",
            "baer-kradolfer-recursive",
        }
        for frame in frames:
            assert (
                frame["end_exclusive_unix_nanos"] - frame["start_unix_nanos"]
                == frame["sample_count"] * 10_000_000
            )
            assert frame["source_ownership"]["sample_count"] == frame["sample_count"]
            assert frame["basis_sha256"] in stream["input_bases"]
            assert frame["health"]["detection_recommendation"] in {
                "no_restriction",
                "downweight",
                "exclude",
            }
        for method in stream["methods"]:
            assert method["threshold_basis"] == "unselected"
            assert method["threshold_version"] == "unselected/1"
            assert method["noise_warmup_samples"] > 0
            assert (
                method["requested_noise_warmup_samples"]
                <= method["noise_warmup_samples"]
            )
            assert method["requested_noise_updates"] <= method["noise_updates"]
            assert method["requested_candidate_count"] == sum(
                candidate["emission_within_requested_interval"]
                for candidate in method["candidates"]
            )
            assert method["candidate_count"] == len(method["candidates"])
            for candidate in method["candidates"]:
                assert candidate["reference_match"] == "unreviewed"
                owner = frames[candidate["first_crossing_frame_ordinal"]]
                assert (
                    candidate["first_crossing_raw_record_sha256"]
                    == owner["source_ownership"]["raw_record_sha256"]
                )
                assert candidate["state_epoch"] == owner["state_epoch"]
                delta = (
                    candidate["first_crossing_source_index"]
                    - owner["source_ownership"]["source_first_index"]
                )
                assert 0 <= delta < owner["sample_count"]
                assert candidate["first_crossing_unix_nanos"] == (
                    owner["start_unix_nanos"] + delta * 10_000_000
                )
                assert (
                    candidate["first_crossing_unix_nanos"]
                    <= candidate["latest_sample_used_unix_nanos"]
                )
        for method_index, method in enumerate(stream["methods"]):
            warmup = 0
            updates = 0
            for frame in frames:
                ranges = frame["detector_observations"][method_index]
                offered: set[int] = set()
                for spans in ranges["phases"].values():
                    for first, end in spans:
                        indices = set(range(first, end))
                        assert not offered.intersection(indices)
                        offered.update(indices)
                valid_from = frame["validity"]["valid_from_sample_index"]
                expected_indices = (
                    set(range(valid_from, frame["sample_count"]))
                    if valid_from is not None and frame["eligibility"] != "excluded"
                    else set()
                )
                assert offered == expected_indices
                warmup += sum(
                    end - first for first, end in ranges["phases"].get("warmup", [])
                )
                updates += sum(end - first for first, end in ranges["noise_updates"])
                assert all(
                    index in offered
                    for first, end in ranges["characteristic_unavailable"]
                    for index in range(first, end)
                )
            assert warmup == method["noise_warmup_samples"]
            assert updates == method["noise_updates"]
    refused = subprocess.run(
        command, cwd=REPOSITORY_ROOT, capture_output=True, text=True, timeout=120
    )
    assert refused.returncode != 0 and _sha(result_path) == result_hash
    command[-1] = str(tmp_path / "zero-state-candidates")
    command.append("zero_state")
    refused = subprocess.run(
        command, cwd=REPOSITORY_ROOT, capture_output=True, text=True, timeout=120
    )
    assert refused.returncode != 0
    assert "requires the Gate A first-sample-anchor scope" in refused.stderr
    assert not Path(command[-2]).exists()


def test_actual_development_export_reconstructs_without_a_registered_run(
    development_inputs: Path,
    development_export: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    order: list[str] = []
    original = count._read_sidecar
    reconstruct = count.reconstruct_references

    def read(
        directory: Path, descriptor: count.JsonObject, label: str
    ) -> tuple[bytes, count.JsonObject, str]:
        order.append(str(descriptor["relative_path"]))
        return original(directory, descriptor, label)

    def freeze(*args: object, **kwargs: object) -> count.ReferenceBundle:
        result = reconstruct(*args, **kwargs)  # type: ignore[arg-type]
        order.append("reference-frozen")
        return result

    monkeypatch.setattr(count, "_read_sidecar", read)
    monkeypatch.setattr(count, "reconstruct_references", freeze)
    args = _arguments(development_inputs, development_export, tmp_path / "result.json")
    result = development.evaluate(args)
    assert result["schema_version"] == development.RESULT_SCHEMA
    assert result["input_conditioning"] == count.FIRST_SAMPLE_ANCHOR_IDENTITY
    assert result["development_only"] is True
    assert result["registered_experiment_run"] is False
    assert result["numerical_verdict"] == "insufficient_evidence"
    assert result["gate_a"] == "pending_development_review"
    assert result["independent_waveform_decode_count"] == 0
    assert order == [
        "admitted-integers.json",
        "reference-frozen",
        "candidate-values.json",
    ]
    for metric in result["numerical_comparisons"].values():
        assert metric["comparison_samples"] == 138
        assert metric["samplewise_tolerance_violations"] == 0
        assert metric["failed_conditions"] == []
    assert result["diagnostics"]["development_only"] is True
    assert result["diagnostics"]["artifact_count"] > 0
    assert all(
        artifact["reviewer_plot_is_candidate_name_blinded"] is False
        for artifact in result["diagnostics"]["artifacts"]
    )
    before = Path(args.output).read_bytes()
    with pytest.raises(ValueError, match="result must be new"):
        development.evaluate(args)
    assert Path(args.output).read_bytes() == before


@pytest.mark.parametrize(
    "mutation,expected",
    [
        ("protected", "protected or unknown"),
        ("day", "development days"),
        ("channel", "development channels"),
        ("bad_calendar", "supported calendar"),
    ],
)
def test_export_refuses_outside_development_scope_before_outputs(
    development_inputs: Path,
    tmp_path: Path,
    mutation: str,
    expected: str,
) -> None:
    request = json.loads((development_inputs / "development-request.json").read_bytes())
    if mutation == "protected":
        request["stations"][0]["split_role"] = "protected"
    elif mutation == "day":
        request["days"] = ["1970-001"]
    elif mutation == "channel":
        request["stations"][0]["channels"] = []
    else:
        request["days"] = ["2100-366"]
    path = tmp_path / "request.json"
    _write(path, request)
    output = tmp_path / "production"
    refused = subprocess.run(
        _export_command(development_inputs, output, path),
        cwd=REPOSITORY_ROOT,
        check=False,
        capture_output=True,
        text=True,
    )
    assert refused.returncode != 0
    assert expected in refused.stderr
    assert not output.exists()


def test_development_export_is_deterministic_and_no_clobber(
    development_inputs: Path,
    development_export: Path,
    tmp_path: Path,
) -> None:
    output = tmp_path / "production"
    command = _export_command(development_inputs, output)
    subprocess.run(
        command, cwd=REPOSITORY_ROOT, check=True, capture_output=True, text=True
    )
    expected = {path.name: path.read_bytes() for path in development_export.iterdir()}
    qualification = json.loads(expected["manifest.json"])["profile_qualification"]
    first_records = qualification["first_records_by_profile"]
    assert set(first_records) == set(qualification["profile_counts"])
    for profile_id, header in first_records.items():
        assert header["profile_id"] == profile_id
        assert header["sample_count"] > 0
        assert (
            header["start_time_unix_nanos"]
            < header["expected_next_sample_time_unix_nanos"]
        )
    assert {path.name: path.read_bytes() for path in output.iterdir()} == expected
    refused = subprocess.run(
        command, cwd=REPOSITORY_ROOT, check=False, capture_output=True, text=True
    )
    assert refused.returncode != 0
    assert {path.name: path.read_bytes() for path in output.iterdir()} == expected


def test_development_reader_rejects_frozen_experiment_identity(
    development_inputs: Path,
    development_export: Path,
    tmp_path: Path,
) -> None:
    production = shutil.copytree(development_export, tmp_path / "production")
    path = production / "manifest.json"
    manifest = json.loads(path.read_bytes())
    manifest["schema_version"] = count.PRODUCTION_SCHEMA
    _write(path, manifest)
    with pytest.raises(ValueError, match="manifest scope"):
        development.evaluate(
            _arguments(development_inputs, production, tmp_path / "result.json")
        )
    assert not (tmp_path / "result.json").exists()


def test_zero_state_development_v1_is_still_readable(
    development_inputs: Path, tmp_path: Path
) -> None:
    production = tmp_path / "zero-state-production"
    subprocess.run(
        [*_export_command(development_inputs, production), "zero_state"],
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    manifest = json.loads((production / "manifest.json").read_bytes())
    assert manifest["schema_version"] == development.LEGACY_PRODUCTION_SCHEMA
    assert "input_conditioning" not in manifest
    result = development.evaluate(
        _arguments(development_inputs, production, tmp_path / "result.json")
    )
    assert result["input_conditioning"] == "zero_state"
    for metric in result["numerical_comparisons"].values():
        assert metric["comparison_samples"] == 138
        assert metric["samplewise_tolerance_violations"] == 0


def test_development_result_failure_removes_only_new_diagnostics(
    development_inputs: Path,
    development_export: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    args = _arguments(development_inputs, development_export, tmp_path / "result.json")
    before = {path.name: _sha(path) for path in development_export.iterdir()}
    monkeypatch.setattr(count, "MAXIMUM_RESULT_BYTES", 1)
    with pytest.raises(ValueError, match="result exceeds"):
        development.evaluate(args)
    assert not Path(args.output).exists()
    assert not Path(args.diagnostic_directory).exists()
    assert {path.name: _sha(path) for path in development_export.iterdir()} == before


def test_single_station_development_uses_metadata_units_and_keeps_frozen_defaults(
    development_inputs: Path,
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    root = shutil.copytree(development_inputs, tmp_path / "inputs-bundle")
    configuration = json.loads((root / "configuration.json").read_bytes())
    configuration.update(
        schema_version="eew.qualified-count-development-run-configuration/1",
        runner_identity="eew-core/qualified-count-development/1",
        result_schema=development.PRODUCTION_SCHEMA,
    )
    configuration["stations"] = configuration["stations"][:1]
    configuration["required_runs"] = configuration["required_runs"][:1]
    _write(root / "configuration.json", configuration)
    request = json.loads((root / "development-request.json").read_bytes())
    request["stations"] = request["stations"][:1]
    _write(root / "development-request.json", request)
    production = tmp_path / "single-production"
    subprocess.run(
        _export_command(root, production),
        cwd=REPOSITORY_ROOT,
        check=True,
        capture_output=True,
        text=True,
    )
    compare = count.compare_candidate_streams

    def check_default_scope(
        *args: object, **kwargs: object
    ) -> count.CandidateEvaluation:
        frozen_kwargs = dict(kwargs)
        frozen_kwargs.pop("required_streams")
        with pytest.raises(count.QualifiedCountEvaluationError, match="omits"):
            compare(*args, **frozen_kwargs)  # type: ignore[arg-type]
        return compare(*args, **kwargs)  # type: ignore[arg-type]

    monkeypatch.setattr(count, "compare_candidate_streams", check_default_scope)
    result = development.evaluate(
        _arguments(root, production, tmp_path / "result.json")
    )
    fdsn = configuration["stations"][0]["streams"][0]["fdsn"]
    assert set(result["numerical_comparisons"]) == {fdsn}
    assert result["numerical_comparisons"][fdsn]["samplewise_tolerance_violations"] == 0
    admitted = json.loads((production / "admitted-integers.json").read_bytes())
    entries = admitted["streams"][0]["input_bases"]
    unit = entries[0]["basis"]["declared_input_unit"]
    with pytest.raises(count.QualifiedCountEvaluationError, match="basis"):
        count._basis_catalog(
            entries,
            fdsn,
            first_sample_anchor=True,
            required_unit="M/S" if unit == "M/S**2" else "M/S**2",
        )
    assert {"CI.GSC.--.HNZ", "CI.PASC.00.HHZ"} == count.REQUIRED_STREAMS
    assert count.REQUIRED_UNITS == {"CI.GSC.--.HNZ": "M/S**2", "CI.PASC.00.HHZ": "M/S"}


def test_development_owner_profile_does_not_expand_frozen_reader(
    development_export: Path,
) -> None:
    admitted = json.loads((development_export / "admitted-integers.json").read_bytes())
    row = admitted["streams"][0]["frames"][0]["owner_runs"][0].copy()
    profile = "39495b9151adc561130a2db7c6fa867c038366b144ae1cfe3651e3ce8974d128"
    row[10] = profile
    with pytest.raises(count.QualifiedCountEvaluationError, match="owner provenance"):
        count._owner_run(row)
    allowed = public.REQUIRED_PROFILES | {profile}
    assert count._owner_run(row, allowed).profile_id == profile
    row[10] = "f" * 64
    with pytest.raises(count.QualifiedCountEvaluationError, match="owner provenance"):
        count._owner_run(row, allowed)
