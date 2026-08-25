"""Frozen offline EXP-0008 Gate-A Stage-2 comparison.

The Rust exporter owns production values.  This module is an offline-only,
network-free ObsPy/SciPy reference and never enters the production path.  Every
input is hash-bound, every private artifact stays outside Git, and the public
result contains aggregate metrics and hashes rather than sample arrays.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import shutil
import sys
import tempfile
import warnings
from dataclasses import asdict, dataclass
from pathlib import Path, PurePosixPath, PureWindowsPath
from typing import Any, Final, cast

import numpy as np
import numpy.typing as npt
import obspy  # type: ignore[import-untyped]
import scipy  # type: ignore[import-untyped]
from obspy import UTCDateTime, read, read_inventory
from obspy.core.inventory import Inventory  # type: ignore[import-untyped]
from scipy import fft, signal

JsonObject = dict[str, Any]
FloatArray = npt.NDArray[np.float64]
IntArray = npt.NDArray[np.int64]

RESULT_SCHEMA: Final = "eew.gate-a-event-rich-stage-2-evaluation/7"
EVALUATOR_IDENTITY: Final = "eew-reference/exp0008-gate-a-stage-2/7"
PRODUCTION_SCHEMA: Final = "eew.gate-a-event-rich-stage-2-production/7"
PRODUCTION_EXPORTER_IDENTITY: Final = (
    "eew-core/event-rich-gate-a-stage-2-production-export/7"
)
CONFIGURATION_SCHEMA: Final = "eew.gate-a-event-rich-run-configuration/1"
CRITERIA_SCHEMA: Final = "eew.gate-a-stage-2-comparison-configuration/1"
STAGE_ONE_EVALUATION_SCHEMA: Final = "eew.gate-a-event-rich-stage-1-evaluation/1"
STAGE_ONE_EVALUATOR_IDENTITY: Final = (
    "eew-core/event-rich-coverage-watermark-gate-a-evaluator/1"
)
EVIDENCE_CLASS: Final = "historical_scientific_replay_without_latency_claim"
EDGE_RULE: Final = (
    "ceil(0.05 * uninterrupted segment duration) + 60 seconds from both ends"
)
MAX_INPUT_BYTES: Final = 256 * 1_048_576
MAX_OUTPUT_BYTES: Final = 256 * 1_048_576
MAX_UTC_NANOS: Final = 4_102_444_800_000_000_000
FINE_POINTS: Final = 16_385
COARSE_POINTS: Final = 4_097
FREQUENCY_LOW_HZ: Final = 0.5
FREQUENCY_HIGH_HZ: Final = 20.0
REFERENCE_RMS_FLOOR: Final = 1.0e-20
NATURAL_SAMPLE_FLOOR: Final = 30_000
NATURAL_NRMSE_MAX: Final = 0.02
NATURAL_RMS_RATIO: Final = (0.98, 1.02)
NATURAL_PEAK_RATIO: Final = (0.95, 1.05)
NATURAL_CORRELATION_MIN: Final = 0.995
ENGINE_MAX_MAGNITUDE_DIFFERENCE: Final = 1.0e-6
ENGINE_RMS_MAGNITUDE_DIFFERENCE: Final = 1.0e-7
ENGINE_MEAN_DELAY_DIFFERENCE_SECONDS: Final = 5.0e-6
ENGINE_DELAY_SPREAD_SECONDS: Final = 5.0e-6
TRANSFER_MAX_MAGNITUDE_ERROR: Final = 0.01
TRANSFER_RMS_MAGNITUDE_ERROR: Final = 0.005
TRANSFER_MEAN_DELAY_ERROR_SECONDS: Final = 0.0005
TRANSFER_DELAY_SPREAD_SECONDS: Final = 0.00025


class StageTwoError(RuntimeError):
    """Typed fail-closed boundary for the offline comparison."""


@dataclass(frozen=True)
class NaturalMetric:
    """One exact-timestamp natural-record comparison."""

    compared_samples: int
    reference_rms: float
    production_rms: float
    normalized_rmse: float | None
    rms_ratio: float | None
    reference_absolute_peak: float
    production_absolute_peak: float
    absolute_peak_ratio: float | None
    zero_lag_pearson: float | None
    normalized_cross_correlation_by_lag: dict[str, float]
    best_lag: int | None
    verdict: str
    failures: list[str]


@dataclass(frozen=True)
class GridMetric:
    """Fine-grid response metric and its nested coarse-grid sensitivity."""

    maximum_magnitude_error: float
    rms_magnitude_error: float
    absolute_mean_delay_error_seconds: float
    delay_error_spread_seconds: float


def _object(value: Any, label: str) -> JsonObject:
    if not isinstance(value, dict) or not all(isinstance(key, str) for key in value):
        raise StageTwoError(f"{label} must be an object")
    return cast(JsonObject, value)


def _array(value: Any, label: str) -> list[Any]:
    if not isinstance(value, list):
        raise StageTwoError(f"{label} must be an array")
    return value


def _string(value: Any, label: str) -> str:
    if not isinstance(value, str) or not value:
        raise StageTwoError(f"{label} must be a nonempty string")
    return value


def _integer(value: Any, label: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool):
        raise StageTwoError(f"{label} must be an integer")
    return value


def _number(value: Any, label: str) -> float:
    if not isinstance(value, (int, float)) or isinstance(value, bool):
        raise StageTwoError(f"{label} must be numeric")
    result = float(value)
    if not math.isfinite(result):
        raise StageTwoError(f"{label} must be finite")
    return result


def _boolean(value: Any, label: str) -> bool:
    if not isinstance(value, bool):
        raise StageTwoError(f"{label} must be boolean")
    return value


def _sha256_bytes(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def _sha256(value: Any, label: str) -> str:
    text = _string(value, label)
    if len(text) != 64 or any(
        character not in "0123456789abcdef" for character in text
    ):
        raise StageTwoError(f"{label} must be a lowercase SHA-256")
    return text


def _read_bound_file(path: Path, expected_sha256: str, label: str) -> bytes:
    _sha256(expected_sha256, f"{label} expected hash")
    if not path.is_absolute() or not path.is_file():
        raise StageTwoError(f"{label} must be an existing absolute file")
    size = path.stat().st_size
    if size <= 0 or size > MAX_INPUT_BYTES:
        raise StageTwoError(f"{label} size is outside the bounded domain")
    value = path.read_bytes()
    if len(value) != size or _sha256_bytes(value) != expected_sha256:
        raise StageTwoError(f"{label} hash or size disagrees with its binding")
    return value


def _read_bound_json(path: Path, expected_sha256: str, label: str) -> JsonObject:
    def reject_constant(value: str) -> None:
        raise ValueError(f"non-finite JSON constant {value}")

    def unique_object(pairs: list[tuple[str, Any]]) -> JsonObject:
        result: JsonObject = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"duplicate JSON field {key}")
            result[key] = value
        return result

    try:
        text = _read_bound_file(path, expected_sha256, label).decode("utf-8")
        value = json.loads(
            text,
            object_pairs_hook=unique_object,
            parse_constant=reject_constant,
        )
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as error:
        raise StageTwoError(f"{label} is not strict UTF-8 JSON") from error
    return _object(value, label)


def _inside_git_worktree(path: Path) -> bool:
    current = path.resolve()
    if current.is_file() or not current.exists():
        current = current.parent
    return any((parent / ".git").exists() for parent in (current, *current.parents))


def _require_private_path(path: Path, label: str, *, existing: bool) -> None:
    if not path.is_absolute():
        raise StageTwoError(f"{label} must be absolute")
    check = path if existing else path.parent
    if existing and not check.exists():
        raise StageTwoError(f"{label} does not exist")
    if _inside_git_worktree(check):
        raise StageTwoError(f"{label} must remain outside every Git worktree")


def _absolute_argument_path(value: str, label: str) -> Path:
    path = Path(value)
    if not path.is_absolute():
        raise StageTwoError(f"{label} must be absolute")
    return path.resolve()


def _atomic_write_new(path: Path, value: bytes) -> None:
    _require_private_path(path, "Stage-2 output", existing=False)
    if path.exists():
        raise StageTwoError("refusing to overwrite an existing Stage-2 output")
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary_name = tempfile.mkstemp(prefix=".stage-two-", dir=path.parent)
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(value)
            stream.flush()
            os.fsync(stream.fileno())
        try:
            os.link(temporary, path)
        except FileExistsError as error:
            raise StageTwoError(
                "refusing to overwrite an existing Stage-2 output"
            ) from error
        temporary.unlink()
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise


def _utc_nanos(value: Any, label: str) -> int:
    nanos = _integer(value, label)
    if not 0 <= nanos <= MAX_UTC_NANOS:
        raise StageTwoError(f"{label} is outside the supported UTC range")
    return nanos


def _utc_text_nanos(value: Any, label: str) -> int:
    text = _string(value, label)
    try:
        return int(UTCDateTime(text).ns)
    except (TypeError, ValueError) as error:
        raise StageTwoError(f"{label} is not an exact UTC instant") from error


def fractional_delay_fft(
    values: FloatArray, delay_seconds: float, rate_hz: float
) -> FloatArray:
    """Apply the frozen zero-padded Fourier fractional delay.

    The registered edge guard removes both ends, including all zero-padding and
    FFT-periodic boundary influence.  No delay is fitted from the comparison.
    """
    if values.ndim != 1 or values.size == 0 or not np.isfinite(values).all():
        raise StageTwoError("fractional-delay input must be finite and one-dimensional")
    if not math.isfinite(delay_seconds) or not math.isfinite(rate_hz) or rate_hz <= 0:
        raise StageTwoError("fractional-delay parameters are invalid")
    transformed_size = int(fft.next_fast_len(values.size * 2))
    frequencies = np.fft.rfftfreq(transformed_size, d=1.0 / rate_hz)
    spectrum = np.fft.rfft(values, transformed_size)
    phase = np.exp(-2j * np.pi * frequencies * delay_seconds)
    delayed = np.fft.irfft(spectrum * phase, transformed_size)[: values.size]
    return np.asarray(delayed, dtype=np.float64)


def _trapezoidal_rms(values: FloatArray, frequencies: FloatArray) -> float:
    if values.size != frequencies.size or values.size < 2:
        raise StageTwoError("response RMS grid is incomplete")
    width = float(frequencies[-1] - frequencies[0])
    if width <= 0:
        raise StageTwoError("response RMS frequency span is not positive")
    return float(np.sqrt(np.trapezoid(values * values, frequencies) / width))


def _group_delay(
    response: npt.NDArray[np.complex128], frequencies: FloatArray
) -> FloatArray:
    phase = np.unwrap(np.angle(response))
    return np.asarray(-np.gradient(phase, 2.0 * np.pi * frequencies), dtype=np.float64)


def _grid_metric(
    response: npt.NDArray[np.complex128], frequencies: FloatArray
) -> GridMetric:
    magnitude_error = np.abs(np.abs(response) - 1.0)
    delay = _group_delay(response, frequencies)
    width = float(frequencies[-1] - frequencies[0])
    mean_delay = float(np.trapezoid(delay, frequencies) / width)
    return GridMetric(
        maximum_magnitude_error=float(np.max(magnitude_error)),
        rms_magnitude_error=_trapezoidal_rms(magnitude_error, frequencies),
        absolute_mean_delay_error_seconds=abs(mean_delay),
        delay_error_spread_seconds=float(np.max(delay) - np.min(delay)),
    )


def _difference_grid_metric(
    first: npt.NDArray[np.complex128],
    second: npt.NDArray[np.complex128],
    frequencies: FloatArray,
) -> GridMetric:
    magnitude_difference = np.abs(np.abs(first) - np.abs(second))
    delay_difference = _group_delay(first, frequencies) - _group_delay(
        second, frequencies
    )
    width = float(frequencies[-1] - frequencies[0])
    mean_delay = float(np.trapezoid(delay_difference, frequencies) / width)
    return GridMetric(
        maximum_magnitude_error=float(np.max(magnitude_difference)),
        rms_magnitude_error=_trapezoidal_rms(magnitude_difference, frequencies),
        absolute_mean_delay_error_seconds=abs(mean_delay),
        delay_error_spread_seconds=float(
            np.max(delay_difference) - np.min(delay_difference)
        ),
    )


def _natural_array_metric(
    production: FloatArray, reference: FloatArray
) -> NaturalMetric:
    if (
        production.ndim != 2
        or reference.ndim != 2
        or production.shape != reference.shape
        or production.shape[0] == 0
        or production.shape[1] == 0
        or not np.isfinite(production).all()
        or not np.isfinite(reference).all()
    ):
        raise StageTwoError(
            "natural comparison arrays must be aligned, nonempty, and finite"
        )
    count = int(production.shape[0])
    reference_rms = float(np.sqrt(np.mean(reference * reference)))
    production_rms = float(np.sqrt(np.mean(production * production)))
    reference_peak = float(np.max(np.linalg.norm(reference, axis=1)))
    production_peak = float(np.max(np.linalg.norm(production, axis=1)))
    failures: list[str] = []
    if count < NATURAL_SAMPLE_FLOOR:
        failures.append("candidate_sample_floor")
    if reference_rms <= REFERENCE_RMS_FLOOR:
        return NaturalMetric(
            compared_samples=count,
            reference_rms=reference_rms,
            production_rms=production_rms,
            normalized_rmse=None,
            rms_ratio=None,
            reference_absolute_peak=reference_peak,
            production_absolute_peak=production_peak,
            absolute_peak_ratio=None,
            zero_lag_pearson=None,
            normalized_cross_correlation_by_lag={},
            best_lag=None,
            verdict="insufficient_evidence",
            failures=[*failures, "reference_rms_floor"],
        )
    normalized_rmse = float(
        np.sqrt(np.mean((production - reference) ** 2)) / reference_rms
    )
    rms_ratio = production_rms / reference_rms
    peak_ratio = production_peak / reference_peak if reference_peak > 0 else math.inf
    centered_production = production - np.mean(production, axis=0, keepdims=True)
    centered_reference = reference - np.mean(reference, axis=0, keepdims=True)

    def correlation(left: FloatArray, right: FloatArray) -> float | None:
        denominator = float(np.linalg.norm(left) * np.linalg.norm(right))
        if denominator <= 0:
            return None
        return float(np.vdot(left.reshape(-1), right.reshape(-1)).real / denominator)

    zero_lag = correlation(centered_production, centered_reference)
    correlations: dict[str, float] = {}
    for lag in range(-2, 3):
        if lag < 0:
            left = centered_production[-lag:]
            right = centered_reference[:lag]
        elif lag > 0:
            left = centered_production[:-lag]
            right = centered_reference[lag:]
        else:
            left = centered_production
            right = centered_reference
        observed = correlation(left, right)
        if observed is None or zero_lag is None:
            return NaturalMetric(
                compared_samples=count,
                reference_rms=reference_rms,
                production_rms=production_rms,
                normalized_rmse=normalized_rmse,
                rms_ratio=rms_ratio,
                reference_absolute_peak=reference_peak,
                production_absolute_peak=production_peak,
                absolute_peak_ratio=peak_ratio,
                zero_lag_pearson=zero_lag,
                normalized_cross_correlation_by_lag={},
                best_lag=None,
                verdict="insufficient_evidence",
                failures=[*failures, "correlation_variance_floor"],
            )
        correlations[str(lag)] = observed
    best_lag = max(
        range(-2, 3), key=lambda lag: (correlations[str(lag)], -abs(lag), -lag)
    )
    assert zero_lag is not None
    if normalized_rmse > NATURAL_NRMSE_MAX:
        failures.append("normalized_rmse")
    if not NATURAL_RMS_RATIO[0] <= rms_ratio <= NATURAL_RMS_RATIO[1]:
        failures.append("rms_ratio")
    if not NATURAL_PEAK_RATIO[0] <= peak_ratio <= NATURAL_PEAK_RATIO[1]:
        failures.append("absolute_peak_ratio")
    if zero_lag < NATURAL_CORRELATION_MIN:
        failures.append("zero_lag_pearson")
    if best_lag != 0:
        failures.append("best_cross_correlation_lag")
    return NaturalMetric(
        compared_samples=count,
        reference_rms=reference_rms,
        production_rms=production_rms,
        normalized_rmse=normalized_rmse,
        rms_ratio=rms_ratio,
        reference_absolute_peak=reference_peak,
        production_absolute_peak=production_peak,
        absolute_peak_ratio=peak_ratio,
        zero_lag_pearson=zero_lag,
        normalized_cross_correlation_by_lag=correlations,
        best_lag=best_lag,
        verdict=(
            "insufficient_evidence"
            if "candidate_sample_floor" in failures
            else "pass"
            if not failures
            else "fail"
        ),
        failures=failures,
    )


def natural_metric(production: FloatArray, reference: FloatArray) -> NaturalMetric:
    """Evaluate one exact-timestamp scalar natural-record comparison."""
    if production.ndim != 1 or reference.ndim != 1:
        raise StageTwoError("scalar natural comparison arrays must be one-dimensional")
    return _natural_array_metric(production[:, np.newaxis], reference[:, np.newaxis])


def natural_vector_metric(
    production: FloatArray, reference: FloatArray
) -> NaturalMetric:
    """Evaluate a canonical ZNE vector with lags applied along time."""
    if (
        production.ndim != 2
        or reference.ndim != 2
        or production.shape[1:] != (3,)
        or reference.shape[1:] != (3,)
    ):
        raise StageTwoError("canonical natural comparison arrays must be N-by-3")
    return _natural_array_metric(production, reference)


def _exact_number(value: Any, expected: float, label: str) -> None:
    observed = _number(value, label)
    if observed != expected:
        raise StageTwoError(f"{label} changed from its frozen value")


def _require_exact_fields(value: JsonObject, expected: set[str], label: str) -> None:
    observed = set(value)
    if observed != expected:
        raise StageTwoError(
            f"{label} fields changed: missing={sorted(expected - observed)}, "
            f"unexpected={sorted(observed - expected)}"
        )


def validate_criteria(criteria: JsonObject) -> None:
    """Reject any post-authorization weakening of the frozen convention."""
    if _string(criteria.get("schema_version"), "criteria schema") != CRITERIA_SCHEMA:
        raise StageTwoError("Stage-2 criteria schema is unsupported")
    if _string(criteria.get("experiment_id"), "criteria experiment") != "EXP-0008":
        raise StageTwoError("Stage-2 criteria bind the wrong experiment")
    packages = _object(criteria.get("packages"), "criteria packages")
    expected_packages = {
        "python": "3.14",
        "numpy": "2.5.2",
        "scipy": "1.18.0",
        "obspy": "1.5.0",
    }
    _require_exact_fields(packages, set(expected_packages), "criteria package")
    for name, expected in expected_packages.items():
        if _string(packages.get(name), f"criteria package {name}") != expected:
            raise StageTwoError(f"criteria package {name} changed")
    response = _object(criteria.get("response_grid"), "response-grid criteria")
    _require_exact_fields(
        response,
        {
            "fine_points",
            "coarse_points",
            "low_hz",
            "high_hz",
            "endpoint_inclusive",
            "normalization_frequency_hz",
            "normalization_identity",
            "evalresp_delay_convention",
            "production_phase_reconciliation",
            "rms_identity",
            "resolution_guard_identity",
            "engine_limits",
            "corrected_transfer_limits",
        },
        "response-grid criteria",
    )
    if _integer(response.get("fine_points"), "fine response points") != FINE_POINTS:
        raise StageTwoError("fine response grid changed")
    if (
        _integer(response.get("coarse_points"), "coarse response points")
        != COARSE_POINTS
    ):
        raise StageTwoError("coarse response grid changed")
    _exact_number(response.get("low_hz"), FREQUENCY_LOW_HZ, "response low Hz")
    _exact_number(response.get("high_hz"), FREQUENCY_HIGH_HZ, "response high Hz")
    _exact_number(
        response.get("normalization_frequency_hz"),
        1.0,
        "response normalization frequency",
    )
    expected_response_conventions: JsonObject = {
        "endpoint_inclusive": True,
        "normalization_identity": "complete-evalresp-magnitude-anchor/1",
        "evalresp_delay_convention": "default-correction-applied",
        "production_phase_reconciliation": (
            "multiply-exp-positive-j-two-pi-f-declared-correction/1"
        ),
        "rms_identity": "frequency-trapezoidal-rms/1",
        "resolution_guard_identity": "fine-plus-absolute-fine-coarse-delta/1",
    }
    for name, expected in expected_response_conventions.items():
        if response.get(name) != expected:
            raise StageTwoError(f"response convention {name} changed")
    engine = _object(response.get("engine_limits"), "engine limits")
    _require_exact_fields(
        engine,
        {
            "maximum_magnitude_difference",
            "rms_magnitude_difference",
            "absolute_mean_group_delay_difference_seconds",
            "group_delay_difference_spread_seconds",
        },
        "engine limits",
    )
    _exact_number(
        engine.get("maximum_magnitude_difference"),
        ENGINE_MAX_MAGNITUDE_DIFFERENCE,
        "engine maximum magnitude difference",
    )
    _exact_number(
        engine.get("rms_magnitude_difference"),
        ENGINE_RMS_MAGNITUDE_DIFFERENCE,
        "engine RMS magnitude difference",
    )
    _exact_number(
        engine.get("absolute_mean_group_delay_difference_seconds"),
        ENGINE_MEAN_DELAY_DIFFERENCE_SECONDS,
        "engine mean delay difference",
    )
    _exact_number(
        engine.get("group_delay_difference_spread_seconds"),
        ENGINE_DELAY_SPREAD_SECONDS,
        "engine delay spread",
    )
    transfer = _object(response.get("corrected_transfer_limits"), "transfer limits")
    _require_exact_fields(
        transfer,
        {
            "maximum_magnitude_error",
            "rms_magnitude_error",
            "absolute_mean_delay_error_seconds",
            "delay_spread_seconds",
        },
        "corrected-transfer limits",
    )
    _exact_number(
        transfer.get("maximum_magnitude_error"),
        TRANSFER_MAX_MAGNITUDE_ERROR,
        "transfer maximum magnitude error",
    )
    _exact_number(
        transfer.get("rms_magnitude_error"),
        TRANSFER_RMS_MAGNITUDE_ERROR,
        "transfer RMS magnitude error",
    )
    _exact_number(
        transfer.get("absolute_mean_delay_error_seconds"),
        TRANSFER_MEAN_DELAY_ERROR_SECONDS,
        "transfer mean delay error",
    )
    _exact_number(
        transfer.get("delay_spread_seconds"),
        TRANSFER_DELAY_SPREAD_SECONDS,
        "transfer delay spread",
    )
    reference = _object(criteria.get("natural_reference"), "natural reference")
    expected_reference: JsonObject = {
        "remove_response_identity": "ObsPy-1.5.0-Trace.remove_response/evalresp",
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
        "orientation_identity": "StationXML-azimuth-dip-direction-rows-only/1",
        "timestamp_join_identity": "exact-no-shift-no-interpolation/1",
        "edge_rule": EDGE_RULE,
    }
    _require_exact_fields(reference, set(expected_reference), "natural reference")
    for name, expected in expected_reference.items():
        if reference.get(name) != expected:
            raise StageTwoError(f"natural reference field {name} changed")
    natural = _object(criteria.get("natural_limits"), "natural limits")
    expected_natural: JsonObject = {
        "candidate_samples_per_station": NATURAL_SAMPLE_FLOOR,
        "reference_rms_floor": REFERENCE_RMS_FLOOR,
        "normalized_rmse_maximum": NATURAL_NRMSE_MAX,
        "rms_ratio": list(NATURAL_RMS_RATIO),
        "absolute_peak_ratio": list(NATURAL_PEAK_RATIO),
        "zero_lag_pearson_minimum": NATURAL_CORRELATION_MIN,
        "cross_correlation_lags": [-2, -1, 0, 1, 2],
        "best_lag": 0,
        "finite_values_required": True,
        "canonical_station_metric_identity": "three-component-vector-time-lag/1",
        "insufficient_evidence_reasons": [
            "candidate_sample_floor",
            "reference_rms_floor",
            "missing_timestamp_join",
            "correlation_variance_floor",
            "absent_review_class",
        ],
    }
    _require_exact_fields(natural, set(expected_natural), "natural limits")
    for name, expected in expected_natural.items():
        if natural.get(name) != expected:
            raise StageTwoError(f"natural limit {name} changed")
    review = _object(criteria.get("review_plan"), "review plan")
    _require_exact_fields(
        review,
        {
            "robust_rms_identity",
            "non_catalog_interval_ids",
            "catalog_contexts",
            "maximum_catalog_contexts_per_station",
            "review_all_predeclared_catalog_contexts",
            "required_morphologies",
            "continuity_identity",
            "catalog_supplies_phase_truth",
        },
        "review plan",
    )
    if review.get("robust_rms_identity") != "five-percent-trimmed-vector-rms/1":
        raise StageTwoError("review robust-RMS method changed")
    non_catalog = [
        _string(value, "non-catalog interval ID")
        for value in _array(
            review.get("non_catalog_interval_ids"), "non-catalog intervals"
        )
    ]
    if len(non_catalog) != 2 or len(set(non_catalog)) != len(non_catalog):
        raise StageTwoError("review plan must retain two unique non-catalog intervals")
    contexts = [
        _object(value, "catalog context")
        for value in _array(review.get("catalog_contexts"), "catalog contexts")
    ]
    if len(contexts) != 3:
        raise StageTwoError("review plan must retain all three catalog contexts")
    event_ids: set[str] = set()
    interval_ids: set[str] = set()
    for context in contexts:
        _require_exact_fields(
            context,
            {
                "interval_id",
                "event_id",
                "origin_utc",
                "magnitude",
                "distance_km_by_station",
            },
            "catalog context",
        )
        event_ids.add(_string(context.get("event_id"), "catalog event ID"))
        interval_ids.add(_string(context.get("interval_id"), "catalog interval ID"))
        _utc_text_nanos(context.get("origin_utc"), "catalog origin")
        if _number(context.get("magnitude"), "catalog magnitude") <= 0:
            raise StageTwoError("catalog magnitude must be positive")
        distances = _object(
            context.get("distance_km_by_station"), "catalog context distances"
        )
        _require_exact_fields(distances, {"GSC", "PASC"}, "catalog distances")
        if any(
            _number(distances.get(station), f"{station} catalog distance") <= 0
            for station in ("GSC", "PASC")
        ):
            raise StageTwoError("catalog distances must be positive")
    if len(event_ids) != 3 or len(interval_ids) != 3:
        raise StageTwoError(
            "catalog contexts must bind three unique events and intervals"
        )
    if (
        _integer(review.get("maximum_catalog_contexts_per_station"), "review event cap")
        != 2
    ):
        raise StageTwoError("review event cap changed")
    if review.get("review_all_predeclared_catalog_contexts") is not True:
        raise StageTwoError(
            "all predeclared event contexts must be physically reviewed"
        )
    if review.get("required_morphologies") != ["impulsive", "emergent"]:
        raise StageTwoError("required morphology classes changed")
    if review.get("continuity_identity") != "every-reset-plus-first-recovery/1":
        raise StageTwoError("continuity review convention changed")
    if review.get("catalog_supplies_phase_truth") is not False:
        raise StageTwoError("catalog context cannot be promoted to phase truth")
    claims = _object(criteria.get("claim_limits"), "criteria claim limits")
    expected_claims = {
        "detector_threshold_tuning",
        "detector_or_picker_selection",
        "protected_comparison",
        "captured_or_modeled_latency",
        "warning_time",
        "warning_capability",
        "operational_qualification",
    }
    _require_exact_fields(claims, expected_claims, "criteria claim limits")
    if any(_boolean(value, f"claim limit {name}") for name, value in claims.items()):
        raise StageTwoError("Stage-2 criteria attempt to enable a prohibited claim")


def _runtime_versions() -> JsonObject:
    runtime_major_minor = tuple(
        int(value) for value in platform.python_version_tuple()[:2]
    )
    if runtime_major_minor != (3, 14):
        raise StageTwoError("Stage 2 requires Python 3.14")
    versions = {
        "python": (
            f"{sys.version_info.major}.{sys.version_info.minor}."
            f"{sys.version_info.micro}"
        ),
        "numpy": np.__version__,
        "scipy": scipy.__version__,
        "obspy": obspy.__version__,
    }
    if (
        versions["numpy"] != "2.5.2"
        or versions["scipy"] != "1.18.0"
        or versions["obspy"] != "1.5.0"
    ):
        raise StageTwoError(
            "runtime reference packages differ from the frozen versions"
        )
    return versions


def _obspy_id(fdsn: str) -> str:
    fields = fdsn.split(".")
    if len(fields) != 4:
        raise StageTwoError("configured FDSN identity is not four-part")
    location = "" if fields[2] == "--" else fields[2]
    return f"{fields[0]}.{fields[1]}.{location}.{fields[3]}"


def _full_response_design(stream_design: JsonObject) -> tuple[JsonObject, JsonObject]:
    basis = _object(
        stream_design.get("response_correction_basis"),
        "response-correction basis",
    )
    correction = _object(basis.get("design"), "response-correction design")
    implementation = _object(
        correction.get("implementation"), "correction implementation"
    )
    if implementation.get("implementation") != "bounded_full":
        raise StageTwoError("Stage 2 requires the registered bounded-full correction")
    full = _object(implementation.get("design"), "bounded-full correction design")
    return correction, full


def _validate_stream_design(stream_design: JsonObject) -> None:
    fdsn = _string(stream_design.get("fdsn"), "stream design FDSN")
    correction, full = _full_response_design(stream_design)
    expected_correction: JsonObject = {
        "sample_rate_hz": 100.0,
        "high_pass_hz": 0.5,
        "low_pass_hz": 20.0,
        "stable": True,
        "lookahead_samples": 0,
        "constant_group_delay_samples": None,
        "sensitivity_anchor": (
            "complete_response_magnitude_at_instrument_sensitivity_frequency"
        ),
        "direct_form": "sos_direct_form_ii_transposed+causal_fir",
    }
    for name, expected in expected_correction.items():
        if correction.get(name) != expected:
            raise StageTwoError(f"production correction {name} changed for {fdsn}")
    sensitivity_frequency = _number(
        correction.get("sensitivity_frequency_hz"), "sensitivity frequency"
    )
    if not 0.0 < sensitivity_frequency < 50.0:
        raise StageTwoError(f"sensitivity frequency is outside Nyquist for {fdsn}")
    expected_full: JsonObject = {
        "identity": "eew-core/bounded-rational-fir-full-response-correction/1",
        "reference_identity": (
            "scipy.signal.butter+bilinear_zpk+zpk2sos+sosfilt+lfilter/1.18.0"
        ),
        "target_high_pass_order": 4,
        "target_low_pass_order": 4,
        "target_delay_samples": 7,
    }
    for name, expected in expected_full.items():
        if full.get(name) != expected:
            raise StageTwoError(f"bounded-full field {name} changed for {fdsn}")
    declared_correction = _number(
        full.get("declared_correction_seconds"), "declared correction"
    )
    residual = _number(full.get("known_residual_delay_seconds"), "known residual delay")
    if not 0.0 <= declared_correction <= 0.07:
        raise StageTwoError(
            f"declared correction is outside the target delay for {fdsn}"
        )
    if not math.isclose(
        residual, 0.07 - declared_correction, rel_tol=0.0, abs_tol=1.0e-15
    ):
        raise StageTwoError(f"bounded-full residual-delay identity changed for {fdsn}")
    if correction.get("known_residual_delay_seconds") != full.get(
        "known_residual_delay_seconds"
    ):
        raise StageTwoError(f"correction residual delay disagrees for {fdsn}")
    resampling_config = _object(
        stream_design.get("resampling_config"), "resampling configuration"
    )
    if resampling_config != {
        "target_sample_rate_hz": 50,
        "max_decimation_factor": 64,
        "max_tracked_streams": 32,
        "max_input_samples_per_record": 4_096,
        "max_output_samples_per_record": 4_096,
    }:
        raise StageTwoError(f"production resampling configuration changed for {fdsn}")
    resampling = _object(stream_design.get("resampling_design"), "resampling design")
    expected_resampling: JsonObject = {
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
        "cutoff_hz": 20.0,
        "cutoff_fraction_of_target_nyquist": 0.8,
        "linear_phase": True,
        "stable": True,
        "causal": True,
        "lookahead_samples": 0,
        "signal_group_delay_input_samples": 32,
        "signal_group_delay_target_samples": 16,
        "signal_group_delay_nanos": 320_000_000,
        "required_consecutive_valid_input_samples": 65,
        "output_grid_anchor": "selected_component_window_timing_basis_phase",
        "output_timestamp_semantics": (
            "selected_component_window_phase_at_causal_computation_with_reported_"
            "signal_group_delay"
        ),
        "decimation_phase_semantics": (
            "semantic_window_sample_zero_then_exact_integer_factor"
        ),
    }
    for name, expected in expected_resampling.items():
        if resampling.get(name) != expected:
            raise StageTwoError(f"production resampling {name} changed for {fdsn}")
    _sha256(resampling.get("fir_taps_sha256"), "resampling FIR hash")
    dc_gain = _number(resampling.get("dc_gain"), "resampling DC gain")
    if abs(dc_gain - 1.0) > 1.0e-12:
        raise StageTwoError(f"production resampling DC gain changed for {fdsn}")


def _sos_rows(full: JsonObject) -> FloatArray:
    rows = []
    for section_value in _array(full.get("sos_sections"), "production SOS sections"):
        section = _object(section_value, "production SOS section")
        rows.append(
            [
                _number(section.get(name), f"SOS {name}")
                for name in ("b0", "b1", "b2", "a0", "a1", "a2")
            ]
        )
    result = np.asarray(rows, dtype=np.float64)
    if result.ndim != 2 or result.shape[1] != 6 or not np.isfinite(result).all():
        raise StageTwoError("production SOS rows are invalid")
    return result


def evaluate_response_grid(
    production: JsonObject,
    inventory: Inventory,
    fdsn: str,
    observation_utc: str,
    output_unit: str,
) -> JsonObject:
    """Compare ObsPy evalresp with the Rust grid and corrected transfer."""
    frequencies = np.asarray(
        [
            _number(value, "response frequency")
            for value in _array(
                production.get("response_frequency_hz"),
                "production response frequencies",
            )
        ],
        dtype=np.float64,
    )
    expected = np.linspace(FREQUENCY_LOW_HZ, FREQUENCY_HIGH_HZ, FINE_POINTS)
    if frequencies.shape != expected.shape or not np.array_equal(frequencies, expected):
        raise StageTwoError("production response grid changed from the frozen grid")
    grids = {
        _string(_object(value, "instrument grid").get("fdsn"), "grid FDSN"): _object(
            value, "instrument grid"
        )
        for value in _array(
            production.get("instrument_response_grids"), "instrument response grids"
        )
    }
    grid = grids.get(fdsn)
    if grid is None:
        raise StageTwoError(f"production response grid is absent for {fdsn}")
    magnitude = np.asarray(
        [
            _number(value, "production response magnitude")
            for value in _array(grid.get("magnitude"), "production response magnitude")
        ],
        dtype=np.float64,
    )
    phase = np.asarray(
        [
            _number(value, "production response phase")
            for value in _array(grid.get("phase_radians"), "production response phase")
        ],
        dtype=np.float64,
    )
    if magnitude.shape != frequencies.shape or phase.shape != frequencies.shape:
        raise StageTwoError("production instrument response grid is incomplete")
    production_response = np.asarray(
        magnitude * np.exp(1j * phase), dtype=np.complex128
    )
    response = inventory.get_response(_obspy_id(fdsn), UTCDateTime(observation_utc))
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        obspy_response = np.asarray(
            response.get_evalresp_response_for_frequencies(
                frequencies, output=output_unit
            ),
            dtype=np.complex128,
        )
        anchor_frequency = 1.0
        anchor = complex(
            response.get_evalresp_response_for_frequencies(
                np.asarray([anchor_frequency]), output=output_unit
            )[0]
        )
    if (
        abs(anchor) <= np.finfo(np.float64).tiny
        or not np.isfinite(obspy_response).all()
    ):
        raise StageTwoError("ObsPy evalresp returned an invalid response")
    obspy_normalized = np.asarray(obspy_response / abs(anchor), dtype=np.complex128)
    designs = {
        _string(_object(value, "stream design").get("fdsn"), "design FDSN"): _object(
            value, "stream design"
        )
        for value in _array(production.get("stream_designs"), "stream designs")
    }
    stream_design = designs.get(fdsn)
    if stream_design is None:
        raise StageTwoError(f"production stream design is absent for {fdsn}")
    correction, full = _full_response_design(stream_design)
    declared_correction = _number(
        full.get("declared_correction_seconds"), "declared correction"
    )
    residual_delay = _number(
        correction.get("known_residual_delay_seconds"), "known residual delay"
    )
    full_residual = _number(
        full.get("known_residual_delay_seconds"), "bounded-full known residual delay"
    )
    if residual_delay != full_residual:
        raise StageTwoError("known residual delay disagrees inside production lineage")
    reconciled_production = production_response * np.exp(
        2j * np.pi * frequencies * declared_correction
    )
    engine_fine = _difference_grid_metric(
        reconciled_production, obspy_normalized, frequencies
    )
    sample_rate = _number(correction.get("sample_rate_hz"), "correction sample rate")
    sos = _sos_rows(full)
    taps = np.asarray(
        [
            _number(value, "production residual FIR tap")
            for value in _array(
                full.get("residual_fir_taps"), "production residual FIR"
            )
        ],
        dtype=np.float64,
    )
    _, sos_response = signal.sosfreqz(sos, worN=frequencies, fs=sample_rate)
    _, fir_response = signal.freqz(taps, worN=frequencies, fs=sample_rate)
    high = signal.butter(4, 0.5, btype="highpass", fs=sample_rate, output="sos")
    low = signal.butter(4, 20.0, btype="lowpass", fs=sample_rate, output="sos")
    _, high_response = signal.sosfreqz(high, worN=frequencies, fs=sample_rate)
    _, low_response = signal.sosfreqz(low, worN=frequencies, fs=sample_rate)
    expected_transfer = (
        high_response
        * low_response
        * np.exp(-2j * np.pi * frequencies * residual_delay)
    )
    corrected_transfer = (
        obspy_normalized * sos_response * fir_response / expected_transfer
    )
    transfer_fine = _grid_metric(corrected_transfer, frequencies)
    coarse = np.arange(0, FINE_POINTS, 4)
    if coarse.size != COARSE_POINTS or coarse[-1] != FINE_POINTS - 1:
        raise StageTwoError("nested response grid arithmetic changed")
    coarse_frequencies = frequencies[coarse]
    engine_coarse = _difference_grid_metric(
        reconciled_production[coarse], obspy_normalized[coarse], coarse_frequencies
    )
    transfer_coarse = _grid_metric(corrected_transfer[coarse], coarse_frequencies)

    def guarded(fine: GridMetric, coarse_metric: GridMetric) -> JsonObject:
        fine_values = asdict(fine)
        coarse_values = asdict(coarse_metric)
        delta = {
            key: abs(float(fine_values[key]) - float(coarse_values[key]))
            for key in fine_values
        }
        return {"fine": fine_values, "coarse": coarse_values, "resolution_delta": delta}

    engine = guarded(engine_fine, engine_coarse)
    transfer = guarded(transfer_fine, transfer_coarse)
    engine_limits = {
        "maximum_magnitude_error": ENGINE_MAX_MAGNITUDE_DIFFERENCE,
        "rms_magnitude_error": ENGINE_RMS_MAGNITUDE_DIFFERENCE,
        "absolute_mean_delay_error_seconds": ENGINE_MEAN_DELAY_DIFFERENCE_SECONDS,
        "delay_error_spread_seconds": ENGINE_DELAY_SPREAD_SECONDS,
    }
    transfer_limits = {
        "maximum_magnitude_error": TRANSFER_MAX_MAGNITUDE_ERROR,
        "rms_magnitude_error": TRANSFER_RMS_MAGNITUDE_ERROR,
        "absolute_mean_delay_error_seconds": TRANSFER_MEAN_DELAY_ERROR_SECONDS,
        "delay_error_spread_seconds": TRANSFER_DELAY_SPREAD_SECONDS,
    }

    def verdict(values: JsonObject, limits: dict[str, float]) -> tuple[bool, list[str]]:
        fine_values = _object(values["fine"], "fine grid values")
        deltas = _object(values["resolution_delta"], "grid resolution delta")
        failures = [
            name
            for name, limit in limits.items()
            if _number(fine_values[name], name) + _number(deltas[name], f"{name} delta")
            > limit
        ]
        return not failures, failures

    engine_pass, engine_failures = verdict(engine, engine_limits)
    transfer_pass, transfer_failures = verdict(transfer, transfer_limits)
    return {
        "fdsn": fdsn,
        "output_unit": output_unit,
        "frequency_points": int(frequencies.size),
        "engine": {
            **engine,
            "verdict": "pass" if engine_pass else "fail",
            "failures": engine_failures,
        },
        "corrected_transfer": {
            **transfer,
            "verdict": "pass" if transfer_pass else "fail",
            "failures": transfer_failures,
        },
        "obspy_warnings": [str(item.message) for item in caught],
        "verdict": "pass" if engine_pass and transfer_pass else "fail",
    }


@dataclass
class ProductionStation:
    """Exact candidate timestamps and production values for one station."""

    timestamps: list[int]
    interval_by_timestamp: dict[int, str]
    channels: dict[str, dict[int, float]]
    canonical: dict[str, dict[int, float]]
    expected_candidate_samples: int
    reset_windows: list[JsonObject]
    unit: str | None = None
    instrument_residual_delay_seconds: float | None = None


@dataclass
class ReferenceStream:
    """Independent reference values and StationXML direction for one stream."""

    values: dict[int, float]
    direction_zne: tuple[float, float, float]
    warnings: list[str]


def _merge_unique(
    target: dict[int, float], source: dict[int, float], label: str
) -> None:
    overlap = target.keys() & source.keys()
    if overlap:
        raise StageTwoError(f"{label} repeats {len(overlap)} exact timestamps")
    target.update(source)


def _edge_guard_nanos(start: int, end: int) -> int:
    duration = end - start
    if duration <= 0:
        raise StageTwoError("comparison segment duration is not positive")
    five_percent_seconds = math.ceil(duration * 5 / (100 * 1_000_000_000))
    return (five_percent_seconds + 60) * 1_000_000_000


def _frame_series(
    frame: JsonObject,
) -> tuple[dict[str, dict[int, float]], dict[str, dict[int, float]]]:
    channels: dict[str, dict[int, float]] = {}
    observed_channels: set[str] = set()
    precision_quanta = {
        "mini_seed2_fixed_header": 100_000,
        "mini_seed2_blockette1001": 1_000,
        "mini_seed3_nanosecond": 1,
    }
    for channel_value in _array(frame.get("channels"), "production frame channels"):
        channel = _object(channel_value, "production frame channel")
        fdsn = _string(channel.get("fdsn"), "production channel FDSN")
        if fdsn in observed_channels:
            raise StageTwoError(f"production frame repeats channel {fdsn}")
        observed_channels.add(fdsn)
        precision = _string(
            channel.get("timing_precision_basis"), "channel timing precision basis"
        )
        quantum = _integer(
            channel.get("timing_quantum_nanos"), "channel timing quantum"
        )
        if precision_quanta.get(precision) != quantum:
            raise StageTwoError(f"timing precision and quantum disagree for {fdsn}")
        phase_value = channel.get("output_grid_phase_nanos")
        phase_nanos = (
            None
            if phase_value is None
            else _integer(phase_value, "channel output grid phase")
        )
        if phase_nanos is not None and not 0 <= phase_nanos < 20_000_000:
            raise StageTwoError(
                f"output grid phase is outside one target period for {fdsn}"
            )
        values_value = channel.get("values")
        if values_value is None:
            continue
        if phase_nanos is None:
            raise StageTwoError(f"available production channel has no phase for {fdsn}")
        values = np.asarray(
            [
                _number(value, "production channel value")
                for value in _array(values_value, "production channel values")
            ],
            dtype=np.float64,
        )
        start = _utc_nanos(channel.get("output_start_utc"), "channel output start")
        end = _utc_nanos(channel.get("output_end_exclusive_utc"), "channel output end")
        if end - start != len(values) * 20_000_000:
            raise StageTwoError("channel output bounds disagree with its values")
        if start % 20_000_000 != phase_nanos:
            raise StageTwoError(
                f"channel output timestamp and frame phase disagree for {fdsn}"
            )
        validity = _object(channel.get("validity"), "channel validity")
        valid_from_value = validity.get("valid_from_output_sample_index")
        valid_from = (
            len(values)
            if valid_from_value is None
            else _integer(valid_from_value, "channel valid-from index")
        )
        if not 0 <= valid_from <= len(values):
            raise StageTwoError("channel valid-from index is outside its values")
        channels[fdsn] = {
            start + index * 20_000_000: float(values[index])
            for index in range(valid_from, len(values))
        }
    canonical_value = frame.get("canonical")
    canonical: dict[str, dict[int, float]] = {"z_up": {}, "north": {}, "east": {}}
    if canonical_value is not None:
        product = _object(canonical_value, "production canonical values")
        arrays = {
            axis: np.asarray(
                [
                    _number(value, f"canonical {axis}")
                    for value in _array(product.get(axis), f"canonical {axis}")
                ],
                dtype=np.float64,
            )
            for axis in canonical
        }
        lengths = {values.size for values in arrays.values()}
        if len(lengths) != 1:
            raise StageTwoError("canonical axes have different lengths")
        length = lengths.pop()
        start = _utc_nanos(product.get("output_start_utc"), "canonical output start")
        end = _utc_nanos(
            product.get("output_end_exclusive_utc"), "canonical output end"
        )
        if end - start != length * 20_000_000:
            raise StageTwoError("canonical output bounds disagree with its values")
        validity = _object(product.get("validity"), "canonical validity")
        valid_from_value = validity.get("valid_from_output_sample_index")
        valid_from = (
            length
            if valid_from_value is None
            else _integer(valid_from_value, "canonical valid-from index")
        )
        valid_count = _integer(
            validity.get("valid_sample_count"), "canonical valid count"
        )
        if not 0 <= valid_from <= length or valid_from + valid_count != length:
            raise StageTwoError("canonical validity is not an exact suffix")
        for axis, values in arrays.items():
            canonical[axis] = {
                start + index * 20_000_000: float(values[index])
                for index in range(valid_from, length)
            }
    return channels, canonical


def production_station_data(
    production: JsonObject,
    configuration: JsonObject,
) -> dict[str, ProductionStation]:
    """Reproduce the registered Stage-1 edge selection from exported frames."""
    stations = {
        _string(
            _object(value, "configured station").get("station_id"), "station ID"
        ): _object(value, "configured station")
        for value in _array(configuration.get("stations"), "configured stations")
    }
    result = {
        station_id: ProductionStation(
            timestamps=[],
            interval_by_timestamp={},
            channels={
                _string(
                    _object(stream, "configured stream").get("fdsn"), "stream FDSN"
                ): {}
                for stream in _array(station.get("streams"), "configured streams")
            },
            canonical={"z_up": {}, "north": {}, "east": {}},
            expected_candidate_samples=0,
            reset_windows=[],
        )
        for station_id, station in stations.items()
    }
    intervals = _array(production.get("intervals"), "production intervals")
    for interval_value in intervals:
        interval = _object(interval_value, "production interval")
        interval_id = _string(interval.get("interval_id"), "production interval ID")
        frames = [
            _object(value, "production frame")
            for value in _array(interval.get("frames"), "production frames")
        ]
        summary = _object(interval.get("stage_one_summary"), "interval Stage-1 summary")
        station_summaries = _object(
            summary.get("stations"), "interval station summaries"
        )
        interval_start = _utc_nanos(summary.get("start_utc"), "interval start")
        interval_end = _utc_nanos(summary.get("end_exclusive_utc"), "interval end")
        if interval_end <= interval_start:
            raise StageTwoError("production interval duration is not positive")
        expected_groups = {
            _string(station.get("group"), "configured station group")
            for station in stations.values()
        }
        observed_groups = {
            _string(frame.get("group"), "production frame group") for frame in frames
        }
        if observed_groups != expected_groups:
            raise StageTwoError(
                "production frame groups disagree with the registered stations"
            )
        for frame in frames:
            frame_start = _utc_nanos(
                frame.get("window_start_utc"), "frame window start"
            )
            frame_end = _utc_nanos(
                frame.get("window_end_exclusive_utc"), "frame window end"
            )
            if (
                frame_end <= frame_start
                or frame_start < interval_start
                or frame_end > interval_end
            ):
                raise StageTwoError(
                    "production frame is not fully inside its registered interval"
                )
        for station_id, station in stations.items():
            group = _string(station.get("group"), "configured station group")
            group_frames = sorted(
                [frame for frame in frames if frame.get("group") == group],
                key=lambda frame: _integer(frame.get("window_index"), "window index"),
            )
            if not group_frames:
                raise StageTwoError(
                    f"production interval {interval_id} omits {station_id}"
                )
            station_summary = _object(station_summaries.get(group), "station summary")
            expected_frames = _integer(
                station_summary.get("frames"), "expected station frames"
            )
            if len(group_frames) != expected_frames:
                raise StageTwoError(
                    f"production frame count for {station_id}/{interval_id} "
                    f"is {len(group_frames)}, expected {expected_frames}"
                )
            state = result[station_id]
            frame_channels: dict[int, dict[str, dict[int, float]]] = {}
            frame_canonical: dict[int, dict[str, dict[int, float]]] = {}
            for frame in group_frames:
                index = _integer(frame.get("window_index"), "window index")
                channels, canonical = _frame_series(frame)
                frame_channels[index] = channels
                frame_canonical[index] = canonical
                canonical_value = frame.get("canonical")
                if canonical_value is not None:
                    canonical_product = _object(
                        canonical_value, "production canonical values"
                    )
                    observed_unit = _string(
                        canonical_product.get("unit"), "production canonical unit"
                    )
                    if state.unit is not None and state.unit != observed_unit:
                        raise StageTwoError(
                            f"production canonical unit changed for {station_id}"
                        )
                    state.unit = observed_unit
                    residual_nanos = _integer(
                        frame.get("instrument_residual_delay_nanos"),
                        "production residual delay",
                    )
                    observed_delay = residual_nanos / 1.0e9
                    if (
                        state.instrument_residual_delay_seconds is not None
                        and state.instrument_residual_delay_seconds != observed_delay
                    ):
                        raise StageTwoError(
                            f"production residual delay changed for {station_id}"
                        )
                    state.instrument_residual_delay_seconds = observed_delay
                if _boolean(frame.get("reset"), "frame reset"):
                    state.reset_windows.append(
                        {
                            "interval_id": interval_id,
                            "window_index": index,
                            "window_start_utc": frame.get("window_start_utc"),
                        }
                    )
            segments: list[list[JsonObject]] = []
            first = 0
            for index in range(1, len(group_frames)):
                previous = group_frames[index - 1]
                current = group_frames[index]
                if (
                    _integer(current.get("window_index"), "window index")
                    != _integer(previous.get("window_index"), "window index") + 1
                    or _utc_nanos(
                        previous.get("window_end_exclusive_utc"), "window end"
                    )
                    != _utc_nanos(current.get("window_start_utc"), "window start")
                    or _boolean(current.get("reset"), "frame reset")
                ):
                    segments.append(group_frames[first:index])
                    first = index
            segments.append(group_frames[first:])
            interval_candidates: set[int] = set()
            for segment in segments:
                start = _utc_nanos(segment[0].get("window_start_utc"), "segment start")
                end = _utc_nanos(
                    segment[-1].get("window_end_exclusive_utc"), "segment end"
                )
                guard = _edge_guard_nanos(start, end)
                interior_start = start + guard
                interior_end = end - guard
                if interior_end <= interior_start:
                    continue
                for frame in segment:
                    if frame.get("eligibility") != "eligible":
                        continue
                    index = _integer(frame.get("window_index"), "window index")
                    canonical = frame_canonical[index]
                    candidate = set(canonical["z_up"])
                    if candidate != set(canonical["north"]) or candidate != set(
                        canonical["east"]
                    ):
                        raise StageTwoError("canonical axis timestamp sets disagree")
                    interval_candidates.update(
                        timestamp
                        for timestamp in candidate
                        if interior_start <= timestamp < interior_end
                    )
            candidate_summary = _object(
                station_summary.get("candidate_samples"), "candidate summary"
            )
            expected = _integer(
                candidate_summary.get("remaining_candidate_valid_samples"),
                "expected candidate samples",
            )
            if len(interval_candidates) != expected:
                raise StageTwoError(
                    f"reproduced candidate count for {station_id}/{interval_id} "
                    f"is {len(interval_candidates)}, expected {expected}"
                )
            state.expected_candidate_samples += expected
            for frame in group_frames:
                index = _integer(frame.get("window_index"), "window index")
                for fdsn, values in frame_channels[index].items():
                    if fdsn not in state.channels:
                        raise StageTwoError(
                            f"production emitted unregistered stream {fdsn}"
                        )
                    _merge_unique(
                        state.channels[fdsn], values, f"production stream {fdsn}"
                    )
                for axis, values in frame_canonical[index].items():
                    _merge_unique(
                        state.canonical[axis], values, f"canonical {station_id}/{axis}"
                    )
            for timestamp in interval_candidates:
                if timestamp in state.interval_by_timestamp:
                    raise StageTwoError(
                        "candidate timestamp appears in multiple intervals"
                    )
                state.interval_by_timestamp[timestamp] = interval_id
            state.timestamps.extend(sorted(interval_candidates))
    for station_id, state in result.items():
        if state.unit is None or state.instrument_residual_delay_seconds is None:
            raise StageTwoError(f"production has no physical basis for {station_id}")
        expected_unit = (
            "metres_per_second_squared"
            if station_id == "GSC"
            else "metres_per_second"
            if station_id == "PASC"
            else None
        )
        if expected_unit is None or state.unit != expected_unit:
            raise StageTwoError(f"production physical unit changed for {station_id}")
        state.timestamps.sort()
        if len(state.timestamps) != state.expected_candidate_samples:
            raise StageTwoError(f"candidate total for {station_id} is inconsistent")
        if len(set(state.timestamps)) != len(state.timestamps):
            raise StageTwoError(f"candidate timestamps for {station_id} repeat")
        for timestamp in state.timestamps:
            if any(timestamp not in values for values in state.channels.values()):
                raise StageTwoError(
                    f"production channel is absent at a {station_id} candidate"
                )
            if any(timestamp not in values for values in state.canonical.values()):
                raise StageTwoError(
                    f"production canonical output is absent at {station_id}"
                )
    return result


def _receipt_objects(receipt: JsonObject) -> dict[str, JsonObject]:
    objects: dict[str, JsonObject] = {}
    for value in _array(receipt.get("objects"), "receipt objects"):
        item = _object(value, "receipt object")
        key = _string(item.get("key"), "receipt object key")
        if key in objects:
            raise StageTwoError(f"receipt repeats object {key}")
        objects[key] = item
    return objects


def _verified_object_path(
    root: Path,
    receipt_objects: dict[str, JsonObject],
    key: str,
    expected_sha256: str,
    verified: set[str],
) -> Path:
    item = receipt_objects.get(key)
    if item is None:
        raise StageTwoError(f"receipt omits object {key}")
    if item.get("status") not in {"retrieved", "already_present"}:
        raise StageTwoError(f"receipt object {key} is not retained")
    if item.get("content_sha256") != expected_sha256:
        raise StageTwoError(f"receipt hash disagrees for object {key}")
    relative = Path(_string(item.get("storage_relative_path"), "receipt placement"))
    if relative.is_absolute() or ".." in relative.parts:
        raise StageTwoError(f"receipt placement for {key} is unsafe")
    path = (root / relative).resolve()
    try:
        path.relative_to(root.resolve())
    except ValueError as error:
        raise StageTwoError(
            f"receipt placement for {key} escapes the object root"
        ) from error
    if not path.is_file() or path.stat().st_size != _integer(
        item.get("received_size_bytes"), "receipt object size"
    ):
        raise StageTwoError(f"receipt object {key} is absent or has the wrong size")
    if key not in verified:
        if _sha256_bytes(path.read_bytes()) != expected_sha256:
            raise StageTwoError(f"receipt object {key} has the wrong retained hash")
        verified.add(key)
    return path


def _direction_row(
    inventory: Inventory, fdsn: str, at_nanos: int
) -> tuple[float, float, float]:
    fields = _obspy_id(fdsn).split(".")
    selected = inventory.select(
        network=fields[0],
        station=fields[1],
        location=fields[2],
        channel=fields[3],
        time=UTCDateTime(ns=at_nanos),
    )
    channels = [
        channel for network in selected for station in network for channel in station
    ]
    if len(channels) != 1:
        raise StageTwoError(f"StationXML does not resolve one direction row for {fdsn}")
    channel = channels[0]
    azimuth = math.radians(float(channel.azimuth))
    dip = math.radians(float(channel.dip))
    return (
        -math.sin(dip),
        math.cos(dip) * math.cos(azimuth),
        math.cos(dip) * math.sin(azimuth),
    )


def _select_exact_reference_timestamps(
    values: FloatArray,
    start_nanos: int,
    required_output_timestamps: set[int],
) -> dict[int, float]:
    if values.ndim != 1 or not np.isfinite(values).all():
        raise StageTwoError(
            "processed reference values must be finite and one-dimensional"
        )
    input_period_nanos = 10_000_000
    return {
        timestamp: float(value)
        for index, value in enumerate(values)
        if (timestamp := start_nanos + index * input_period_nanos)
        in required_output_timestamps
    }


def _process_reference_trace(
    work: Any,
    inventory: Inventory,
    output_unit: str,
    residual_delay_seconds: float,
) -> tuple[FloatArray, list[str]]:
    """Apply the one shared EXP-0008/0009 offline reference chain."""
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        work.remove_response(
            inventory=inventory,
            output=output_unit,
            water_level=None,
            pre_filt=(0.25, 0.4, 22.0, 25.0),
            zero_mean=True,
            taper=True,
            taper_fraction=0.05,
        )
    values = np.asarray(work.data, dtype=np.float64)
    high = signal.butter(4, 0.5, btype="highpass", fs=100.0, output="sos")
    low = signal.butter(4, 20.0, btype="lowpass", fs=100.0, output="sos")
    values = np.asarray(signal.sosfilt(high, values), dtype=np.float64)
    values = np.asarray(signal.sosfilt(low, values), dtype=np.float64)
    values = fractional_delay_fft(values, residual_delay_seconds, 100.0)
    anti_alias = signal.firwin(
        65, 20.0, window="hamming", pass_zero="lowpass", fs=100.0, scale=True
    )
    values = np.asarray(signal.lfilter(anti_alias, [1.0], values), dtype=np.float64)
    if values.ndim != 1 or not np.isfinite(values).all():
        raise StageTwoError("processed reference values are invalid")
    return values, [str(item.message) for item in caught]


def _reference_segment(
    waveform_path: Path,
    inventory: Inventory,
    fdsn: str,
    start_nanos: int,
    end_nanos: int,
    output_unit: str,
    residual_delay_seconds: float,
    required_output_timestamps: set[int],
) -> tuple[dict[int, float], list[str]]:
    stream = read(str(waveform_path), format="MSEED")
    fields = _obspy_id(fdsn).split(".")
    selected = stream.select(
        network=fields[0], station=fields[1], location=fields[2], channel=fields[3]
    )
    if not selected:
        raise StageTwoError(f"miniSEED object has no trace for {fdsn}")
    selected.merge(method=-1, fill_value=None)
    selected = selected.split()
    result: dict[int, float] = {}
    retained_warnings: list[str] = []
    for trace in selected:
        if float(trace.stats.sampling_rate) != 100.0:
            raise StageTwoError(f"reference trace {fdsn} is not exactly 100 Hz")
        segment_start = max(start_nanos, int(trace.stats.starttime.ns))
        segment_end = min(end_nanos, int(trace.stats.endtime.ns) + 10_000_000)
        if segment_end <= segment_start:
            continue
        work = trace.copy().trim(
            starttime=UTCDateTime(ns=segment_start),
            endtime=UTCDateTime(ns=segment_end - 10_000_000),
            nearest_sample=False,
            pad=False,
        )
        if int(work.stats.npts) == 0:
            continue
        values, observed_warnings = _process_reference_trace(
            work,
            inventory,
            output_unit,
            residual_delay_seconds,
        )
        retained_warnings.extend(observed_warnings)
        start = int(work.stats.starttime.ns)
        segment_values = _select_exact_reference_timestamps(
            values, start, required_output_timestamps
        )
        _merge_unique(result, segment_values, f"reference stream {fdsn}")
    return result, retained_warnings


def reference_streams(
    production: JsonObject,
    configuration: JsonObject,
    receipt: JsonObject,
    object_root: Path,
    production_by_station: dict[str, ProductionStation],
) -> dict[str, ReferenceStream]:
    """Build the independent ObsPy/SciPy reference for every exact stream."""
    receipt_objects = _receipt_objects(receipt)
    verified: set[str] = set()
    designs = {
        _string(_object(value, "stream design").get("fdsn"), "design FDSN"): _object(
            value, "stream design"
        )
        for value in _array(production.get("stream_designs"), "stream designs")
    }
    production_intervals = {
        _string(
            _object(value, "production interval").get("interval_id"), "interval ID"
        ): _object(value, "production interval")
        for value in _array(production.get("intervals"), "production intervals")
    }
    result: dict[str, ReferenceStream] = {}
    for station_value in _array(configuration.get("stations"), "configured stations"):
        station = _object(station_value, "configured station")
        station_id = _string(station.get("station_id"), "station ID")
        production_station = production_by_station.get(station_id)
        if production_station is None:
            raise StageTwoError(f"production data omit station {station_id}")
        stationxml_key = _string(station.get("stationxml_key"), "StationXML key")
        stationxml_hash = _string(station.get("stationxml_sha256"), "StationXML hash")
        stationxml_path = _verified_object_path(
            object_root,
            receipt_objects,
            stationxml_key,
            stationxml_hash,
            verified,
        )
        inventory = read_inventory(str(stationxml_path), format="STATIONXML")
        output_unit = "ACC" if station_id == "GSC" else "VEL"
        for stream_value in _array(station.get("streams"), "configured streams"):
            stream = _object(stream_value, "configured stream")
            fdsn = _string(stream.get("fdsn"), "configured stream FDSN")
            design = designs.get(fdsn)
            if design is None:
                raise StageTwoError(f"production design is absent for {fdsn}")
            correction, _ = _full_response_design(design)
            residual_delay = _number(
                correction.get("known_residual_delay_seconds"), "known residual delay"
            )
            all_values: dict[int, float] = {}
            all_warnings: list[str] = []
            direction: tuple[float, float, float] | None = None
            for object_value in _array(
                stream.get("objects"), "configured waveform objects"
            ):
                binding = _object(object_value, "configured waveform object")
                interval_id = _string(
                    binding.get("interval_id"), "waveform interval ID"
                )
                key = _string(binding.get("key"), "waveform object key")
                expected_hash = _string(
                    binding.get("content_sha256"), "waveform content hash"
                )
                interval = production_intervals.get(interval_id)
                if interval is None:
                    raise StageTwoError(
                        f"production export omits interval {interval_id}"
                    )
                stage_one = _object(
                    interval.get("stage_one_summary"), "interval Stage-1 summary"
                )
                summaries = {
                    _string(
                        _object(item, "object input").get("object_key"), "object key"
                    ): _object(item, "object input")
                    for item in _array(stage_one.get("object_inputs"), "object inputs")
                }
                summary = summaries.get(key)
                if summary is None:
                    raise StageTwoError(f"production summary omits object {key}")
                start = _utc_nanos(
                    summary.get("earliest_selected_record_start_utc"),
                    "selected record start",
                )
                end = _utc_nanos(
                    summary.get("latest_selected_complete_record_availability_utc"),
                    "selected record end",
                )
                waveform_path = _verified_object_path(
                    object_root, receipt_objects, key, expected_hash, verified
                )
                values, observed_warnings = _reference_segment(
                    waveform_path,
                    inventory,
                    fdsn,
                    start,
                    end,
                    output_unit,
                    residual_delay,
                    set(production_station.channels[fdsn]),
                )
                _merge_unique(all_values, values, f"reference stream {fdsn}")
                all_warnings.extend(observed_warnings)
                interval_start = _utc_nanos(
                    stage_one.get("start_utc"), "interval observation time"
                )
                observed_direction = _direction_row(inventory, fdsn, interval_start)
                if direction is not None and direction != observed_direction:
                    raise StageTwoError(f"StationXML direction changes for {fdsn}")
                direction = observed_direction
            if direction is None:
                raise StageTwoError(f"reference stream {fdsn} has no direction row")
            result[fdsn] = ReferenceStream(
                values=all_values,
                direction_zne=direction,
                warnings=all_warnings,
            )
    return result


def _station_reference_canonical(
    timestamps: list[int],
    stream_ids: list[str],
    reference: dict[str, ReferenceStream],
) -> tuple[dict[str, dict[int, float]], list[int]]:
    if len(stream_ids) != 3:
        raise StageTwoError("canonical reference requires exactly three streams")
    rows = np.asarray(
        [reference[fdsn].direction_zne for fdsn in stream_ids], dtype=np.float64
    )
    determinant = float(np.linalg.det(rows))
    if not math.isfinite(determinant) or abs(determinant) <= 1.0e-12:
        raise StageTwoError("StationXML direction matrix is singular")
    axes: dict[str, dict[int, float]] = {"z_up": {}, "north": {}, "east": {}}
    missing: list[int] = []
    for timestamp in timestamps:
        if any(timestamp not in reference[fdsn].values for fdsn in stream_ids):
            missing.append(timestamp)
            continue
        sensor = np.asarray(
            [reference[fdsn].values[timestamp] for fdsn in stream_ids],
            dtype=np.float64,
        )
        canonical = np.linalg.solve(rows, sensor)
        axes["z_up"][timestamp] = float(canonical[0])
        axes["north"][timestamp] = float(canonical[1])
        axes["east"][timestamp] = float(canonical[2])
    return axes, missing


def _metric_or_insufficient(
    production: dict[int, float],
    reference: dict[int, float],
    timestamps: list[int],
    *,
    missing_reason: str = "missing_timestamp_join",
) -> tuple[NaturalMetric, int]:
    joined = [timestamp for timestamp in timestamps if timestamp in reference]
    missing = len(timestamps) - len(joined)
    if not joined:
        metric = NaturalMetric(
            compared_samples=0,
            reference_rms=0.0,
            production_rms=0.0,
            normalized_rmse=None,
            rms_ratio=None,
            reference_absolute_peak=0.0,
            production_absolute_peak=0.0,
            absolute_peak_ratio=None,
            zero_lag_pearson=None,
            normalized_cross_correlation_by_lag={},
            best_lag=None,
            verdict="insufficient_evidence",
            failures=[missing_reason],
        )
        return metric, missing
    metric = natural_metric(
        np.asarray([production[timestamp] for timestamp in joined], dtype=np.float64),
        np.asarray([reference[timestamp] for timestamp in joined], dtype=np.float64),
    )
    if missing:
        metric = NaturalMetric(
            **{
                **asdict(metric),
                "verdict": "insufficient_evidence",
                "failures": [*metric.failures, missing_reason],
            }
        )
    return metric, missing


def natural_comparisons(
    configuration: JsonObject,
    production: dict[str, ProductionStation],
    reference: dict[str, ReferenceStream],
    *,
    missing_reason: str = "missing_timestamp_join",
    missing_count_field: str = "missing_exact_timestamps",
) -> tuple[JsonObject, dict[str, dict[str, dict[int, float]]]]:
    """Compare all six channels and both canonical station products."""
    results: JsonObject = {}
    canonical_reference_by_station: dict[str, dict[str, dict[int, float]]] = {}
    for station_value in _array(configuration.get("stations"), "configured stations"):
        station = _object(station_value, "configured station")
        station_id = _string(station.get("station_id"), "station ID")
        state = production.get(station_id)
        if state is None:
            raise StageTwoError(f"production data omit station {station_id}")
        stream_ids = [
            _string(_object(value, "configured stream").get("fdsn"), "stream FDSN")
            for value in _array(station.get("streams"), "configured streams")
        ]
        if any(fdsn not in reference for fdsn in stream_ids):
            raise StageTwoError(f"reference data omit a {station_id} stream")
        channel_results: JsonObject = {}
        station_failures: list[str] = []
        for fdsn in stream_ids:
            metric, missing = _metric_or_insufficient(
                state.channels[fdsn],
                reference[fdsn].values,
                state.timestamps,
                missing_reason=missing_reason,
            )
            channel_results[fdsn] = {
                **asdict(metric),
                missing_count_field: missing,
            }
            if metric.verdict != "pass":
                station_failures.append(fdsn)
        canonical_reference, canonical_missing = _station_reference_canonical(
            state.timestamps, stream_ids, reference
        )
        canonical_reference_by_station[station_id] = canonical_reference
        axis_results: JsonObject = {}
        joined = [
            timestamp
            for timestamp in state.timestamps
            if all(
                timestamp in canonical_reference[axis] for axis in canonical_reference
            )
        ]
        for axis in ("z_up", "north", "east"):
            metric, missing = _metric_or_insufficient(
                state.canonical[axis],
                canonical_reference[axis],
                state.timestamps,
                missing_reason=missing_reason,
            )
            axis_results[axis] = {
                **asdict(metric),
                missing_count_field: missing,
            }
            if metric.verdict != "pass":
                station_failures.append(f"canonical_{axis}")
        if joined:
            production_vectors = np.asarray(
                [
                    [
                        state.canonical[axis][timestamp]
                        for axis in ("z_up", "north", "east")
                    ]
                    for timestamp in joined
                ],
                dtype=np.float64,
            )
            reference_vectors = np.asarray(
                [
                    [
                        canonical_reference[axis][timestamp]
                        for axis in ("z_up", "north", "east")
                    ]
                    for timestamp in joined
                ],
                dtype=np.float64,
            )
            aggregate = natural_vector_metric(production_vectors, reference_vectors)
            aggregate_value = {
                **asdict(aggregate),
                "compared_samples": len(joined),
                "scalar_components_compared": int(production_vectors.size),
                missing_count_field: len(canonical_missing),
            }
            if canonical_missing:
                aggregate_value["verdict"] = "insufficient_evidence"
                aggregate_value["failures"] = [
                    *cast(list[str], aggregate_value["failures"]),
                    missing_reason,
                ]
        else:
            aggregate_value = {
                "compared_samples": 0,
                "scalar_components_compared": 0,
                missing_count_field: len(state.timestamps),
                "verdict": "insufficient_evidence",
                "failures": [missing_reason],
            }
        if aggregate_value["verdict"] != "pass":
            station_failures.append("canonical_station_output")
        station_verdict = (
            "pass"
            if not station_failures and len(state.timestamps) >= NATURAL_SAMPLE_FLOOR
            else "insufficient_evidence"
            if any(
                result.get("verdict") == "insufficient_evidence"
                for result in [
                    *channel_results.values(),
                    *axis_results.values(),
                    aggregate_value,
                ]
            )
            else "fail"
        )
        results[station_id] = {
            "candidate_samples": len(state.timestamps),
            "frozen_candidate_sample_floor": NATURAL_SAMPLE_FLOOR,
            "channels": channel_results,
            "canonical_axes": axis_results,
            "canonical_station_output": aggregate_value,
            "reference_warnings": {
                fdsn: reference[fdsn].warnings for fdsn in stream_ids
            },
            "failures": station_failures,
            "verdict": station_verdict,
        }
    return results, canonical_reference_by_station


def response_comparisons(
    production_export: JsonObject,
    configuration: JsonObject,
    receipt: JsonObject,
    object_root: Path,
) -> JsonObject:
    """Run all six exact ObsPy/evalresp response-grid comparisons."""
    receipt_objects = _receipt_objects(receipt)
    verified: set[str] = set()
    first_interval = _object(
        _array(configuration.get("intervals"), "configured intervals")[0],
        "first interval",
    )
    observation = str(
        UTCDateTime(
            ns=_integer(first_interval.get("start_unix_nanos"), "interval start")
        )
    )
    results: JsonObject = {}
    for station_value in _array(configuration.get("stations"), "configured stations"):
        station = _object(station_value, "configured station")
        station_id = _string(station.get("station_id"), "station ID")
        stationxml_path = _verified_object_path(
            object_root,
            receipt_objects,
            _string(station.get("stationxml_key"), "StationXML key"),
            _string(station.get("stationxml_sha256"), "StationXML hash"),
            verified,
        )
        inventory = read_inventory(str(stationxml_path), format="STATIONXML")
        output_unit = "ACC" if station_id == "GSC" else "VEL"
        for stream_value in _array(station.get("streams"), "configured streams"):
            stream = _object(stream_value, "configured stream")
            fdsn = _string(stream.get("fdsn"), "stream FDSN")
            results[fdsn] = evaluate_response_grid(
                production_export, inventory, fdsn, observation, output_unit
            )
    return results


def _trimmed_vector_rms(
    station: ProductionStation,
    timestamps: list[int],
) -> float:
    magnitude_squared = np.asarray(
        [
            sum(
                station.canonical[axis][timestamp] ** 2
                for axis in ("z_up", "north", "east")
            )
            for timestamp in timestamps
        ],
        dtype=np.float64,
    )
    ordered = np.sort(magnitude_squared)
    trim = math.floor(ordered.size * 0.05)
    retained = ordered[trim : ordered.size - trim] if trim else ordered
    if retained.size == 0:
        raise StageTwoError("robust-RMS window has no retained values")
    return float(np.sqrt(np.mean(retained)))


def select_review_slices(
    criteria: JsonObject,
    configuration: JsonObject,
    production: dict[str, ProductionStation],
) -> JsonObject:
    """Select review slices without consulting production/reference disagreement."""
    review = _object(criteria.get("review_plan"), "review plan")
    non_catalog = {
        _string(value, "non-catalog interval ID")
        for value in _array(
            review.get("non_catalog_interval_ids"), "non-catalog intervals"
        )
    }
    contexts = [
        _object(value, "catalog context")
        for value in _array(review.get("catalog_contexts"), "catalog contexts")
    ]
    interval_bounds = {
        _string(
            _object(value, "configured interval").get("interval_id"), "interval ID"
        ): (
            _integer(
                _object(value, "configured interval").get("start_unix_nanos"),
                "interval start",
            ),
            _integer(
                _object(value, "configured interval").get("end_exclusive_unix_nanos"),
                "interval end",
            ),
        )
        for value in _array(configuration.get("intervals"), "configured intervals")
    }
    result: JsonObject = {}
    for station_id, station in production.items():
        windows: list[JsonObject] = []
        buckets: dict[tuple[str, int], list[int]] = {}
        for timestamp in station.timestamps:
            interval_id = station.interval_by_timestamp[timestamp]
            if interval_id not in non_catalog:
                continue
            minute = timestamp - timestamp % 60_000_000_000
            buckets.setdefault((interval_id, minute), []).append(timestamp)
        for (interval_id, start), timestamps in buckets.items():
            timestamps.sort()
            if (
                len(timestamps) == 3_000
                and timestamps[0] == start
                and timestamps[-1] == start + 59_980_000_000
            ):
                windows.append(
                    {
                        "interval_id": interval_id,
                        "start_unix_nanos": start,
                        "end_exclusive_unix_nanos": start + 60_000_000_000,
                        "robust_rms": _trimmed_vector_rms(station, timestamps),
                    }
                )
        windows.sort(
            key=lambda value: (
                float(value["robust_rms"]),
                int(value["start_unix_nanos"]),
            )
        )
        quiet_noisy = {
            "lowest_robust_rms": windows[0] if windows else None,
            "highest_robust_rms": windows[-1] if windows else None,
            "eligible_window_count": len(windows),
            "selection_identity": "five-percent-trimmed-vector-rms/1",
        }
        ranked_contexts = sorted(
            contexts,
            key=lambda context: (
                -_number(context.get("magnitude"), "catalog magnitude"),
                _number(
                    _object(
                        context.get("distance_km_by_station"), "context distances"
                    ).get(station_id),
                    "station context distance",
                ),
                _string(context.get("origin_utc"), "catalog origin"),
            ),
        )

        def event_slice(context: JsonObject, station_key: str) -> JsonObject:
            interval_id = _string(context.get("interval_id"), "context interval ID")
            if interval_id not in interval_bounds:
                raise StageTwoError(
                    f"catalog context names unknown interval {interval_id}"
                )
            start, end = interval_bounds[interval_id]
            return {
                "interval_id": interval_id,
                "event_id": _string(context.get("event_id"), "context event ID"),
                "origin_utc": _string(context.get("origin_utc"), "catalog origin"),
                "magnitude": _number(context.get("magnitude"), "catalog magnitude"),
                "distance_km": _number(
                    _object(
                        context.get("distance_km_by_station"), "context distances"
                    ).get(station_key),
                    "station context distance",
                ),
                "start_unix_nanos": start,
                "end_exclusive_unix_nanos": end,
            }

        primary_event_slices = [
            event_slice(context, station_id) for context in ranked_contexts[:2]
        ]
        all_event_slices = [event_slice(context, station_id) for context in contexts]
        continuity_slices: list[JsonObject] = []
        canonical_timestamps = set(station.canonical["z_up"])
        canonical_timestamps &= set(station.canonical["north"])
        canonical_timestamps &= set(station.canonical["east"])
        for reset in station.reset_windows:
            interval_id = _string(reset.get("interval_id"), "reset interval ID")
            if interval_id not in interval_bounds:
                raise StageTwoError(f"reset names unknown interval {interval_id}")
            start = _utc_nanos(reset.get("window_start_utc"), "reset window start")
            _, interval_end = interval_bounds[interval_id]
            recovery = min(
                (
                    timestamp
                    for timestamp in canonical_timestamps
                    if start <= timestamp < interval_end
                ),
                default=None,
            )
            review_end = min(
                interval_end,
                max(
                    start + 60_000_000_000,
                    (recovery + 60_000_000_000) if recovery is not None else start,
                ),
            )
            continuity_slices.append(
                {
                    **reset,
                    "start_unix_nanos": start,
                    "end_exclusive_unix_nanos": review_end,
                    "first_recovery_unix_nanos": recovery,
                    "recovery_status": (
                        "observed" if recovery is not None else "unavailable"
                    ),
                }
            )
        result[station_id] = {
            "quiet_noisy": quiet_noisy,
            "primary_catalog_contexts": primary_event_slices,
            "all_predeclared_catalog_contexts": all_event_slices,
            "continuity_resets": continuity_slices,
            "physical_review_status": "pending",
        }
    return result


def write_review_plots(
    diagnostic_directory: Path,
    selections: JsonObject,
    production: dict[str, ProductionStation],
    reference_streams_by_fdsn: dict[str, ReferenceStream],
    reference_canonical: dict[str, dict[str, dict[int, float]]],
    *,
    experiment_label: str = "EXP-0008",
    evaluator_identity: str = EVALUATOR_IDENTITY,
    missing_reason: str = "missing_timestamp_join",
) -> JsonObject:
    """Atomically publish private review aids selected without disagreement."""
    _require_private_path(diagnostic_directory, "diagnostic directory", existing=False)
    if diagnostic_directory.exists():
        raise StageTwoError("diagnostic directory must be new and no-clobber")
    diagnostic_directory.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(
        tempfile.mkdtemp(prefix=".stage-two-review-", dir=diagnostic_directory.parent)
    )
    try:
        result = _write_review_plots_in_directory(
            staging,
            selections,
            production,
            reference_streams_by_fdsn,
            reference_canonical,
            experiment_label=experiment_label,
            evaluator_identity=evaluator_identity,
            missing_reason=missing_reason,
        )
        if diagnostic_directory.exists():
            raise StageTwoError("diagnostic directory must remain no-clobber")
        os.rename(staging, diagnostic_directory)
        return result
    except BaseException:
        shutil.rmtree(staging, ignore_errors=True)
        raise


def _write_review_plots_in_directory(
    diagnostic_directory: Path,
    selections: JsonObject,
    production: dict[str, ProductionStation],
    reference_streams_by_fdsn: dict[str, ReferenceStream],
    reference_canonical: dict[str, dict[str, dict[int, float]]],
    *,
    experiment_label: str = "EXP-0008",
    evaluator_identity: str = EVALUATOR_IDENTITY,
    missing_reason: str = "missing_timestamp_join",
) -> JsonObject:
    import matplotlib

    matplotlib.use("Agg")
    import matplotlib.pyplot as plt

    artifacts: JsonObject = {}
    total_bytes = 0
    for station_id, selection_value in selections.items():
        selection = _object(selection_value, "station review selection")
        slices: list[tuple[str, JsonObject]] = []
        quiet_noisy = _object(selection.get("quiet_noisy"), "quiet/noisy selection")
        for name in ("lowest_robust_rms", "highest_robust_rms"):
            value = quiet_noisy.get(name)
            if value is not None:
                slices.append((name, _object(value, name)))
        for index, value in enumerate(
            _array(
                selection.get("all_predeclared_catalog_contexts"),
                "catalog review contexts",
            )
        ):
            slices.append((f"catalog_{index + 1}", _object(value, "catalog context")))
        for index, value in enumerate(
            _array(selection.get("continuity_resets"), "continuity resets")
        ):
            slices.append((f"reset_{index + 1}", _object(value, "continuity reset")))
        station_artifacts = []
        state = production[station_id]
        if state.unit is None or state.instrument_residual_delay_seconds is None:
            raise StageTwoError(f"review physical basis is absent for {station_id}")
        station_unit = state.unit
        residual_delay_seconds = state.instrument_residual_delay_seconds
        reference = reference_canonical[station_id]
        for label, slice_value in slices:
            start = _integer(slice_value.get("start_unix_nanos"), "review slice start")
            end = _integer(
                slice_value.get("end_exclusive_unix_nanos"), "review slice end"
            )
            canonical_timestamps = [
                timestamp
                for timestamp in state.canonical["z_up"]
                if start <= timestamp < end
                and timestamp in state.canonical["north"]
                and timestamp in state.canonical["east"]
                and all(timestamp in reference[axis] for axis in reference)
            ]
            canonical_timestamps.sort()
            stream_ids = sorted(state.channels)
            if len(stream_ids) != 3:
                raise StageTwoError(
                    f"review station {station_id} does not retain three streams"
                )
            channel_timestamps: dict[str, list[int]] = {}
            for fdsn in stream_ids:
                reference_stream = reference_streams_by_fdsn.get(fdsn)
                if reference_stream is None:
                    raise StageTwoError(f"review reference is absent for {fdsn}")
                channel_timestamps[fdsn] = sorted(
                    timestamp
                    for timestamp in state.channels[fdsn]
                    if start <= timestamp < end and timestamp in reference_stream.values
                )
            if not canonical_timestamps and not any(channel_timestamps.values()):
                station_artifacts.append(
                    {
                        "selection": label,
                        "interval_id": slice_value.get("interval_id"),
                        "status": "unavailable_no_matched_production_reference_samples",
                    }
                )
                continue
            figure, axes = plt.subplots(6, 1, figsize=(12, 13), sharex=True)
            channel_metrics: JsonObject = {}
            for axis_plot, fdsn in zip(axes[:3], stream_ids, strict=True):
                timestamps = channel_timestamps[fdsn]
                reference_stream = reference_streams_by_fdsn[fdsn]
                if timestamps:
                    seconds = (np.asarray(timestamps, dtype=np.float64) - start) / 1.0e9
                    production_values = np.asarray(
                        [state.channels[fdsn][timestamp] for timestamp in timestamps],
                        dtype=np.float64,
                    )
                    reference_values = np.asarray(
                        [
                            reference_stream.values[timestamp]
                            for timestamp in timestamps
                        ],
                        dtype=np.float64,
                    )
                    axis_plot.plot(
                        seconds,
                        production_values,
                        linewidth=0.8,
                        label="production resampled",
                    )
                    axis_plot.plot(
                        seconds,
                        reference_values,
                        linewidth=0.7,
                        alpha=0.8,
                        label="ObsPy/SciPy reference",
                    )
                    channel_metrics[fdsn] = asdict(
                        natural_metric(production_values, reference_values)
                    )
                else:
                    channel_metrics[fdsn] = {
                        "verdict": "insufficient_evidence",
                        "failures": [missing_reason],
                        "compared_samples": 0,
                    }
                axis_plot.set_ylabel(fdsn)
                axis_plot.grid(alpha=0.2)
            canonical_production = np.asarray(
                [
                    [
                        state.canonical[axis][timestamp]
                        for axis in ("z_up", "north", "east")
                    ]
                    for timestamp in canonical_timestamps
                ],
                dtype=np.float64,
            ).reshape((-1, 3))
            canonical_reference_values = np.asarray(
                [
                    [reference[axis][timestamp] for axis in ("z_up", "north", "east")]
                    for timestamp in canonical_timestamps
                ],
                dtype=np.float64,
            ).reshape((-1, 3))
            for axis_plot, axis_name, component_index in zip(
                axes[3:], ("z_up", "north", "east"), range(3), strict=True
            ):
                seconds = (
                    np.asarray(canonical_timestamps, dtype=np.float64) - start
                ) / 1.0e9
                axis_plot.plot(
                    seconds,
                    canonical_production[:, component_index],
                    linewidth=0.8,
                    label="production canonical",
                )
                axis_plot.plot(
                    seconds,
                    canonical_reference_values[:, component_index],
                    linewidth=0.7,
                    alpha=0.8,
                    label="ObsPy/SciPy reference",
                )
                axis_plot.set_ylabel(axis_name)
                axis_plot.grid(alpha=0.2)
            recovery_value = slice_value.get("first_recovery_unix_nanos")
            if recovery_value is not None:
                recovery_seconds = (
                    _integer(recovery_value, "first recovery timestamp") - start
                ) / 1.0e9
                for axis_plot in axes:
                    axis_plot.axvline(
                        recovery_seconds,
                        color="black",
                        linestyle="--",
                        linewidth=0.7,
                        label="first recovery",
                    )
            axes[0].legend(loc="upper right")
            axes[-1].set_xlabel("seconds from slice start")
            figure.suptitle(
                f"{experiment_label} {station_id} {label} — {station_unit}; "
                f"residual delay {residual_delay_seconds:.9f} s; "
                "review aid only"
            )
            figure.tight_layout()
            filename = f"{station_id}-{label}.png"
            path = diagnostic_directory / filename
            if path.exists():
                raise StageTwoError("diagnostic plot target unexpectedly exists")
            figure.savefig(path, dpi=140, metadata={"Software": evaluator_identity})
            plt.close(figure)
            size = path.stat().st_size
            total_bytes += size
            if total_bytes > MAX_OUTPUT_BYTES:
                raise StageTwoError("private diagnostic plots exceed the Stage-2 cap")
            station_artifacts.append(
                {
                    "selection": label,
                    "interval_id": slice_value.get("interval_id"),
                    "status": "written_private_review_aid",
                    "production_unit": station_unit,
                    "instrument_residual_delay_seconds": residual_delay_seconds,
                    "candidate_valid_samples_in_slice": sum(
                        1 for timestamp in state.timestamps if start <= timestamp < end
                    ),
                    "canonical_matched_samples": len(canonical_timestamps),
                    "channel_metrics": channel_metrics,
                    "canonical_vector_metric": (
                        asdict(
                            natural_vector_metric(
                                canonical_production, canonical_reference_values
                            )
                        )
                        if canonical_timestamps
                        else {
                            "verdict": "insufficient_evidence",
                            "failures": [missing_reason],
                            "compared_samples": 0,
                        }
                    ),
                    "raw_provider_values_in_plot": False,
                    "raw_count_lineage": "hash-bound Stage-1 interval summary",
                    "sha256": _sha256_bytes(path.read_bytes()),
                    "bytes": size,
                    "physical_review": "pending",
                }
            )
        artifacts[station_id] = station_artifacts
    return {"artifacts_by_station": artifacts, "total_private_plot_bytes": total_bytes}


def _validate_lineage(
    production: JsonObject,
    configuration: JsonObject,
    configuration_sha256: str,
    receipt: JsonObject,
    receipt_sha256: str,
    evaluation: JsonObject,
    evaluation_sha256: str,
) -> None:
    if (
        production.get("schema_version") != PRODUCTION_SCHEMA
        or production.get("exporter_identity") != PRODUCTION_EXPORTER_IDENTITY
        or production.get("evidence_class") != EVIDENCE_CLASS
        or production.get("configuration_schema") != CONFIGURATION_SCHEMA
        or production.get("stage_one_evaluation_schema") != STAGE_ONE_EVALUATION_SCHEMA
        or production.get("stage_one_evaluator_identity")
        != STAGE_ONE_EVALUATOR_IDENTITY
    ):
        raise StageTwoError("production export identity is unsupported")
    if (
        production.get("configuration_sha256") != configuration_sha256
        or production.get("stage_one_evaluation_sha256") != evaluation_sha256
    ):
        raise StageTwoError("production export hash lineage disagrees")
    if production.get("stage_two_authorized") is not True:
        raise StageTwoError("production export is not Stage-2 authorized")
    if (
        configuration.get("schema_version") != CONFIGURATION_SCHEMA
        or configuration.get("runner_identity")
        != "eew-core/event-rich-coverage-watermark-gate-a-replay/1"
        or configuration.get("result_schema") != "eew.gate-a-event-rich-stage-1/1"
        or configuration.get("evidence_class") != EVIDENCE_CLASS
        or _integer(
            configuration.get("native_sample_rate_hz"), "configured native rate"
        )
        != 100
        or _integer(
            configuration.get("target_sample_rate_hz"), "configured target rate"
        )
        != 50
        or _integer(
            configuration.get("candidate_valid_sample_floor_per_station"),
            "configured candidate floor",
        )
        != NATURAL_SAMPLE_FLOOR
        or configuration.get("frozen_edge_rule") != EDGE_RULE
        or _integer(configuration.get("maximum_result_bytes"), "configured result cap")
        != 16 * 1_048_576
    ):
        raise StageTwoError("event-rich configuration convention changed")
    configured_claims = _object(
        configuration.get("claim_limits"), "configured claim limits"
    )
    if not configured_claims or any(
        _boolean(value, f"configured claim {name}")
        for name, value in configured_claims.items()
    ):
        raise StageTwoError("event-rich configuration enables or omits claim limits")
    stations = [
        _object(value, "configured station")
        for value in _array(configuration.get("stations"), "configured stations")
    ]
    station_ids = [
        _string(station.get("station_id"), "configured station ID")
        for station in stations
    ]
    if station_ids != ["GSC", "PASC"]:
        raise StageTwoError("Stage 2 requires the exact GSC/PASC station order")
    stream_ids = [
        _string(_object(stream, "configured stream").get("fdsn"), "stream FDSN")
        for station in stations
        for stream in _array(station.get("streams"), "configured streams")
    ]
    if len(stream_ids) != 6 or len(set(stream_ids)) != 6:
        raise StageTwoError("Stage 2 requires six unique configured streams")
    intervals = [
        _object(value, "configured interval")
        for value in _array(configuration.get("intervals"), "configured intervals")
    ]
    interval_ids = [
        _string(interval.get("interval_id"), "configured interval ID")
        for interval in intervals
    ]
    if len(interval_ids) != 5 or len(set(interval_ids)) != 5:
        raise StageTwoError("Stage 2 requires five unique configured intervals")
    required_runs = [
        _object(value, "configured run")
        for value in _array(configuration.get("required_runs"), "configured runs")
    ]
    run_orders = {
        _string(run.get("run_id"), "configured run ID"): [
            _string(value, "configured run station")
            for value in _array(run.get("station_order"), "configured station order")
        ]
        for run in required_runs
    }
    expected_run_orders = {
        "GSC_isolated": ["GSC"],
        "PASC_isolated": ["PASC"],
        "GSC_then_PASC": ["GSC", "PASC"],
        "PASC_then_GSC": ["PASC", "GSC"],
    }
    if run_orders != expected_run_orders:
        raise StageTwoError("Stage 2 required-run configuration changed")
    corpus = _object(configuration.get("corpus"), "configured corpus")
    if corpus.get("acquisition_receipt_sha256") != receipt_sha256:
        raise StageTwoError("configuration receipt hash disagrees")
    if (
        receipt.get("schema_version") != corpus.get("acquisition_receipt_schema")
        or receipt.get("plan_id") != corpus.get("plan_id")
        or receipt.get("manifest_sha256") != corpus.get("manifest_sha256")
    ):
        raise StageTwoError("receipt identity disagrees with configuration")
    production_corpus = _object(production.get("corpus"), "production corpus")
    for field in (
        "acquisition_receipt_schema",
        "acquisition_receipt_sha256",
        "manifest_sha256",
        "plan_id",
    ):
        if production_corpus.get(field) != corpus.get(field):
            raise StageTwoError(f"production corpus {field} disagrees")
    if (
        production_corpus.get("object_payloads_retained") is not True
        or production_corpus.get("payloads_public_redistribution_authorized")
        is not False
    ):
        raise StageTwoError("production corpus retention boundary changed")
    if (
        evaluation.get("schema_version") != STAGE_ONE_EVALUATION_SCHEMA
        or evaluation.get("evaluator_identity") != STAGE_ONE_EVALUATOR_IDENTITY
        or evaluation.get("evidence_class") != EVIDENCE_CLASS
        or evaluation.get("configuration_sha256") != configuration_sha256
        or evaluation.get("warning_capability") is not False
        or evaluation.get("scientific_gate_c1")
        != "unchanged_insufficient_evidence_until_registered_stage_2"
    ):
        raise StageTwoError("Stage-1 evaluation identity is unsupported")
    for field in (
        "required_runs_present",
        "combined_station_order_schedule_equal",
        "combined_station_order_decision_equal",
        "all_registered_stage_one_invariants_pass",
        "both_exact_stations_meet_floor",
        "stage_two_authorized",
    ):
        if evaluation.get(field) is not True:
            raise StageTwoError(f"Stage-1 evaluation does not establish {field}")
    evaluation_summary = _sha256(
        evaluation.get("deterministic_summary_sha256"),
        "Stage-1 deterministic summary",
    )
    if (
        production.get("stage_one_evaluation_deterministic_summary_sha256")
        != evaluation_summary
    ):
        raise StageTwoError("production export binds the wrong Stage-1 summary")
    result_hashes = _object(
        evaluation.get("input_result_sha256_by_run"), "Stage-1 input result hashes"
    )
    if set(result_hashes) != set(expected_run_orders):
        raise StageTwoError("Stage-1 result-hash lineage is incomplete")
    for run_id, value in result_hashes.items():
        _sha256(value, f"Stage-1 result hash {run_id}")
    equalities = _object(
        evaluation.get("station_equalities"), "Stage-1 station equalities"
    )
    if set(equalities) != set(station_ids):
        raise StageTwoError("Stage-1 station equalities are incomplete")
    equality_fields = (
        "isolated_and_first_combined_station_summary_equal",
        "isolated_and_second_combined_station_summary_equal",
        "isolated_and_first_combined_replay_group_equal",
        "isolated_and_second_combined_replay_group_equal",
        "isolated_and_first_combined_scientific_output_equal",
        "isolated_and_second_combined_scientific_output_equal",
        "candidate_floor_met",
        "all_required_equalities_pass",
    )
    for station_id, value in equalities.items():
        equality = _object(value, f"Stage-1 equality {station_id}")
        if any(equality.get(field) is not True for field in equality_fields):
            raise StageTwoError(f"Stage-1 equality is incomplete for {station_id}")
    if (
        production.get("native_sample_rate_hz") != 100
        or production.get("target_sample_rate_hz") != 50
        or production.get("frozen_edge_rule") != EDGE_RULE
        or production.get("run_id") != "GSC_then_PASC"
        or production.get("run_station_order") != ["GSC", "PASC"]
    ):
        raise StageTwoError("production execution convention changed")
    production_intervals = [
        _string(_object(value, "production interval").get("interval_id"), "interval ID")
        for value in _array(production.get("intervals"), "production intervals")
    ]
    if production_intervals != interval_ids:
        raise StageTwoError("production interval order or membership changed")
    design_ids = {
        _string(_object(value, "stream design").get("fdsn"), "design FDSN")
        for value in _array(production.get("stream_designs"), "stream designs")
    }
    grid_ids = {
        _string(_object(value, "response grid").get("fdsn"), "grid FDSN")
        for value in _array(
            production.get("instrument_response_grids"), "response grids"
        )
    }
    if design_ids != set(stream_ids) or grid_ids != set(stream_ids):
        raise StageTwoError("production stream design or response-grid set changed")
    production_claims = _object(production.get("claim_limits"), "production claims")
    expected_production_claims = {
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
    if production_claims != expected_production_claims:
        raise StageTwoError("production claim boundary changed")


def _scientific_verdict(response: JsonObject, natural: JsonObject) -> str:
    response_verdicts = [
        _string(_object(value, "response result").get("verdict"), "response verdict")
        for value in response.values()
    ]
    natural_verdicts = [
        _string(_object(value, "natural result").get("verdict"), "natural verdict")
        for value in natural.values()
    ]
    if "fail" in response_verdicts or "fail" in natural_verdicts:
        return "fail"
    if (
        "insufficient_evidence" in response_verdicts
        or "insufficient_evidence" in natural_verdicts
    ):
        return "insufficient_evidence"
    return "pass"


def _sanitize_result(value: Any) -> None:
    if isinstance(value, dict):
        for key, child in value.items():
            lowered = str(key).lower()
            if (
                lowered.endswith("_path")
                or lowered.endswith("_root")
                or lowered
                in {
                    "samples",
                    "values",
                    "raw_document",
                    "raw_record",
                }
            ):
                raise StageTwoError(
                    f"aggregate Stage-2 result contains forbidden field {key}"
                )
            _sanitize_result(child)
    elif isinstance(value, list):
        for child in value:
            _sanitize_result(child)
    elif isinstance(value, str):
        lowered = value.lower()
        tokens = (token.strip("\"'()[]{}<>,;") for token in value.split())
        if lowered.startswith("file:") or any(
            PureWindowsPath(token).is_absolute() or PurePosixPath(token).is_absolute()
            for token in tokens
        ):
            raise StageTwoError("aggregate Stage-2 result contains a local path")
    elif isinstance(value, float) and not math.isfinite(value):
        raise StageTwoError("aggregate Stage-2 result contains a non-finite number")


def _encode_result_with_budget(
    result: JsonObject,
    production_export_bytes: int,
    private_plot_bytes: int,
    *,
    deterministic_hash_domain: bytes = b"eew-gate-a-stage-2-evaluation-v7\0",
) -> bytes:
    if production_export_bytes <= 0 or private_plot_bytes < 0:
        raise StageTwoError("Stage-2 artifact sizes are invalid")
    budget: JsonObject = {
        "production_export_bytes": production_export_bytes,
        "private_review_plot_bytes": private_plot_bytes,
        "aggregate_result_bytes": 0,
        "total_stage_two_artifact_bytes": 0,
        "maximum_stage_two_artifact_bytes": MAX_OUTPUT_BYTES,
    }
    result["private_artifact_budget"] = budget
    result["deterministic_summary_sha256"] = "0" * 64
    for _ in range(8):
        encoded = (
            json.dumps(result, indent=2, sort_keys=True, allow_nan=False).encode()
            + b"\n"
        )
        result_bytes = len(encoded)
        total = production_export_bytes + private_plot_bytes + result_bytes
        if (
            budget["aggregate_result_bytes"] == result_bytes
            and budget["total_stage_two_artifact_bytes"] == total
        ):
            break
        budget["aggregate_result_bytes"] = result_bytes
        budget["total_stage_two_artifact_bytes"] = total
    else:
        raise StageTwoError("Stage-2 artifact-size accounting did not converge")
    if total > MAX_OUTPUT_BYTES:
        raise StageTwoError("combined Stage-2 private artifacts exceed their cap")
    result.pop("deterministic_summary_sha256")
    canonical = json.dumps(
        result, sort_keys=True, separators=(",", ":"), allow_nan=False
    ).encode()
    result["deterministic_summary_sha256"] = _sha256_bytes(
        deterministic_hash_domain + canonical
    )
    _sanitize_result(result)
    encoded = (
        json.dumps(result, indent=2, sort_keys=True, allow_nan=False).encode() + b"\n"
    )
    if (
        len(encoded) != budget["aggregate_result_bytes"]
        or production_export_bytes + private_plot_bytes + len(encoded)
        != budget["total_stage_two_artifact_bytes"]
    ):
        raise StageTwoError("Stage-2 artifact-size accounting changed after hashing")
    return encoded


def run(args: argparse.Namespace) -> JsonObject:
    """Execute the frozen comparison and return its aggregate result."""
    object_root = _absolute_argument_path(args.object_root, "object root")
    receipt_path = _absolute_argument_path(args.receipt, "receipt")
    configuration_path = _absolute_argument_path(args.configuration, "configuration")
    evaluation_path = _absolute_argument_path(
        args.stage_one_evaluation, "Stage-1 evaluation"
    )
    production_path = _absolute_argument_path(
        args.production_export, "production export"
    )
    criteria_path = _absolute_argument_path(args.criteria, "Stage-2 criteria")
    output_path = _absolute_argument_path(args.output, "Stage-2 output")
    diagnostic_directory = _absolute_argument_path(
        args.diagnostic_directory, "Stage-2 diagnostic directory"
    )
    _require_private_path(object_root, "object root", existing=True)
    _require_private_path(receipt_path, "receipt", existing=True)
    _require_private_path(evaluation_path, "Stage-1 evaluation", existing=True)
    _require_private_path(production_path, "production export", existing=True)
    _require_private_path(output_path, "Stage-2 output", existing=False)
    _require_private_path(
        diagnostic_directory, "Stage-2 diagnostic directory", existing=False
    )
    if output_path.exists():
        raise StageTwoError("Stage-2 output must be new and no-clobber")
    if diagnostic_directory.exists():
        raise StageTwoError("Stage-2 diagnostic directory must be new and no-clobber")
    configuration = _read_bound_json(
        configuration_path, args.configuration_sha256, "configuration"
    )
    receipt = _read_bound_json(receipt_path, args.receipt_sha256, "receipt")
    evaluation = _read_bound_json(
        evaluation_path, args.stage_one_evaluation_sha256, "Stage-1 evaluation"
    )
    production_export = _read_bound_json(
        production_path, args.production_export_sha256, "production export"
    )
    criteria = _read_bound_json(criteria_path, args.criteria_sha256, "Stage-2 criteria")
    validate_criteria(criteria)
    _validate_lineage(
        production_export,
        configuration,
        args.configuration_sha256,
        receipt,
        args.receipt_sha256,
        evaluation,
        args.stage_one_evaluation_sha256,
    )
    for design_value in _array(
        production_export.get("stream_designs"), "stream designs"
    ):
        _validate_stream_design(_object(design_value, "stream design"))
    versions = _runtime_versions()
    production = production_station_data(production_export, configuration)
    reference = reference_streams(
        production_export, configuration, receipt, object_root, production
    )
    response = response_comparisons(
        production_export, configuration, receipt, object_root
    )
    natural, canonical_reference = natural_comparisons(
        configuration, production, reference
    )
    review = select_review_slices(criteria, configuration, production)
    plots = write_review_plots(
        diagnostic_directory,
        review,
        production,
        reference,
        canonical_reference,
    )
    try:
        numerical_verdict = _scientific_verdict(response, natural)
        scientific_gate_c1 = (
            "fail_stage_two_numerical_threshold"
            if numerical_verdict == "fail"
            else "insufficient_evidence_stage_two_numerical"
            if numerical_verdict == "insufficient_evidence"
            else "insufficient_evidence_pending_physical_review"
        )
        result: JsonObject = {
            "schema_version": RESULT_SCHEMA,
            "evaluator_identity": EVALUATOR_IDENTITY,
            "evidence_class": EVIDENCE_CLASS,
            "qualification": (
                "registered offline response and natural-record comparison; "
                "no detector accuracy, latency, warning, protected, or "
                "operational qualification"
            ),
            "input_sha256": {
                "configuration": args.configuration_sha256,
                "receipt": args.receipt_sha256,
                "stage_one_evaluation": args.stage_one_evaluation_sha256,
                "production_export": args.production_export_sha256,
                "criteria": args.criteria_sha256,
            },
            "runtime": {
                **versions,
                "platform": platform.platform(),
                "network_access_used": False,
            },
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
            },
        }
        private_plot_bytes = _integer(
            plots.get("total_private_plot_bytes"), "private plot bytes"
        )
        encoded = _encode_result_with_budget(
            result, production_path.stat().st_size, private_plot_bytes
        )
        _atomic_write_new(output_path, encoded)
    except BaseException:
        shutil.rmtree(diagnostic_directory, ignore_errors=True)
        raise
    return result


def build_parser() -> argparse.ArgumentParser:
    """Build the strict hash-bound Stage-2 command line."""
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
    parser.add_argument("--diagnostic-directory", required=True)
    parser.add_argument("--output", required=True)
    return parser


def main() -> int:
    """CLI entry point."""
    try:
        result = run(build_parser().parse_args())
    except (OSError, StageTwoError, ValueError) as error:
        print(f"Stage-2 comparison failed: {error}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "schema_version": result["schema_version"],
                "stage_two_numerical_verdict": result["stage_two_numerical_verdict"],
                "scientific_gate_c1": result["scientific_gate_c1"],
                "deterministic_summary_sha256": result["deterministic_summary_sha256"],
            },
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
