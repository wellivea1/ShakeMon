"""Synthetic and failure-mode tests for the frozen EXP-0008 Stage-2 tool."""

from __future__ import annotations

import copy
import hashlib
import json
import math
from pathlib import Path
from typing import cast

import numpy as np
import pytest
from obspy import UTCDateTime  # type: ignore[import-untyped]
from scipy import signal  # type: ignore[import-untyped]

from eew_reference.gate_a_stage_two import (
    CONFIGURATION_SCHEMA,
    CRITERIA_SCHEMA,
    EDGE_RULE,
    EVIDENCE_CLASS,
    FINE_POINTS,
    PRODUCTION_EXPORTER_IDENTITY,
    PRODUCTION_SCHEMA,
    STAGE_ONE_EVALUATION_SCHEMA,
    STAGE_ONE_EVALUATOR_IDENTITY,
    JsonObject,
    ProductionStation,
    ReferenceStream,
    StageTwoError,
    _absolute_argument_path,
    _atomic_write_new,
    _direction_row,
    _encode_result_with_budget,
    _frame_series,
    _read_bound_json,
    _sanitize_result,
    _select_exact_reference_timestamps,
    _validate_lineage,
    _validate_stream_design,
    evaluate_response_grid,
    fractional_delay_fft,
    natural_metric,
    natural_vector_metric,
    production_station_data,
    select_review_slices,
    validate_criteria,
    write_review_plots,
)

HASH_A = "a" * 64
HASH_B = "b" * 64
HASH_C = "c" * 64
HASH_D = "d" * 64
FRAME_START_NANOS = 1_483_228_800_000_000_000


def criteria_fixture() -> JsonObject:
    return {
        "schema_version": CRITERIA_SCHEMA,
        "experiment_id": "EXP-0008",
        "packages": {
            "python": "3.14",
            "numpy": "2.5.2",
            "scipy": "1.18.0",
            "obspy": "1.5.0",
        },
        "response_grid": {
            "fine_points": 16_385,
            "coarse_points": 4_097,
            "low_hz": 0.5,
            "high_hz": 20.0,
            "endpoint_inclusive": True,
            "normalization_frequency_hz": 1.0,
            "normalization_identity": "complete-evalresp-magnitude-anchor/1",
            "evalresp_delay_convention": "default-correction-applied",
            "production_phase_reconciliation": (
                "multiply-exp-positive-j-two-pi-f-declared-correction/1"
            ),
            "rms_identity": "frequency-trapezoidal-rms/1",
            "resolution_guard_identity": ("fine-plus-absolute-fine-coarse-delta/1"),
            "engine_limits": {
                "maximum_magnitude_difference": 1.0e-6,
                "rms_magnitude_difference": 1.0e-7,
                "absolute_mean_group_delay_difference_seconds": 5.0e-6,
                "group_delay_difference_spread_seconds": 5.0e-6,
            },
            "corrected_transfer_limits": {
                "maximum_magnitude_error": 0.01,
                "rms_magnitude_error": 0.005,
                "absolute_mean_delay_error_seconds": 0.0005,
                "delay_spread_seconds": 0.00025,
            },
        },
        "natural_reference": {
            "remove_response_identity": ("ObsPy-1.5.0-Trace.remove_response/evalresp"),
            "output_unit_by_station": {"GSC": "ACC", "PASC": "VEL"},
            "water_level": None,
            "pre_filt_hz": [0.25, 0.4, 22.0, 25.0],
            "zero_mean": True,
            "taper": True,
            "taper_fraction": 0.05,
            "high_pass_order": 4,
            "high_pass_hz": 0.5,
            "low_pass_order": 4,
            "low_pass_hz": 20.0,
            "fractional_delay_identity": "zero-padded-rfft-phase-shift/1",
            "anti_alias_taps": 65,
            "anti_alias_window": "hamming",
            "anti_alias_cutoff_hz": 20.0,
            "target_sample_rate_hz": 50,
            "known_residual_delay_source": "production-declared-no-fit",
            "causal_filter_application": True,
            "decimation_identity": "causal-100-to-50-exact-UTC-grid/1",
            "orientation_identity": ("StationXML-azimuth-dip-direction-rows-only/1"),
            "timestamp_join_identity": "exact-no-shift-no-interpolation/1",
            "edge_rule": EDGE_RULE,
        },
        "natural_limits": {
            "candidate_samples_per_station": 30_000,
            "reference_rms_floor": 1.0e-20,
            "normalized_rmse_maximum": 0.02,
            "rms_ratio": [0.98, 1.02],
            "absolute_peak_ratio": [0.95, 1.05],
            "zero_lag_pearson_minimum": 0.995,
            "cross_correlation_lags": [-2, -1, 0, 1, 2],
            "best_lag": 0,
            "finite_values_required": True,
            "canonical_station_metric_identity": ("three-component-vector-time-lag/1"),
            "insufficient_evidence_reasons": [
                "candidate_sample_floor",
                "reference_rms_floor",
                "missing_timestamp_join",
                "correlation_variance_floor",
                "absent_review_class",
            ],
        },
        "review_plan": {
            "robust_rms_identity": "five-percent-trimmed-vector-rms/1",
            "non_catalog_interval_ids": ["quiet-a", "quiet-b"],
            "catalog_contexts": [
                {
                    "interval_id": "event-a",
                    "event_id": "one",
                    "origin_utc": "2017-01-01T00:00:00Z",
                    "magnitude": 3.2,
                    "distance_km_by_station": {"GSC": 40.0, "PASC": 80.0},
                },
                {
                    "interval_id": "event-b",
                    "event_id": "two",
                    "origin_utc": "2017-01-02T00:00:00Z",
                    "magnitude": 3.6,
                    "distance_km_by_station": {"GSC": 90.0, "PASC": 30.0},
                },
                {
                    "interval_id": "event-c",
                    "event_id": "three",
                    "origin_utc": "2017-01-03T00:00:00Z",
                    "magnitude": 3.4,
                    "distance_km_by_station": {"GSC": 20.0, "PASC": 70.0},
                },
            ],
            "maximum_catalog_contexts_per_station": 2,
            "review_all_predeclared_catalog_contexts": True,
            "required_morphologies": ["impulsive", "emergent"],
            "continuity_identity": "every-reset-plus-first-recovery/1",
            "catalog_supplies_phase_truth": False,
        },
        "claim_limits": {
            "detector_threshold_tuning": False,
            "detector_or_picker_selection": False,
            "protected_comparison": False,
            "captured_or_modeled_latency": False,
            "warning_time": False,
            "warning_capability": False,
            "operational_qualification": False,
        },
    }


def natural_signal(count: int = 30_000) -> np.ndarray[tuple[int], np.dtype[np.float64]]:
    time = np.arange(count, dtype=np.float64) / 50.0
    return np.asarray(
        np.sin(2.0 * np.pi * 1.7 * time)
        + 0.37 * np.sin(2.0 * np.pi * 4.3 * time + 0.2),
        dtype=np.float64,
    )


class TestNaturalMetric:
    def test_identical_scalar_record_passes(self) -> None:
        reference = natural_signal()
        metric = natural_metric(reference.copy(), reference)
        assert metric.verdict == "pass"
        assert metric.best_lag == 0
        assert metric.normalized_rmse == pytest.approx(0.0, abs=1e-15)
        assert metric.rms_ratio == pytest.approx(1.0, abs=1e-15)

    def test_insufficient_count_is_not_a_failure_or_pass(self) -> None:
        reference = natural_signal(29_999)
        metric = natural_metric(reference.copy(), reference)
        assert metric.verdict == "insufficient_evidence"
        assert "candidate_sample_floor" in metric.failures

    def test_negligible_and_zero_variance_references_are_insufficient(self) -> None:
        negligible = np.zeros(30_000, dtype=np.float64)
        floor_metric = natural_metric(negligible.copy(), negligible)
        assert floor_metric.verdict == "insufficient_evidence"
        assert floor_metric.normalized_rmse is None

        constant = np.ones(30_000, dtype=np.float64)
        variance_metric = natural_metric(constant.copy(), constant)
        assert variance_metric.verdict == "insufficient_evidence"
        assert variance_metric.zero_lag_pearson is None
        json.dumps(variance_metric.__dict__, allow_nan=False)

    def test_shifted_scalar_record_cannot_pass_zero_lag(self) -> None:
        reference = natural_signal()
        production = np.empty_like(reference)
        production[0] = reference[0]
        production[1:] = reference[:-1]
        metric = natural_metric(production, reference)
        assert metric.verdict == "fail"
        assert metric.best_lag != 0
        assert "best_cross_correlation_lag" in metric.failures

    def test_vector_lags_move_in_time_not_between_components(self) -> None:
        base = natural_signal()
        reference = np.column_stack(
            (base, 0.5 * np.cos(np.arange(base.size) / 13.0), -0.25 * base)
        )
        identical = natural_vector_metric(reference.copy(), reference)
        assert identical.verdict == "pass"
        assert identical.best_lag == 0

        shifted = np.empty_like(reference)
        shifted[0] = reference[0]
        shifted[1:] = reference[:-1]
        metric = natural_vector_metric(shifted, reference)
        assert metric.best_lag != 0
        assert metric.verdict == "fail"


def test_fractional_delay_has_the_registered_positive_delay_sign() -> None:
    values = np.zeros(1_024, dtype=np.float64)
    values[100:110] = np.arange(1.0, 11.0)
    delayed = fractional_delay_fft(values, 3.0 / 100.0, 100.0)
    expected = np.zeros_like(values)
    expected[3:] = values[:-3]
    assert delayed == pytest.approx(expected, abs=2e-14)


class TestCriteria:
    def test_complete_frozen_criteria_pass(self) -> None:
        validate_criteria(criteria_fixture())

    @pytest.mark.parametrize(
        ("path", "value"),
        [
            (("packages", "obspy"), "1.5.1"),
            (("response_grid", "engine_limits", "maximum_magnitude_difference"), 2e-6),
            (("natural_reference", "edge_rule"), "outcome-selected"),
            (("natural_limits", "candidate_samples_per_station"), 29_999),
            (("review_plan", "review_all_predeclared_catalog_contexts"), False),
            (("claim_limits", "warning_capability"), True),
        ],
    )
    def test_weakening_or_mutation_is_rejected(
        self, path: tuple[str, ...], value: object
    ) -> None:
        criteria = criteria_fixture()
        target = criteria
        for field in path[:-1]:
            target = cast(JsonObject, target[field])
        target[path[-1]] = value
        with pytest.raises(StageTwoError):
            validate_criteria(criteria)

    def test_omitting_a_claim_or_event_is_rejected(self) -> None:
        criteria = criteria_fixture()
        cast(JsonObject, criteria["claim_limits"]).pop("warning_time")
        with pytest.raises(StageTwoError, match="claim limits fields changed"):
            validate_criteria(criteria)

        criteria = criteria_fixture()
        cast(
            list[JsonObject],
            cast(JsonObject, criteria["review_plan"])["catalog_contexts"],
        ).pop()
        with pytest.raises(StageTwoError, match="three catalog contexts"):
            validate_criteria(criteria)


class TestStrictIoBoundary:
    def test_duplicate_and_nonfinite_json_are_rejected(self, tmp_path: Path) -> None:
        for name, value in (
            ("duplicate.json", b'{"a":1,"a":2}'),
            ("nan.json", b'{"a":NaN}'),
        ):
            path = tmp_path / name
            path.write_bytes(value)
            with pytest.raises(StageTwoError, match="strict UTF-8 JSON"):
                _read_bound_json(path, hashlib.sha256(value).hexdigest(), name)

    def test_hash_and_lowercase_shape_are_mandatory(self, tmp_path: Path) -> None:
        value = b'{"a":1}'
        path = tmp_path / "input.json"
        path.write_bytes(value)
        assert _read_bound_json(path, hashlib.sha256(value).hexdigest(), "input") == {
            "a": 1
        }
        with pytest.raises(StageTwoError, match="lowercase SHA-256"):
            _read_bound_json(path, "A" * 64, "input")
        with pytest.raises(StageTwoError, match="hash or size"):
            _read_bound_json(path, HASH_A, "input")

    def test_atomic_output_is_no_clobber_and_refuses_git(self, tmp_path: Path) -> None:
        output = tmp_path / "private" / "result.json"
        _atomic_write_new(output, b"first")
        assert output.read_bytes() == b"first"
        with pytest.raises(StageTwoError, match="overwrite"):
            _atomic_write_new(output, b"second")
        assert output.read_bytes() == b"first"

        repository = tmp_path / "repository"
        (repository / ".git").mkdir(parents=True)
        with pytest.raises(StageTwoError, match="outside every Git worktree"):
            _atomic_write_new(repository / "result.json", b"private")

    def test_cli_path_boundary_rejects_relative_arguments(self, tmp_path: Path) -> None:
        absolute = tmp_path / "input.json"
        assert _absolute_argument_path(str(absolute), "input") == absolute.resolve()
        with pytest.raises(StageTwoError, match="must be absolute"):
            _absolute_argument_path("relative/input.json", "input")

    def test_aggregate_sanitizer_rejects_values_paths_and_nonfinite(self) -> None:
        for value in (
            {"values": [1.0]},
            {"diagnostic_path": "hidden"},
            {"message": "C:\\private\\file"},
            {"message": "warning from /private/file"},
            {"metric": math.inf},
        ):
            with pytest.raises(StageTwoError):
                _sanitize_result(value)

    def test_result_budget_is_stable_and_combined(self) -> None:
        first: JsonObject = {"schema_version": "test/1", "metric": 1.0}
        second = copy.deepcopy(first)
        first_bytes = _encode_result_with_budget(first, 100, 200)
        second_bytes = _encode_result_with_budget(second, 100, 200)
        assert first_bytes == second_bytes
        budget = cast(JsonObject, first["private_artifact_budget"])
        assert budget["total_stage_two_artifact_bytes"] == (300 + len(first_bytes))
        with pytest.raises(StageTwoError, match="combined Stage-2"):
            _encode_result_with_budget({"schema_version": "test/1"}, 256 * 1_048_576, 0)

    def test_diagnostic_directory_is_atomic_and_no_clobber(
        self, tmp_path: Path
    ) -> None:
        target = tmp_path / "review"
        result = write_review_plots(target, {}, {}, {}, {})
        assert target.is_dir()
        assert result["total_private_plot_bytes"] == 0
        assert not list(tmp_path.glob(".stage-two-review-*"))
        with pytest.raises(StageTwoError, match="new and no-clobber"):
            write_review_plots(target, {}, {}, {}, {})

    def test_diagnostic_plot_covers_stream_and_canonical_values(
        self, tmp_path: Path
    ) -> None:
        start = 1_483_228_800_000_000_000
        timestamps = [start + index * 20_000_000 for index in range(100)]
        stream_ids = ["CI.GSC.--.HNZ", "CI.GSC.--.HNN", "CI.GSC.--.HNE"]
        channel_values = {
            fdsn: {
                timestamp: math.sin(index / (7.0 + stream_index))
                for index, timestamp in enumerate(timestamps)
            }
            for stream_index, fdsn in enumerate(stream_ids)
        }
        canonical = {
            axis: {
                timestamp: math.cos(index / (9.0 + axis_index))
                for index, timestamp in enumerate(timestamps)
            }
            for axis_index, axis in enumerate(("z_up", "north", "east"))
        }
        state = ProductionStation(
            timestamps=timestamps,
            interval_by_timestamp={timestamp: "slice" for timestamp in timestamps},
            channels=channel_values,
            canonical=canonical,
            expected_candidate_samples=len(timestamps),
            reset_windows=[],
            unit="metres_per_second_squared",
            instrument_residual_delay_seconds=0.05,
        )
        reference_streams = {
            fdsn: ReferenceStream(
                values=copy.deepcopy(channel_values[fdsn]),
                direction_zne=(1.0, 0.0, 0.0),
                warnings=[],
            )
            for fdsn in stream_ids
        }
        selections: JsonObject = {
            "GSC": {
                "quiet_noisy": {
                    "lowest_robust_rms": {
                        "interval_id": "slice",
                        "start_unix_nanos": start,
                        "end_exclusive_unix_nanos": start + 2_000_000_000,
                    },
                    "highest_robust_rms": None,
                },
                "all_predeclared_catalog_contexts": [],
                "continuity_resets": [],
            }
        }
        target = tmp_path / "review-values"
        result = write_review_plots(
            target,
            selections,
            {"GSC": state},
            reference_streams,
            {"GSC": copy.deepcopy(canonical)},
        )
        artifacts = cast(
            list[JsonObject],
            cast(JsonObject, result["artifacts_by_station"])["GSC"],
        )
        assert len(artifacts) == 1
        assert artifacts[0]["canonical_matched_samples"] == 100
        assert artifacts[0]["raw_provider_values_in_plot"] is False
        assert (target / "GSC-lowest_robust_rms.png").is_file()


def frame_fixture() -> JsonObject:
    validity = {
        "input_valid_from_sample_index": 0,
        "required_consecutive_valid_input_samples": 1,
        "consecutive_valid_input_samples_before_record": 1,
        "consecutive_valid_input_samples_after_record": 3,
        "valid_from_output_sample_index": 0,
    }
    return {
        "channels": [
            {
                "fdsn": "CI.TEST.--.HNZ",
                "output_grid_phase_nanos": 0,
                "timing_precision_basis": "mini_seed3_nanosecond",
                "timing_quantum_nanos": 1,
                "validity": validity,
                "output_start_utc": FRAME_START_NANOS,
                "output_end_exclusive_utc": FRAME_START_NANOS + 40_000_000,
                "values": [1.0, 2.0],
            }
        ],
        "canonical": {
            "output_start_utc": FRAME_START_NANOS,
            "output_end_exclusive_utc": FRAME_START_NANOS + 40_000_000,
            "validity": {
                "valid_from_output_sample_index": 0,
                "valid_sample_count": 2,
            },
            "z_up": [1.0, 2.0],
            "north": [3.0, 4.0],
            "east": [5.0, 6.0],
        },
    }


class TestProductionFrameBoundary:
    def test_exact_valid_suffix_and_bounds_are_retained(self) -> None:
        channels, canonical = _frame_series(frame_fixture())
        assert len(channels["CI.TEST.--.HNZ"]) == 2
        assert len(canonical["z_up"]) == 2

    def test_frame_rejects_text_timestamp_contract(self) -> None:
        frame = frame_fixture()
        channel = cast(list[JsonObject], frame["channels"])[0]
        channel["output_start_utc"] = "2017-01-01T00:00:00Z"
        with pytest.raises(StageTwoError, match="must be an integer"):
            _frame_series(frame)

    def test_duplicate_channel_and_bad_bounds_are_rejected(self) -> None:
        frame = frame_fixture()
        channels = cast(list[JsonObject], frame["channels"])
        channels.append(copy.deepcopy(channels[0]))
        with pytest.raises(StageTwoError, match="repeats channel"):
            _frame_series(frame)

        frame = frame_fixture()
        cast(list[JsonObject], frame["channels"])[0]["output_end_exclusive_utc"] = (
            FRAME_START_NANOS + 60_000_000
        )
        with pytest.raises(StageTwoError, match="bounds disagree"):
            _frame_series(frame)

    def test_negative_canonical_validity_is_rejected(self) -> None:
        frame = frame_fixture()
        canonical = cast(JsonObject, frame["canonical"])
        validity = cast(JsonObject, canonical["validity"])
        validity["valid_from_output_sample_index"] = -1
        validity["valid_sample_count"] = 3
        with pytest.raises(StageTwoError, match="exact suffix"):
            _frame_series(frame)

    def test_frame_timing_basis_is_exact_and_frame_scoped(self) -> None:
        first = frame_fixture()
        _frame_series(first)
        second = frame_fixture()
        channel = cast(list[JsonObject], second["channels"])[0]
        channel["output_start_utc"] = FRAME_START_NANOS + 10_000_000
        channel["output_end_exclusive_utc"] = FRAME_START_NANOS + 50_000_000
        channel["output_grid_phase_nanos"] = 10_000_000
        _frame_series(second)

        channel["timing_quantum_nanos"] = 1_000
        with pytest.raises(StageTwoError, match="precision and quantum"):
            _frame_series(second)

    def test_exact_reference_selection_follows_production_timestamps(self) -> None:
        start = 1_483_228_800_000_000_000
        values = np.arange(8, dtype=np.float64)
        required = {
            start,
            start + 20_000_000,
            start + 50_000_000,
        }
        assert _select_exact_reference_timestamps(values, start, required) == {
            start: 0.0,
            start + 20_000_000: 2.0,
            start + 50_000_000: 5.0,
        }

    def test_candidate_edge_reproduction_matches_frozen_summary(self) -> None:
        def utc(second_index: int) -> int:
            return FRAME_START_NANOS + second_index * 1_000_000_000

        streams = ["CI.GSC.--.HNZ", "CI.GSC.--.HNN", "CI.GSC.--.HNE"]
        frames: list[JsonObject] = []
        validity: JsonObject = {"valid_from_output_sample_index": 0}
        for window_index in range(240):
            values = [float(window_index + index / 50.0) for index in range(50)]
            frames.append(
                {
                    "group": "CI.GSC.--.HN",
                    "window_index": window_index,
                    "window_start_utc": utc(window_index),
                    "window_end_exclusive_utc": utc(window_index + 1),
                    "eligibility": "eligible",
                    "reset": False,
                    "instrument_residual_delay_nanos": 50_000_000,
                    "channels": [
                        {
                            "fdsn": fdsn,
                            "output_grid_phase_nanos": 0,
                            "timing_precision_basis": "mini_seed3_nanosecond",
                            "timing_quantum_nanos": 1,
                            "validity": validity,
                            "output_start_utc": utc(window_index),
                            "output_end_exclusive_utc": utc(window_index + 1),
                            "values": values,
                        }
                        for fdsn in streams
                    ],
                    "canonical": {
                        "unit": "metres_per_second_squared",
                        "output_start_utc": utc(window_index),
                        "output_end_exclusive_utc": utc(window_index + 1),
                        "validity": {
                            "valid_from_output_sample_index": 0,
                            "valid_sample_count": 50,
                        },
                        "z_up": values,
                        "north": values,
                        "east": values,
                    },
                }
            )
        expected_candidates = 4_800
        production: JsonObject = {
            "intervals": [
                {
                    "interval_id": "synthetic",
                    "frames": frames,
                    "stage_one_summary": {
                        "start_utc": utc(0),
                        "end_exclusive_utc": utc(240),
                        "stations": {
                            "CI.GSC.--.HN": {
                                "frames": 240,
                                "candidate_samples": {
                                    "remaining_candidate_valid_samples": (
                                        expected_candidates
                                    )
                                },
                            }
                        },
                    },
                }
            ]
        }
        configuration: JsonObject = {
            "stations": [
                {
                    "station_id": "GSC",
                    "group": "CI.GSC.--.HN",
                    "streams": [{"fdsn": fdsn} for fdsn in streams],
                }
            ]
        }
        station = production_station_data(production, configuration)["GSC"]
        assert len(station.timestamps) == expected_candidates
        assert station.timestamps[0] == 72_000_000_000 + 1_483_228_800_000_000_000
        assert station.unit == "metres_per_second_squared"
        assert station.instrument_residual_delay_seconds == pytest.approx(0.05)

        changed = copy.deepcopy(production)
        interval = cast(list[JsonObject], changed["intervals"])[0]
        stage_one = cast(JsonObject, interval["stage_one_summary"])
        summaries = cast(JsonObject, stage_one["stations"])
        station_summary = cast(JsonObject, summaries["CI.GSC.--.HN"])
        candidate_summary = cast(JsonObject, station_summary["candidate_samples"])
        candidate_summary["remaining_candidate_valid_samples"] = expected_candidates - 1
        with pytest.raises(StageTwoError, match="reproduced candidate count"):
            production_station_data(changed, configuration)

        outside = copy.deepcopy(production)
        interval = cast(list[JsonObject], outside["intervals"])[0]
        outside_frames = cast(list[JsonObject], interval["frames"])
        outside_frames[0]["window_start_utc"] = utc(-1)
        with pytest.raises(StageTwoError, match="not fully inside"):
            production_station_data(outside, configuration)

        omitted = copy.deepcopy(production)
        interval = cast(list[JsonObject], omitted["intervals"])[0]
        omitted_frames = cast(list[JsonObject], interval["frames"])
        omitted_frames.pop()
        with pytest.raises(StageTwoError, match="production frame count"):
            production_station_data(omitted, configuration)


class _UnitResponse:
    def get_evalresp_response_for_frequencies(
        self, frequencies: np.ndarray[tuple[int], np.dtype[np.float64]], *, output: str
    ) -> np.ndarray[tuple[int], np.dtype[np.complex128]]:
        assert output == "ACC"
        return np.ones(frequencies.shape, dtype=np.complex128)


class _UnitInventory:
    def get_response(self, seed_id: str, at: object) -> _UnitResponse:
        assert seed_id == "CI.TEST..HNZ"
        assert at is not None
        return _UnitResponse()


class _DirectionChannel:
    azimuth = 0.0
    dip = -90.0


class _DirectionInventory:
    def __init__(self) -> None:
        self.selected_time_ns: int | None = None

    def select(
        self,
        *,
        network: str,
        station: str,
        location: str,
        channel: str,
        time: UTCDateTime,
    ) -> list[list[list[_DirectionChannel]]]:
        assert (network, station, location, channel) == ("CI", "TEST", "", "HNZ")
        self.selected_time_ns = int(time.ns)
        return [[[_DirectionChannel()]]]


def test_direction_lookup_uses_exact_unix_nanoseconds() -> None:
    inventory = _DirectionInventory()
    direction = _direction_row(
        cast(object, inventory), "CI.TEST.--.HNZ", FRAME_START_NANOS
    )
    assert inventory.selected_time_ns == FRAME_START_NANOS
    assert direction == pytest.approx((1.0, 0.0, 0.0), abs=1.0e-15)


def response_fixture() -> JsonObject:
    frequencies = np.linspace(0.5, 20.0, FINE_POINTS)
    high = signal.butter(4, 0.5, btype="highpass", fs=100.0, output="sos")
    low = signal.butter(4, 20.0, btype="lowpass", fs=100.0, output="sos")
    sections = [
        {
            name: float(value)
            for name, value in zip(
                ("b0", "b1", "b2", "a0", "a1", "a2"), row, strict=True
            )
        }
        for row in np.vstack((high, low))
    ]
    return {
        "response_frequency_hz": frequencies.tolist(),
        "instrument_response_grids": [
            {
                "fdsn": "CI.TEST.--.HNZ",
                "magnitude": np.ones(FINE_POINTS).tolist(),
                "phase_radians": np.angle(
                    np.exp(-2j * np.pi * frequencies * 0.07)
                ).tolist(),
            }
        ],
        "stream_designs": [
            {
                "fdsn": "CI.TEST.--.HNZ",
                "resampling_config": {
                    "target_sample_rate_hz": 50,
                    "max_decimation_factor": 64,
                    "max_tracked_streams": 32,
                    "max_input_samples_per_record": 4_096,
                    "max_output_samples_per_record": 4_096,
                },
                "resampling_design": {
                    "schema_version": "eew.causal-resampling.design/2",
                    "input_sample_rate_hz": 100.0,
                    "input_integer_rate_hz": 100,
                    "target_sample_rate_hz": 50,
                    "decimation_factor": 2,
                    "input_period_nanos": 10_000_000,
                    "target_period_nanos": 20_000_000,
                    "anti_alias_filter_applied": True,
                    "filter_kind": "odd_length_linear_phase_low_pass_fir",
                    "filter_window": "hamming_symmetric",
                    "filter_tap_count": 65,
                    "fir_taps_sha256": "e" * 64,
                    "cutoff_hz": 20.0,
                    "cutoff_fraction_of_target_nyquist": 0.8,
                    "dc_gain": 1.0,
                    "linear_phase": True,
                    "stable": True,
                    "causal": True,
                    "lookahead_samples": 0,
                    "signal_group_delay_input_samples": 32,
                    "signal_group_delay_target_samples": 16,
                    "signal_group_delay_nanos": 320_000_000,
                    "required_consecutive_valid_input_samples": 65,
                    "output_grid_anchor": (
                        "selected_component_window_timing_basis_phase"
                    ),
                    "output_timestamp_semantics": (
                        "selected_component_window_phase_at_causal_computation_with_"
                        "reported_signal_group_delay"
                    ),
                    "decimation_phase_semantics": (
                        "semantic_window_sample_zero_then_exact_integer_factor"
                    ),
                },
                "response_correction_basis": {
                    "design": {
                        "sample_rate_hz": 100.0,
                        "high_pass_hz": 0.5,
                        "low_pass_hz": 20.0,
                        "sensitivity_frequency_hz": 1.0,
                        "stable": True,
                        "lookahead_samples": 0,
                        "constant_group_delay_samples": None,
                        "sensitivity_anchor": (
                            "complete_response_magnitude_at_instrument_"
                            "sensitivity_frequency"
                        ),
                        "direct_form": "sos_direct_form_ii_transposed+causal_fir",
                        "known_residual_delay_seconds": 0.0,
                        "implementation": {
                            "implementation": "bounded_full",
                            "design": {
                                "identity": (
                                    "eew-core/bounded-rational-fir-full-response-"
                                    "correction/1"
                                ),
                                "reference_identity": (
                                    "scipy.signal.butter+bilinear_zpk+zpk2sos+"
                                    "sosfilt+lfilter/1.18.0"
                                ),
                                "target_high_pass_order": 4,
                                "target_low_pass_order": 4,
                                "target_delay_samples": 7,
                                "declared_correction_seconds": 0.07,
                                "known_residual_delay_seconds": 0.0,
                                "sos_sections": sections,
                                "residual_fir_taps": [1.0],
                            },
                        },
                    }
                },
            }
        ],
    }


def test_response_grid_identity_and_threshold_failure() -> None:
    production = response_fixture()
    design = cast(list[JsonObject], production["stream_designs"])[0]
    _validate_stream_design(design)
    result = evaluate_response_grid(
        production,
        cast(object, _UnitInventory()),
        "CI.TEST.--.HNZ",
        "2017-01-01T00:00:00Z",
        "ACC",
    )
    assert result["verdict"] == "pass"
    assert cast(JsonObject, result["engine"])["verdict"] == "pass"
    assert cast(JsonObject, result["corrected_transfer"])["verdict"] == "pass"

    grid = cast(list[JsonObject], production["instrument_response_grids"])[0]
    cast(list[float], grid["magnitude"])[FINE_POINTS // 2] = 1.01
    failed = evaluate_response_grid(
        production,
        cast(object, _UnitInventory()),
        "CI.TEST.--.HNZ",
        "2017-01-01T00:00:00Z",
        "ACC",
    )
    assert cast(JsonObject, failed["engine"])["verdict"] == "fail"
    assert failed["verdict"] == "fail"

    changed_design = copy.deepcopy(design)
    cast(JsonObject, changed_design["resampling_design"])["filter_tap_count"] = 63
    with pytest.raises(StageTwoError, match="filter_tap_count"):
        _validate_stream_design(changed_design)


def test_stream_design_rejects_rust_tuple_hash_shape() -> None:
    design = cast(list[JsonObject], response_fixture()["stream_designs"])[0]
    resampling = cast(JsonObject, design["resampling_design"])
    resampling["fir_taps_sha256"] = list(range(32))
    with pytest.raises(StageTwoError, match="nonempty string"):
        _validate_stream_design(design)


def lineage_fixture() -> tuple[JsonObject, JsonObject, JsonObject]:
    streams = [
        "CI.GSC.--.HNZ",
        "CI.GSC.--.HNN",
        "CI.GSC.--.HNE",
        "CI.PASC.00.HHZ",
        "CI.PASC.00.HHN",
        "CI.PASC.00.HHE",
    ]
    interval_ids = ["quiet-a", "quiet-b", "event-a", "event-b", "event-c"]
    run_orders = {
        "GSC_isolated": ["GSC"],
        "PASC_isolated": ["PASC"],
        "GSC_then_PASC": ["GSC", "PASC"],
        "PASC_then_GSC": ["PASC", "GSC"],
    }
    configuration: JsonObject = {
        "schema_version": CONFIGURATION_SCHEMA,
        "runner_identity": "eew-core/event-rich-coverage-watermark-gate-a-replay/1",
        "result_schema": "eew.gate-a-event-rich-stage-1/1",
        "evidence_class": EVIDENCE_CLASS,
        "corpus": {
            "acquisition_receipt_schema": "receipt/1",
            "acquisition_receipt_sha256": HASH_A,
            "manifest_sha256": HASH_B,
            "plan_id": "plan",
        },
        "native_sample_rate_hz": 100,
        "target_sample_rate_hz": 50,
        "candidate_valid_sample_floor_per_station": 30_000,
        "frozen_edge_rule": EDGE_RULE,
        "maximum_result_bytes": 16 * 1_048_576,
        "stations": [
            {
                "station_id": "GSC",
                "streams": [{"fdsn": value} for value in streams[:3]],
            },
            {
                "station_id": "PASC",
                "streams": [{"fdsn": value} for value in streams[3:]],
            },
        ],
        "intervals": [{"interval_id": value} for value in interval_ids],
        "required_runs": [
            {"run_id": run_id, "station_order": order}
            for run_id, order in run_orders.items()
        ],
        "claim_limits": {"warning_capability": False},
    }
    equalities = {
        station: {
            "isolated_and_first_combined_station_summary_equal": True,
            "isolated_and_second_combined_station_summary_equal": True,
            "isolated_and_first_combined_replay_group_equal": True,
            "isolated_and_second_combined_replay_group_equal": True,
            "isolated_and_first_combined_scientific_output_equal": True,
            "isolated_and_second_combined_scientific_output_equal": True,
            "candidate_floor_met": True,
            "all_required_equalities_pass": True,
        }
        for station in ("GSC", "PASC")
    }
    evaluation: JsonObject = {
        "schema_version": STAGE_ONE_EVALUATION_SCHEMA,
        "evaluator_identity": STAGE_ONE_EVALUATOR_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "configuration_sha256": HASH_C,
        "input_result_sha256_by_run": {run_id: HASH_D for run_id in run_orders},
        "required_runs_present": True,
        "combined_station_order_schedule_equal": True,
        "combined_station_order_decision_equal": True,
        "station_equalities": equalities,
        "all_registered_stage_one_invariants_pass": True,
        "both_exact_stations_meet_floor": True,
        "stage_two_authorized": True,
        "scientific_gate_c1": (
            "unchanged_insufficient_evidence_until_registered_stage_2"
        ),
        "warning_capability": False,
        "deterministic_summary_sha256": HASH_B,
    }
    production_claims = {
        "derived_production_values_retained": True,
        "raw_provider_values_retained": False,
        "public_redistribution_authorized": False,
        "detector_threshold_tuning": False,
        "detector_or_picker_selection": False,
        "protected_comparison": False,
        "captured_or_modeled_latency": False,
        "warning_time": False,
        "warning_capability": False,
        "operational_qualification": False,
    }
    production: JsonObject = {
        "schema_version": PRODUCTION_SCHEMA,
        "exporter_identity": PRODUCTION_EXPORTER_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "configuration_schema": CONFIGURATION_SCHEMA,
        "configuration_sha256": HASH_C,
        "stage_one_evaluation_schema": STAGE_ONE_EVALUATION_SCHEMA,
        "stage_one_evaluator_identity": STAGE_ONE_EVALUATOR_IDENTITY,
        "stage_one_evaluation_sha256": HASH_D,
        "stage_one_evaluation_deterministic_summary_sha256": HASH_B,
        "stage_two_authorized": True,
        "run_id": "GSC_then_PASC",
        "run_station_order": ["GSC", "PASC"],
        "corpus": {
            "acquisition_receipt_schema": "receipt/1",
            "acquisition_receipt_sha256": HASH_A,
            "manifest_sha256": HASH_B,
            "plan_id": "plan",
            "object_payloads_retained": True,
            "payloads_public_redistribution_authorized": False,
        },
        "native_sample_rate_hz": 100,
        "target_sample_rate_hz": 50,
        "frozen_edge_rule": EDGE_RULE,
        "stream_designs": [{"fdsn": value} for value in streams],
        "instrument_response_grids": [{"fdsn": value} for value in streams],
        "intervals": [{"interval_id": value} for value in interval_ids],
        "claim_limits": production_claims,
    }
    receipt = {
        "schema_version": "receipt/1",
        "plan_id": "plan",
        "manifest_sha256": HASH_B,
    }
    return production, configuration, {"evaluation": evaluation, "receipt": receipt}


def test_lineage_accepts_exact_contract_and_rejects_mutation() -> None:
    production, configuration, peers = lineage_fixture()
    evaluation = cast(JsonObject, peers["evaluation"])
    receipt = cast(JsonObject, peers["receipt"])
    _validate_lineage(
        production, configuration, HASH_C, receipt, HASH_A, evaluation, HASH_D
    )

    mutated = copy.deepcopy(production)
    cast(JsonObject, mutated["claim_limits"])["warning_capability"] = True
    with pytest.raises(StageTwoError, match="claim boundary"):
        _validate_lineage(
            mutated, configuration, HASH_C, receipt, HASH_A, evaluation, HASH_D
        )

    changed_evaluation = copy.deepcopy(evaluation)
    cast(JsonObject, changed_evaluation["station_equalities"])["GSC"][
        "candidate_floor_met"
    ] = False
    with pytest.raises(StageTwoError, match="equality is incomplete"):
        _validate_lineage(
            production,
            configuration,
            HASH_C,
            receipt,
            HASH_A,
            changed_evaluation,
            HASH_D,
        )


def test_review_selection_keeps_all_events_and_first_recovery() -> None:
    criteria = criteria_fixture()
    period = 20_000_000
    interval_starts = {
        "quiet-a": 0,
        "quiet-b": 120_000_000_000,
        "event-a": 240_000_000_000,
        "event-b": 360_000_000_000,
        "event-c": 480_000_000_000,
    }
    timestamps: list[int] = []
    interval_by_timestamp: dict[int, str] = {}
    for interval_id in ("quiet-a", "quiet-b"):
        start = interval_starts[interval_id]
        for index in range(3_000):
            timestamp = start + index * period
            timestamps.append(timestamp)
            interval_by_timestamp[timestamp] = interval_id
    canonical = {
        axis: {
            timestamp: float(index + 1) for index, timestamp in enumerate(timestamps)
        }
        for axis in ("z_up", "north", "east")
    }
    recovery = interval_starts["quiet-b"]
    station = ProductionStation(
        timestamps=timestamps,
        interval_by_timestamp=interval_by_timestamp,
        channels={},
        canonical=canonical,
        expected_candidate_samples=len(timestamps),
        reset_windows=[
            {
                "interval_id": "quiet-b",
                "window_index": 0,
                "window_start_utc": 120_000_000_000,
            }
        ],
    )
    configuration: JsonObject = {
        "intervals": [
            {
                "interval_id": interval_id,
                "start_unix_nanos": start,
                "end_exclusive_unix_nanos": start + 60_000_000_000,
            }
            for interval_id, start in interval_starts.items()
        ]
    }
    selection = cast(
        JsonObject,
        select_review_slices(criteria, configuration, {"GSC": station})["GSC"],
    )
    assert len(cast(list[object], selection["primary_catalog_contexts"])) == 2
    assert len(cast(list[object], selection["all_predeclared_catalog_contexts"])) == 3
    reset = cast(list[JsonObject], selection["continuity_resets"])[0]
    assert reset["first_recovery_unix_nanos"] == recovery
    assert reset["recovery_status"] == "observed"
