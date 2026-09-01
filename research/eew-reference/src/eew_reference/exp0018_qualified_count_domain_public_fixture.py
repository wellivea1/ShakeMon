"""Independent public verifier for the EXP-0018 qualified-count fixture.

The verifier opens admitted integers and StationXML first, independently
designs and executes the frozen SciPy filter, freezes those values, and only
then opens the Rust candidate-value artifact. The fixture is project-authored
engineering evidence, not a natural-waveform or detector-performance result.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import struct
import sys
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Any, Final

import numpy as np
import numpy.typing as npt
from obspy import UTCDateTime, read, read_inventory  # type: ignore[import-untyped]
from scipy import signal  # type: ignore[import-untyped]

from . import gate_a_record_reference as record
from . import gate_a_stage_two as legacy

JsonObject = dict[str, Any]
FloatArray = npt.NDArray[np.float64]

MANIFEST_SCHEMA: Final = "eew.exp0018-qualified-count-domain-public-fixture/1"
GENERATOR_IDENTITY: Final = "eew-xtask/exp0018-qualified-count-domain-public-fixture/1"
ADMITTED_SCHEMA: Final = "eew.exp0018-qualified-count-domain-admitted-integers/1"
CANDIDATE_SCHEMA: Final = "eew.exp0018-qualified-count-domain-candidate-values/1"
ADMITTED_IDENTITY: Final = (
    "eew-xtask/exp0018-qualified-count-domain-admitted-integers/1"
)
CANDIDATE_IDENTITY: Final = (
    "eew-xtask/exp0018-qualified-count-domain-candidate-values/1"
)
EVALUATION_SCHEMA: Final = (
    "eew.exp0018-qualified-count-domain-public-fixture-evaluation/1"
)
EVALUATOR_IDENTITY: Final = (
    "eew-reference/exp0018-qualified-count-domain-public-fixture-evaluation/1"
)
REGISTRATION_SHA256: Final = (
    "ba15e7a1306cdc84acd135bdfa719c0b33eb527b2c0d1ad2086f75eb0f3df664"
)
EVIDENCE_CLASS: Final = "registered_project_authored_synthetic_fault_injection"
MANIFEST_HASH_DOMAIN: Final = b"eew-exp0018-qualified-count-public-fixture-v1\0"
INPUT_HASH_DOMAIN: Final = b"eew-exp0018-qualified-count-input-bits-v1\0"
OUTPUT_HASH_DOMAIN: Final = b"eew-exp0018-qualified-count-output-bits-v1\0"
REFERENCE_FREEZE_HASH_DOMAIN: Final = b"eew-exp0018-public-reference-freeze-v1\0"
SAMPLE_RATE_HZ: Final = 100.0
SAMPLE_PERIOD_NANOS: Final = 10_000_000
WARMUP_SAMPLES: Final = 150
COEFFICIENT_TOLERANCE: Final = 5.0e-15
OUTPUT_ABSOLUTE_TOLERANCE: Final = 5.0e-9
OUTPUT_RELATIVE_TOLERANCE: Final = 5.0e-12
MAX_BUNDLE_BYTES: Final = 16 * 1_048_576
REQUIRED_PROFILES: Final = {
    "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d",
    "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766",
    "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
    "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b",
    "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35",
    "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13",
}
REQUIRED_STREAMS: Final = {"CI.GSC.--.HNZ", "CI.PASC.00.HHZ"}
EXPECTED_SCENARIOS: Final = {
    "profile_21da_gsc",
    "profile_6b91_pasc",
    "profile_85bb_samples4_gsc",
    "profile_85bb_samples200_pasc",
    "profile_8e93_gsc",
    "profile_9622_pasc",
    "profile_ebb1_gsc",
    "adjacent_epoch_gain_unit_reset",
    "analytic_constant",
    "analytic_impulse",
    "analytic_step",
    "analytic_multitone",
    "analytic_mixed_base",
    "analytic_mixed_scale2",
    "analytic_mixed_sign",
}


class PublicFixtureError(RuntimeError):
    """Fail-closed public fixture boundary."""


@dataclass(frozen=True)
class ReferenceRecord:
    """One independently filtered admitted-integer record."""

    scenario_id: str
    capture_record_id: str
    start_time_unix_nanos: int
    samples: npt.NDArray[np.int32]
    filtered: FloatArray
    profile_id: str
    metadata_epoch_sha256: str
    response_sha256: str
    declared_input_unit: str
    sensitivity_value: float
    sensitivity_frequency_hz: float


def _sha256_bytes(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def _rust_ordered_domain_hash(domain: bytes, value: object) -> str:
    encoded = json.dumps(
        value,
        ensure_ascii=False,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(domain + encoded).hexdigest()


def _bound_file(root: Path, relative: str, expected_sha256: str) -> bytes:
    path = PurePosixPath(relative)
    if (
        path.is_absolute()
        or not path.parts
        or any(part in {"", ".", ".."} for part in path.parts)
    ):
        raise PublicFixtureError("fixture contains an unsafe relative path")
    candidate = root.joinpath(*path.parts)
    if not candidate.is_file() or candidate.is_symlink():
        raise PublicFixtureError(f"fixture file {relative} is absent or linked")
    value = candidate.read_bytes()
    if _sha256_bytes(value) != expected_sha256:
        raise PublicFixtureError(f"fixture file {relative} hash disagrees")
    return value


def _validate_manifest(root: Path) -> tuple[JsonObject, dict[str, JsonObject]]:
    manifest_path = root / "manifest.json"
    if not root.is_absolute() or not root.is_dir() or root.is_symlink():
        raise PublicFixtureError("fixture root must be an absolute regular directory")
    if not manifest_path.is_file() or manifest_path.is_symlink():
        raise PublicFixtureError("fixture manifest is absent or linked")
    manifest_bytes = manifest_path.read_bytes()
    manifest = legacy._object(json.loads(manifest_bytes), "fixture manifest")
    legacy._require_exact_fields(
        manifest,
        {
            "schema_version",
            "generator_identity",
            "evidence_class",
            "exp0018_registration_sha256",
            "admitted_integer_file",
            "candidate_values_file",
            "files",
            "required_profile_ids",
            "required_streams",
            "reference_freeze_order",
            "maximum_bundle_bytes",
            "claim_limits",
            "deterministic_summary_sha256",
        },
        "fixture manifest",
    )
    if (
        manifest.get("schema_version") != MANIFEST_SCHEMA
        or manifest.get("generator_identity") != GENERATOR_IDENTITY
        or manifest.get("evidence_class") != EVIDENCE_CLASS
        or manifest.get("exp0018_registration_sha256") != REGISTRATION_SHA256
        or manifest.get("admitted_integer_file") != "admitted-integers.json"
        or manifest.get("candidate_values_file") != "candidate-values.json"
        or manifest.get("maximum_bundle_bytes") != MAX_BUNDLE_BYTES
        or set(legacy._array(manifest.get("required_profile_ids"), "profiles"))
        != REQUIRED_PROFILES
        or set(legacy._array(manifest.get("required_streams"), "streams"))
        != REQUIRED_STREAMS
        or manifest.get("reference_freeze_order")
        != [
            "open_admitted_integers_and_stationxml",
            "freeze_independent_scipy_topology_coefficients_and_values",
            "open_candidate_values",
        ]
    ):
        raise PublicFixtureError("fixture manifest identity changed")
    claims = legacy._object(manifest.get("claim_limits"), "claim limits")
    if not claims or any(value is not False for value in claims.values()):
        raise PublicFixtureError("fixture claim limits changed")
    core = dict(manifest)
    observed_summary = legacy._sha256(
        core.pop("deterministic_summary_sha256"), "manifest summary"
    )
    if _rust_ordered_domain_hash(MANIFEST_HASH_DOMAIN, core) != observed_summary:
        raise PublicFixtureError("fixture manifest summary hash disagrees")

    descriptors: dict[str, JsonObject] = {}
    total = len(manifest_bytes)
    for value in legacy._array(manifest.get("files"), "fixture files"):
        descriptor = legacy._object(value, "fixture file descriptor")
        legacy._require_exact_fields(
            descriptor, {"relative_path", "kind", "bytes", "sha256"}, "file descriptor"
        )
        relative = legacy._string(descriptor.get("relative_path"), "file path")
        if relative in descriptors:
            raise PublicFixtureError("fixture repeats a file path")
        expected_bytes = legacy._integer(descriptor.get("bytes"), "file bytes")
        expected_sha = legacy._sha256(descriptor.get("sha256"), "file SHA-256")
        observed = _bound_file(root, relative, expected_sha)
        if len(observed) != expected_bytes:
            raise PublicFixtureError(f"fixture file {relative} size disagrees")
        total += len(observed)
        descriptors[relative] = descriptor
    if total > MAX_BUNDLE_BYTES:
        raise PublicFixtureError("public fixture exceeds its byte cap")
    actual = {
        path.relative_to(root).as_posix() for path in root.rglob("*") if path.is_file()
    }
    if actual != set(descriptors) | {"manifest.json"}:
        raise PublicFixtureError("fixture directory shape disagrees with its manifest")
    return manifest, descriptors


def _read_json_file(root: Path, descriptor: JsonObject, label: str) -> JsonObject:
    relative = legacy._string(descriptor.get("relative_path"), f"{label} path")
    expected_sha = legacy._sha256(descriptor.get("sha256"), f"{label} SHA-256")
    return legacy._object(json.loads(_bound_file(root, relative, expected_sha)), label)


def _fdsn_from_trace(trace: Any) -> str:
    location = str(trace.stats.location) or "--"
    return (
        f"{trace.stats.network}.{trace.stats.station}.{location}.{trace.stats.channel}"
    )


def _stationxml_metadata(
    root: Path,
    scenario: JsonObject,
    record_value: JsonObject,
) -> tuple[str, str, float, float]:
    relative = legacy._string(
        scenario.get("stationxml_relative_path"), "StationXML relative path"
    )
    expected_sha = legacy._sha256(
        scenario.get("stationxml_sha256"), "StationXML SHA-256"
    )
    path = root.joinpath(*PurePosixPath(relative).parts)
    _bound_file(root, relative, expected_sha)
    inventory = read_inventory(str(path), format="STATIONXML")
    fdsn = legacy._string(scenario.get("fdsn"), "scenario FDSN")
    network, station, location, channel = fdsn.split(".")
    location = "" if location == "--" else location
    start = UTCDateTime(
        ns=legacy._integer(record_value.get("start_time_unix_nanos"), "record start")
    )
    channels = [
        item
        for selected_network in inventory.networks
        if selected_network.code == network
        for selected_station in selected_network.stations
        if selected_station.code == station
        for item in selected_station.channels
        if item.code == channel
        and item.location_code == location
        and (item.start_date is None or item.start_date <= start)
        and (item.end_date is None or start < item.end_date)
    ]
    if len(channels) != 1 or channels[0].response is None:
        raise PublicFixtureError("StationXML did not select exactly one response epoch")
    sensitivity = channels[0].response.instrument_sensitivity
    if sensitivity is None:
        raise PublicFixtureError("StationXML sensitivity is absent")
    return (
        str(sensitivity.input_units),
        str(sensitivity.output_units),
        float(sensitivity.value),
        float(sensitivity.frequency),
    )


def _sos() -> FloatArray:
    high = signal.butter(2, 0.5, btype="highpass", fs=SAMPLE_RATE_HZ, output="sos")
    low = signal.butter(2, 20.0, btype="lowpass", fs=SAMPLE_RATE_HZ, output="sos")
    if high.shape != (1, 6) or low.shape != (1, 6):
        raise PublicFixtureError("independent SciPy design shape changed")
    return np.vstack((high, low)).astype(np.float64, copy=False)


def _read_and_freeze_reference(
    root: Path, admitted: JsonObject
) -> tuple[dict[str, ReferenceRecord], FloatArray, str, int]:
    legacy._require_exact_fields(
        admitted,
        {
            "schema_version",
            "reference_input_identity",
            "evidence_class",
            "exp0018_registration_sha256",
            "value_domain",
            "scenarios",
            "qualified_profile_ids",
            "both_registered_unit_families_present",
            "adjacent_epoch_gain_and_unit_change_present",
            "production_filtered_values_present",
            "private_data",
            "deterministic_summary_sha256",
        },
        "admitted artifact",
    )
    if (
        admitted.get("schema_version") != ADMITTED_SCHEMA
        or admitted.get("reference_input_identity") != ADMITTED_IDENTITY
        or admitted.get("evidence_class") != EVIDENCE_CLASS
        or admitted.get("exp0018_registration_sha256") != REGISTRATION_SHA256
        or admitted.get("value_domain") != "digital_counts"
        or set(legacy._array(admitted.get("qualified_profile_ids"), "profiles"))
        != REQUIRED_PROFILES
        or admitted.get("both_registered_unit_families_present") is not True
        or admitted.get("adjacent_epoch_gain_and_unit_change_present") is not True
        or admitted.get("production_filtered_values_present") is not False
        or admitted.get("private_data") is not False
    ):
        raise PublicFixtureError("admitted artifact identity or claims changed")

    sos = _sos()
    references: dict[str, ReferenceRecord] = {}
    scenario_ids: set[str] = set()
    profiles: set[str] = set()
    streams: set[str] = set()
    units: set[str] = set()
    total_samples = 0
    freeze = hashlib.sha256(REFERENCE_FREEZE_HASH_DOMAIN)
    for scenario_value in legacy._array(admitted.get("scenarios"), "scenarios"):
        scenario = legacy._object(scenario_value, "admitted scenario")
        scenario_id = legacy._string(scenario.get("scenario_id"), "scenario id")
        if scenario_id in scenario_ids:
            raise PublicFixtureError("admitted artifact repeats a scenario")
        scenario_ids.add(scenario_id)
        fdsn = legacy._string(scenario.get("fdsn"), "scenario FDSN")
        streams.add(fdsn)
        for record_value in legacy._array(scenario.get("records"), "scenario records"):
            record_item = legacy._object(record_value, "admitted record")
            capture_id = legacy._sha256(
                record_item.get("capture_record_id"), "capture record id"
            )
            raw_sha = legacy._sha256(
                record_item.get("raw_record_sha256"), "raw record SHA-256"
            )
            if capture_id != raw_sha or capture_id in references:
                raise PublicFixtureError("admitted record ownership is inconsistent")
            relative = legacy._string(record_item.get("relative_path"), "record path")
            raw = _bound_file(root, relative, raw_sha)
            stream = read(
                str(root.joinpath(*PurePosixPath(relative).parts)), format="MSEED"
            )
            if len(stream) != 1:
                raise PublicFixtureError("public miniSEED did not decode as one trace")
            trace = stream[0]
            if _fdsn_from_trace(trace) != fdsn:
                raise PublicFixtureError("public miniSEED source identity changed")
            samples = np.asarray(
                legacy._array(record_item.get("integer_samples"), "integer samples"),
                dtype=np.int32,
            )
            if not np.array_equal(np.asarray(trace.data, dtype=np.int32), samples):
                raise PublicFixtureError("ObsPy and admitted integer samples disagree")
            if _sha256_bytes(raw) != raw_sha:
                raise PublicFixtureError("raw record hash changed after decode")
            start = legacy._integer(
                record_item.get("start_time_unix_nanos"), "record start"
            )
            if int(trace.stats.starttime.ns) != start:
                raise PublicFixtureError("ObsPy and admitted start time disagree")
            expected_end = start + samples.size * SAMPLE_PERIOD_NANOS
            if (
                record_item.get("end_exclusive_time_unix_nanos") != expected_end
                or record_item.get("effective_sample_rate_hz") != SAMPLE_RATE_HZ
            ):
                raise PublicFixtureError("admitted sample time topology changed")
            metadata = _stationxml_metadata(root, scenario, record_item)
            observed_metadata = (
                legacy._string(record_item.get("declared_input_unit"), "input unit"),
                legacy._string(record_item.get("declared_output_unit"), "output unit"),
                legacy._number(record_item.get("sensitivity_value"), "sensitivity"),
                legacy._number(
                    record_item.get("sensitivity_frequency_hz"), "sensitivity frequency"
                ),
            )
            if metadata != observed_metadata or metadata[1] != "COUNTS":
                raise PublicFixtureError("independent StationXML provenance disagrees")
            units.add(metadata[0])
            profile = legacy._sha256(
                record_item.get("normalized_profile_id"), "normalized profile"
            )
            profiles.add(profile)
            filtered = signal.sosfilt(sos, samples.astype(np.float64))
            if not np.isfinite(filtered).all():
                raise PublicFixtureError(
                    "independent reference emitted nonfinite values"
                )
            reference = ReferenceRecord(
                scenario_id=scenario_id,
                capture_record_id=capture_id,
                start_time_unix_nanos=start,
                samples=samples,
                filtered=np.asarray(filtered, dtype=np.float64),
                profile_id=profile,
                metadata_epoch_sha256=legacy._sha256(
                    record_item.get("metadata_epoch_sha256"), "metadata epoch"
                ),
                response_sha256=legacy._sha256(
                    record_item.get("response_sha256"), "response identity"
                ),
                declared_input_unit=metadata[0],
                sensitivity_value=metadata[2],
                sensitivity_frequency_hz=metadata[3],
            )
            references[capture_id] = reference
            freeze.update(bytes.fromhex(capture_id))
            freeze.update(np.asarray(filtered, dtype=">f8").tobytes())
            total_samples += samples.size
    if (
        scenario_ids != EXPECTED_SCENARIOS
        or profiles != REQUIRED_PROFILES
        or streams != REQUIRED_STREAMS
        or units != {"M/S", "M/S**2"}
    ):
        raise PublicFixtureError("public admitted coverage is incomplete")
    return references, sos, freeze.hexdigest(), total_samples


def _coefficient_vector(design: JsonObject) -> FloatArray:
    values: list[float] = []
    for name in ("high_pass", "low_pass"):
        section = legacy._object(design.get(name), f"{name} coefficients")
        values.extend(
            legacy._number(section.get(field), f"{name} {field}")
            for field in ("b0", "b1", "b2", "a0", "a1", "a2")
        )
    return np.asarray(values, dtype=np.float64)


def _input_hash(samples: npt.NDArray[np.int32]) -> str:
    digest = hashlib.sha256(INPUT_HASH_DOMAIN)
    for value in samples:
        digest.update(struct.pack(">i", int(value)))
    return digest.hexdigest()


def _output_hash(coefficients: FloatArray, values: FloatArray) -> str:
    digest = hashlib.sha256(OUTPUT_HASH_DOMAIN)
    for value in coefficients:
        digest.update(struct.pack(">d", float(value)))
    for value in values:
        digest.update(struct.pack(">d", float(value)))
    return digest.hexdigest()


def _compare_candidate(
    candidate: JsonObject,
    references: dict[str, ReferenceRecord],
    sos: FloatArray,
) -> JsonObject:
    legacy._require_exact_fields(
        candidate,
        {
            "schema_version",
            "candidate_identity",
            "evidence_class",
            "exp0018_registration_sha256",
            "value_domain",
            "sensitivity_applied",
            "response_removed",
            "resampled",
            "orientation_applied",
            "lookahead_samples",
            "scenarios",
            "admitted_integer_values_present",
            "independent_reference_values_present",
            "private_data",
            "warning_capability",
            "deterministic_summary_sha256",
        },
        "candidate artifact",
    )
    if (
        candidate.get("schema_version") != CANDIDATE_SCHEMA
        or candidate.get("candidate_identity") != CANDIDATE_IDENTITY
        or candidate.get("evidence_class") != EVIDENCE_CLASS
        or candidate.get("exp0018_registration_sha256") != REGISTRATION_SHA256
        or candidate.get("value_domain") != "digital_counts"
        or candidate.get("sensitivity_applied") is not False
        or candidate.get("response_removed") is not False
        or candidate.get("resampled") is not False
        or candidate.get("orientation_applied") is not False
        or candidate.get("lookahead_samples") != 0
        or candidate.get("admitted_integer_values_present") is not False
        or candidate.get("independent_reference_values_present") is not False
        or candidate.get("private_data") is not False
        or candidate.get("warning_capability") is not False
    ):
        raise PublicFixtureError("candidate identity or claims changed")
    reference_coefficients = sos.reshape(-1)
    scenario_ids: set[str] = set()
    compared_samples = 0
    maximum_coefficient_error = 0.0
    maximum_sample_error = 0.0
    valid_samples = 0
    candidate_count = 0
    adjacent_reset_reasons: set[str] = set()
    scenario_outputs: dict[str, FloatArray] = {}
    for scenario_value in legacy._array(
        candidate.get("scenarios"), "candidate scenarios"
    ):
        scenario = legacy._object(scenario_value, "candidate scenario")
        scenario_id = legacy._string(
            scenario.get("scenario_id"), "candidate scenario id"
        )
        scenario_ids.add(scenario_id)
        processed = 0
        output_parts: list[FloatArray] = []
        for frame_value in legacy._array(scenario.get("frames"), "candidate frames"):
            frame = legacy._object(frame_value, "candidate frame")
            summary = legacy._object(frame.get("summary"), "frame summary")
            continuity = legacy._object(summary.get("continuity"), "frame continuity")
            state = legacy._string(continuity.get("state"), "continuity state")
            if state in {"first_observed", "reset"}:
                processed = 0
            if state == "reset" and scenario_id == "adjacent_epoch_gain_unit_reset":
                adjacent_reset_reasons.update(
                    legacy._string(
                        legacy._object(value, "reset reason").get("reason"),
                        "reset reason",
                    )
                    for value in legacy._array(
                        continuity.get("reasons"), "reset reasons"
                    )
                )
            ownership = legacy._object(
                summary.get("source_ownership"), "source ownership"
            )
            capture_id = legacy._sha256(
                ownership.get("capture_record_id"), "frame capture record id"
            )
            reference = references.get(capture_id)
            if reference is None or reference.scenario_id != scenario_id:
                raise PublicFixtureError(
                    "candidate frame names an unknown admitted record"
                )
            first = legacy._integer(ownership.get("source_first_index"), "source index")
            count = legacy._integer(ownership.get("sample_count"), "source count")
            end = first + count
            expected = reference.filtered[first:end]
            samples = reference.samples[first:end]
            production = np.asarray(
                legacy._array(frame.get("filtered_count_values"), "filtered values"),
                dtype=np.float64,
            )
            if production.shape != expected.shape or not np.isfinite(production).all():
                raise PublicFixtureError("candidate frame value shape changed")
            coefficient_vector = _coefficient_vector(
                legacy._object(frame.get("design"), "frame design")
            )
            coefficient_error = float(
                np.max(np.abs(coefficient_vector - reference_coefficients))
            )
            maximum_coefficient_error = max(
                maximum_coefficient_error, coefficient_error
            )
            if coefficient_error > COEFFICIENT_TOLERANCE:
                raise PublicFixtureError("Rust and SciPy coefficients disagree")
            errors = np.abs(production - expected)
            limits = OUTPUT_ABSOLUTE_TOLERANCE + OUTPUT_RELATIVE_TOLERANCE * np.abs(
                expected
            )
            if np.any(errors > limits):
                raise PublicFixtureError("Rust and SciPy count values disagree")
            if errors.size:
                maximum_sample_error = max(maximum_sample_error, float(np.max(errors)))
            if summary.get("input_count_bits_sha256") != _input_hash(samples):
                raise PublicFixtureError("frame input count hash disagrees")
            if summary.get("output_value_bits_sha256") != _output_hash(
                coefficient_vector, production
            ):
                raise PublicFixtureError("frame output value hash disagrees")
            if (
                summary.get("output_start_utc")
                != reference.start_time_unix_nanos + first * SAMPLE_PERIOD_NANOS
                or summary.get("output_end_exclusive_utc")
                != reference.start_time_unix_nanos + end * SAMPLE_PERIOD_NANOS
                or summary.get("observed_profile_id") != reference.profile_id
                or summary.get("sample_rate_hz") != SAMPLE_RATE_HZ
                or summary.get("input_sample_count") != count
                or summary.get("output_sample_count") != count
                or summary.get("sensitivity_applied") is not False
                or summary.get("response_removed") is not False
                or summary.get("resampled") is not False
                or summary.get("orientation_applied") is not False
                or summary.get("causal") is not True
                or summary.get("lookahead_samples") != 0
                or summary.get("experimental") is not True
                or summary.get("warning_capability") is not False
            ):
                raise PublicFixtureError("candidate frame lineage or claims changed")
            availability = legacy._object(summary.get("availability"), "availability")
            if availability != {"state": "available"}:
                raise PublicFixtureError("public fixture frame is unavailable")
            basis = legacy._object(summary.get("basis"), "count basis")
            if (
                basis.get("value_domain") != "digital_counts"
                or basis.get("metadata_epoch_sha256") != reference.metadata_epoch_sha256
                or basis.get("response_sha256") != reference.response_sha256
                or basis.get("declared_input_unit") != reference.declared_input_unit
                or basis.get("sensitivity_value") != reference.sensitivity_value
                or basis.get("sensitivity_frequency_hz")
                != reference.sensitivity_frequency_hz
                or any(
                    basis.get(name) is not False
                    for name in (
                        "sensitivity_applied",
                        "response_removed",
                        "resampled",
                        "orientation_applied",
                    )
                )
            ):
                raise PublicFixtureError("candidate count basis changed")
            validity = legacy._object(summary.get("validity"), "frame validity")
            expected_valid_from: int | None
            if processed >= WARMUP_SAMPLES:
                expected_valid_from = 0 if count > 0 else None
            else:
                remaining = WARMUP_SAMPLES - processed
                expected_valid_from = remaining if remaining < count else None
            if (
                validity.get("required_warmup_samples") != WARMUP_SAMPLES
                or validity.get("samples_before_frame") != processed
                or validity.get("samples_after_frame") != processed + count
                or validity.get("valid_from_sample_index") != expected_valid_from
            ):
                raise PublicFixtureError("frame warmup validity changed")
            processed += count
            if expected_valid_from is not None:
                valid_samples += count - expected_valid_from
            compared_samples += count
            output_parts.append(production)
        for candidate_value in legacy._array(
            scenario.get("station_candidates"), "station candidates"
        ):
            station_candidate = legacy._object(candidate_value, "station candidate")
            detector = legacy._object(
                station_candidate.get("detector"), "detector identity"
            )
            lineage = legacy._object(
                station_candidate.get("lineage"), "candidate lineage"
            )
            if (
                detector.get("detector") != "recursive-sta-lta"
                or detector.get("threshold_basis") != "unselected"
                or lineage.get("unit") != "COUNTS"
                or lineage.get("response_corrected") is not False
                or lineage.get("canonical_orientation") is not False
                or station_candidate.get("declares_event") is not False
                or station_candidate.get("experimental") is not True
                or station_candidate.get("warning_capability") is not False
            ):
                raise PublicFixtureError("station candidate claim boundary changed")
            candidate_count += 1
        scenario_outputs[scenario_id] = np.concatenate(output_parts)
    if scenario_ids != EXPECTED_SCENARIOS or candidate_count == 0:
        raise PublicFixtureError(
            "candidate scenario or station reachability is incomplete"
        )
    if not {
        "metadata_epoch_changed",
        "response_identity_changed",
        "declared_unit_changed",
        "sensitivity_changed",
    }.issubset(adjacent_reset_reasons):
        raise PublicFixtureError("adjacent epoch/gain/unit reset lineage is incomplete")
    base_values = scenario_outputs["analytic_mixed_base"]
    scale_values = scenario_outputs["analytic_mixed_scale2"]
    sign_values = scenario_outputs["analytic_mixed_sign"]
    if not np.array_equal(scale_values, base_values * 2.0) or not np.array_equal(
        sign_values, base_values * -1.0
    ):
        raise PublicFixtureError("Rust count-domain scale or sign relation changed")
    return {
        "compared_samples": compared_samples,
        "valid_samples": valid_samples,
        "station_candidates": candidate_count,
        "maximum_coefficient_absolute_error": maximum_coefficient_error,
        "maximum_sample_absolute_error": maximum_sample_error,
        "samplewise_tolerance_violations": 0,
        "adjacent_reset_reasons": sorted(adjacent_reset_reasons),
        "analytical_vectors": [
            "constant",
            "impulse",
            "step",
            "multitone",
            "scale_two",
            "sign_inverse",
            "split_frame_state",
            "post_reset_zero_state",
        ],
        "rust_scale_and_sign_exact": True,
    }


def evaluate_fixture(root: Path) -> JsonObject:
    """Evaluate one deterministic public fixture directory."""
    _manifest, descriptors = _validate_manifest(root)
    admitted_descriptor = descriptors.get("admitted-integers.json")
    candidate_descriptor = descriptors.get("candidate-values.json")
    if admitted_descriptor is None or candidate_descriptor is None:
        raise PublicFixtureError("fixture omits its split scientific artifacts")

    # This ordering is the public proof of the private evaluator rule: the
    # candidate path is not opened until every independent value is frozen.
    admitted = _read_json_file(root, admitted_descriptor, "admitted integers")
    references, sos, reference_freeze_sha256, reference_samples = (
        _read_and_freeze_reference(root, admitted)
    )
    candidate = _read_json_file(root, candidate_descriptor, "candidate values")
    comparison = _compare_candidate(candidate, references, sos)

    result: JsonObject = {
        "schema_version": EVALUATION_SCHEMA,
        "evaluator_identity": EVALUATOR_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "exp0018_registration_sha256": REGISTRATION_SHA256,
        "fixture_manifest_sha256": _sha256_bytes((root / "manifest.json").read_bytes()),
        "reference_freeze_sha256": reference_freeze_sha256,
        "reference_frozen_before_candidate_open": True,
        "independent_public_miniseed_decode": "ObsPy 1.5.0",
        "independent_filter": "scipy.signal.butter+sosfilt/1.18.0",
        "reference_samples": reference_samples,
        "comparison": comparison,
        "qualified_profile_ids": sorted(REQUIRED_PROFILES),
        "registered_streams": sorted(REQUIRED_STREAMS),
        "verdict": "pass",
        "claim_limits": {
            "natural_waveform_suitability": False,
            "physical_amplitude_or_response_accuracy": False,
            "detector_threshold_tuning": False,
            "detector_or_picker_selection": False,
            "captured_or_modeled_latency": False,
            "warning_capability": False,
            "operational_qualification": False,
        },
    }
    if not math.isfinite(
        legacy._number(
            comparison.get("maximum_sample_absolute_error"), "maximum sample error"
        )
    ):
        raise PublicFixtureError("comparison metric is nonfinite")
    result["deterministic_summary_sha256"] = record._domain_hash(
        b"eew-exp0018-qualified-count-public-fixture-evaluation-v1\0", result
    )
    return result


def build_parser() -> argparse.ArgumentParser:
    """Build the public verifier CLI."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--fixture", required=True, type=Path)
    return parser


def main() -> int:
    """Run the independent public fixture verifier."""
    try:
        result = evaluate_fixture(build_parser().parse_args().fixture.resolve())
    except (OSError, ValueError, PublicFixtureError, legacy.StageTwoError) as error:
        print(f"EXP-0018 public fixture failed: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, indent=2, sort_keys=True, allow_nan=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
