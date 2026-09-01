"""Locked ObsPy evidence for EXP-0016's authored miniSEED profiles.

The Rust generator owns the project-authored bytes and sample arrays. This
offline reader independently decodes those public records with the locked
ObsPy environment, checks exact samples and timing, and emits a deterministic
observation snapshot. It never reads provider or private data and is not a
production dependency.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import os
import tempfile
import warnings
from collections.abc import Mapping, Sequence
from pathlib import Path, PurePosixPath
from typing import Any, Final, cast

import obspy  # type: ignore[import-untyped]

from eew_reference.canonical import canonical_sha256

JsonObject = dict[str, Any]

CORPUS_SCHEMA: Final = "eew-miniseed-differential-corpus-v2"
CORPUS_ID: Final = "project-synthetic-miniseed-v2-exp0016"
REGISTRATION_SHA256: Final = (
    "4df1a28be6ee29e978d214488bb2d06a961fb75dc552de5ce21343b48c8ab5e0"
)
SNAPSHOT_SCHEMA: Final = "eew.exp0016-locked-obspy-profile-observations/1"
SNAPSHOT_IDENTITY: Final = "eew-reference/exp0016-locked-obspy-profile-observations/1"
EVIDENCE_CLASS: Final = "registered_project_authored_synthetic_and_fault_injection"
OBSPY_VERSION: Final = "1.5.0"
SNAPSHOT_FILE: Final = "locked-obspy-1.5.0-observations.json"
SUMMARY_HASH_DOMAIN: Final = b"eew-exp0016-locked-obspy-observations-v1\0"

MAX_MANIFEST_BYTES: Final = 1 * 1024 * 1024
MAX_RECORD_BYTES: Final = 512
MAX_SNAPSHOT_BYTES: Final = 16 * 1024 * 1024
MAX_CASES: Final = 64
EXPECTED_QUALIFICATION_CASES: Final = 7
NANOS_PER_SAMPLE: Final = 10_000_000


class MiniSeedProfileQualificationError(RuntimeError):
    """A bounded EXP-0016 fixture or ObsPy relation failed."""


def _read_bounded(path: Path, maximum: int) -> bytes:
    """Read one ordinary file no larger than ``maximum`` bytes."""
    if path.is_symlink() or not path.is_file():
        raise MiniSeedProfileQualificationError(f"unsafe or missing file: {path}")
    with path.open("rb") as source:
        value = source.read(maximum + 1)
    if not value or len(value) > maximum:
        raise MiniSeedProfileQualificationError(f"file is empty or exceeds cap: {path}")
    return value


def _strict_object(pairs: list[tuple[str, Any]]) -> JsonObject:
    result: JsonObject = {}
    for key, value in pairs:
        if key in result:
            raise MiniSeedProfileQualificationError(f"JSON repeats key {key!r}")
        result[key] = value
    return result


def _parse_object(encoded: bytes, label: str) -> JsonObject:
    try:
        value = json.loads(encoded, object_pairs_hook=_strict_object)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise MiniSeedProfileQualificationError(f"invalid {label} JSON") from error
    if not isinstance(value, dict):
        raise MiniSeedProfileQualificationError(f"{label} JSON is not an object")
    return cast(JsonObject, value)


def _object(value: object, label: str) -> JsonObject:
    if not isinstance(value, dict) or any(not isinstance(key, str) for key in value):
        raise MiniSeedProfileQualificationError(f"{label} is not an object")
    return cast(JsonObject, value)


def _array(value: object, label: str) -> list[object]:
    if not isinstance(value, list):
        raise MiniSeedProfileQualificationError(f"{label} is not an array")
    return cast(list[object], value)


def _string(value: object, label: str) -> str:
    if not isinstance(value, str):
        raise MiniSeedProfileQualificationError(f"{label} is not a string")
    return value


def _integer(value: object, label: str) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise MiniSeedProfileQualificationError(f"{label} is not an integer")
    return value


def _integer_array(value: object, label: str) -> list[int]:
    result = [_integer(item, f"{label} item") for item in _array(value, label)]
    if not result:
        raise MiniSeedProfileQualificationError(f"{label} is empty")
    return result


def _safe_record_path(corpus_root: Path, relative: str) -> Path:
    pure = PurePosixPath(relative)
    if (
        pure.is_absolute()
        or not pure.parts
        or any(part in {"", ".", ".."} for part in pure.parts)
        or pure.parts[0] != "records"
        or len(pure.parts) != 2
        or pure.suffix != ".mseed"
    ):
        raise MiniSeedProfileQualificationError("unsafe record path in manifest")
    return corpus_root.joinpath(*pure.parts)


def _manifest(corpus_root: Path) -> tuple[JsonObject, bytes, list[JsonObject]]:
    encoded = _read_bounded(corpus_root / "manifest.json", MAX_MANIFEST_BYTES)
    manifest = _parse_object(encoded, "corpus manifest")
    if (
        manifest.get("schema") != CORPUS_SCHEMA
        or manifest.get("corpus_id") != CORPUS_ID
        or manifest.get("exp0016_registration_sha256") != REGISTRATION_SHA256
    ):
        raise MiniSeedProfileQualificationError(
            "corpus schema, identity, or registration binding changed"
        )
    cases = [
        _object(value, "manifest case")
        for value in _array(manifest.get("cases"), "manifest cases")
    ]
    if not cases or len(cases) > MAX_CASES:
        raise MiniSeedProfileQualificationError("manifest case count is out of bounds")
    qualified = [case for case in cases if "exp0016_qualification" in case]
    if len(qualified) != EXPECTED_QUALIFICATION_CASES:
        raise MiniSeedProfileQualificationError(
            "manifest does not contain exactly seven qualification cases"
        )
    identifiers = [_string(case.get("id"), "case id") for case in qualified]
    if identifiers != sorted(identifiers) or len(set(identifiers)) != len(identifiers):
        raise MiniSeedProfileQualificationError(
            "qualification cases are not uniquely and canonically ordered"
        )
    return manifest, encoded, qualified


def _warning_rows(caught: Sequence[warnings.WarningMessage]) -> list[JsonObject]:
    return [
        {
            "category": item.category.__name__,
            "message": str(item.message),
        }
        for item in caught
    ]


def _observe_case(corpus_root: Path, case: Mapping[str, object]) -> JsonObject:
    case_id = _string(case.get("id"), "case id")
    relative = _string(case.get("file"), "case file")
    record = _read_bounded(_safe_record_path(corpus_root, relative), MAX_RECORD_BYTES)
    if len(record) != MAX_RECORD_BYTES:
        raise MiniSeedProfileQualificationError(f"{case_id} is not 512 bytes")
    expected_sha = _string(case.get("sha256"), "case sha256")
    record_sha = hashlib.sha256(record).hexdigest()
    if record_sha != expected_sha:
        raise MiniSeedProfileQualificationError(f"{case_id} raw identity changed")

    qualification = _object(case.get("exp0016_qualification"), "EXP-0016 qualification")
    expected_samples = _integer_array(qualification.get("samples"), "authored samples")
    expected_start = _integer(
        qualification.get("expected_start_time_unix_nanos"), "expected start"
    )
    expected_next = _integer(
        qualification.get("expected_next_sample_time_unix_nanos"), "expected next"
    )
    if expected_next != expected_start + len(expected_samples) * NANOS_PER_SAMPLE:
        raise MiniSeedProfileQualificationError(
            f"{case_id} authored timing relation is inconsistent"
        )

    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        stream = obspy.read(io.BytesIO(record), format="MSEED")
    if len(stream) != 1:
        raise MiniSeedProfileQualificationError(
            f"{case_id} decoded to {len(stream)} traces"
        )
    trace = stream[0]
    observed_samples = _integer_array(trace.data.tolist(), "ObsPy samples")
    observed_start = _integer(trace.stats.starttime.ns, "ObsPy start time")
    observed_end = _integer(trace.stats.endtime.ns, "ObsPy end time")
    observed_rate = float(trace.stats.sampling_rate)
    if (
        observed_samples != expected_samples
        or observed_start != expected_start
        or observed_end != expected_next - NANOS_PER_SAMPLE
        or observed_rate != 100.0
        or int(trace.stats.npts) != len(expected_samples)
        or str(trace.stats.network) != "XF"
        or str(trace.stats.station) != "DIF16"
        or str(trace.stats.location) != "00"
        or str(trace.stats.channel) != "HHZ"
    ):
        raise MiniSeedProfileQualificationError(
            f"{case_id} ObsPy samples, time, rate, or source differ"
        )

    mseed = trace.stats.mseed
    encoding = str(mseed.get("encoding"))
    record_length = _integer(mseed.get("record_length"), "ObsPy record length")
    data_quality = str(mseed.get("dataquality"))
    if encoding != "STEIM2" or record_length != 512 or data_quality != "D":
        raise MiniSeedProfileQualificationError(
            f"{case_id} ObsPy framing or encoding differs"
        )

    return {
        "case_id": case_id,
        "status": "accept",
        "record_sha256": record_sha,
        "signature_id": _string(qualification.get("signature_id"), "signature id"),
        "compatibility_class": _string(
            qualification.get("compatibility_class"), "compatibility class"
        ),
        "blockette_1001_microsecond_correction": _integer(
            qualification.get("blockette_1001_microsecond_correction"),
            "microsecond correction",
        ),
        "blockette_1001_reserved": _integer(
            qualification.get("blockette_1001_reserved"), "reserved octet"
        ),
        "timing_quality": _integer(
            qualification.get("timing_quality"), "timing quality"
        ),
        "frame_count": _integer(qualification.get("frame_count"), "frame count"),
        "sample_count": len(observed_samples),
        "sample_values_sha256": canonical_sha256(observed_samples),
        "start_time_unix_nanos": observed_start,
        "end_time_unix_nanos": observed_end,
        "expected_next_sample_time_unix_nanos": expected_next,
        "sample_rate_hz": observed_rate,
        "source": "FDSN:XF_DIF16_00_H_H_Z",
        "encoding": encoding.lower(),
        "record_length_bytes": record_length,
        "warnings": _warning_rows(caught),
    }


def build_snapshot(corpus_root: Path) -> JsonObject:
    """Build the deterministic locked-ObsPy observation snapshot."""
    _manifest_value, manifest_bytes, qualified = _manifest(corpus_root)
    if obspy.__version__ != OBSPY_VERSION:
        raise MiniSeedProfileQualificationError(
            f"ObsPy version is {obspy.__version__}, expected {OBSPY_VERSION}"
        )
    observations = [_observe_case(corpus_root, case) for case in qualified]
    core: JsonObject = {
        "schema_version": SNAPSHOT_SCHEMA,
        "reference_identity": SNAPSHOT_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "experiment_id": "EXP-0016",
        "registration_sha256": REGISTRATION_SHA256,
        "corpus_schema": CORPUS_SCHEMA,
        "corpus_id": CORPUS_ID,
        "corpus_manifest_sha256": hashlib.sha256(manifest_bytes).hexdigest(),
        "decoder": {
            "name": "ObsPy",
            "version": OBSPY_VERSION,
            "production_dependency": False,
        },
        "network_access": False,
        "provider_data": False,
        "private_data": False,
        "case_count": len(observations),
        "observations": observations,
        "claim_limits": {
            "fdsn_conformance_of_nonzero_reserved_octet": False,
            "reserved_octet_semantics": False,
            "private_record_physical_truth": False,
            "natural_waveform_suitability": False,
            "universal_miniseed_equivalence": False,
            "dsp_gate_a_or_c1": False,
            "detector_or_picker_selection": False,
            "captured_or_modeled_latency": False,
            "warning_capability": False,
            "operational_qualification": False,
        },
    }
    summary_input = SUMMARY_HASH_DOMAIN + json.dumps(
        core,
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=False,
        allow_nan=False,
    ).encode("utf-8")
    return {
        **core,
        "deterministic_summary_sha256": hashlib.sha256(summary_input).hexdigest(),
    }


def serialized_snapshot(corpus_root: Path) -> bytes:
    """Serialize the current observation snapshot as bounded canonical text."""
    encoded = (
        json.dumps(
            build_snapshot(corpus_root),
            indent=2,
            sort_keys=True,
            ensure_ascii=False,
            allow_nan=False,
        )
        + "\n"
    ).encode("utf-8")
    if len(encoded) > MAX_SNAPSHOT_BYTES:
        raise MiniSeedProfileQualificationError("ObsPy snapshot exceeds its cap")
    return encoded


def write_snapshot(corpus_root: Path, output: Path) -> None:
    """Write one fresh no-clobber observation snapshot."""
    encoded = serialized_snapshot(corpus_root)
    if not output.is_absolute():
        raise MiniSeedProfileQualificationError("snapshot output must be absolute")
    parent = output.parent.resolve(strict=True)
    target = parent / output.name
    temporary_path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w+b", prefix=".exp0016-", suffix=".tmp", dir=parent, delete=False
        ) as destination:
            temporary_path = Path(destination.name)
            destination.write(encoded)
            destination.flush()
            os.fsync(destination.fileno())
        os.link(temporary_path, target)
    finally:
        if temporary_path is not None:
            temporary_path.unlink(missing_ok=True)


def verify_snapshot(corpus_root: Path) -> None:
    """Recompute and exactly verify the committed snapshot."""
    expected = serialized_snapshot(corpus_root)
    observed = _read_bounded(corpus_root / SNAPSHOT_FILE, MAX_SNAPSHOT_BYTES)
    if observed != expected:
        raise MiniSeedProfileQualificationError(
            "committed locked-ObsPy snapshot differs from exact recomputation"
        )


def main() -> None:
    """Generate or verify the bounded EXP-0016 locked-ObsPy snapshot."""
    parser = argparse.ArgumentParser()
    parser.add_argument("--corpus", required=True, type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--output", type=Path)
    mode.add_argument("--verify", action="store_true")
    arguments = parser.parse_args()
    try:
        if arguments.output is not None:
            write_snapshot(arguments.corpus, arguments.output)
        else:
            verify_snapshot(arguments.corpus)
    except (MiniSeedProfileQualificationError, FileExistsError, OSError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
