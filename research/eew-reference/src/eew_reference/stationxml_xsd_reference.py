"""Hash-pinned offline FDSN StationXML 1.2 XSD reference.

The official schema is deliberately not distributed with this repository: its
exact release carries no observed redistribution license.  A caller supplies
the schema file, whose byte count and SHA-256 are checked before any fixture is
opened.  The reference then runs only against bounded project-authored XML and
emits value-free verdict evidence.  Nothing in this module is production
reachable, and it performs no network access.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import sys
import tempfile
from collections.abc import Mapping
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Any, Final, cast

from lxml import etree  # type: ignore[import-untyped]

from eew_reference.canonical import canonical_sha256

JsonObject = dict[str, Any]

MANIFEST_SCHEMA: Final = "eew.stationxml-xsd-fixture-manifest/1"
MANIFEST_IDENTITY: Final = "eew-reference/stationxml-xsd-fixtures/1"
REFERENCE_SCHEMA: Final = "eew.stationxml-xsd-reference/1"
REFERENCE_IDENTITY: Final = "eew-reference/stationxml-xsd-lxml/1"
EVIDENCE_CLASS: Final = "registered_project_authored_synthetic_fault_injection"

FDSN_SCHEMA_VERSION: Final = "1.2"
FDSN_SCHEMA_RELEASE_DATE: Final = "2022-02-25"
FDSN_SCHEMA_URL: Final = "https://www.fdsn.org/xml/station/fdsn-station-1.2.xsd"
FDSN_SCHEMA_REPOSITORY: Final = "https://github.com/FDSN/StationXML"
FDSN_SCHEMA_GIT_TAG: Final = "v1.2"
FDSN_SCHEMA_GIT_COMMIT: Final = "0f948e2a665e183ad2171e0c0efa8daa84e0b0dd"
FDSN_SCHEMA_GIT_BLOB: Final = "38778f825dd2b390176e047af9420265885c4d5d"
FDSN_SCHEMA_BYTES: Final = 86_162
FDSN_SCHEMA_SHA256: Final = (
    "5d5ce5e6fd26510f87a15bce194894bfaacd3e38a8d04ee26123e8a07da56096"
)

LXML_VERSION: Final = "6.1.2"
MAX_MANIFEST_BYTES: Final = 64 * 1024
MAX_REFERENCE_BYTES: Final = 64 * 1024
MAX_CASES: Final = 64
MAX_CASE_BYTES: Final = 1 * 1024 * 1024
MAX_TOTAL_CASE_BYTES: Final = 8 * 1024 * 1024
MAX_DIAGNOSTICS_PER_CASE: Final = 64
CASE_ID_PATTERN: Final = re.compile(r"[a-z0-9]+(?:_[a-z0-9]+)*\Z")

QUALIFICATION: Final = (
    "project-authored offline StationXML grammar and production semantic-boundary "
    "evidence only; not provider metadata, scientific calibration, live retrieval, "
    "latency, warning, or operational qualification"
)


class StationXmlXsdReferenceError(RuntimeError):
    """A bounded schema, fixture, validation, or output contract failed."""


@dataclass(frozen=True)
class CaseDefinition:
    """One registered project-authored XSD/semantic comparison case."""

    case_id: str
    mutation_class: str
    registered_xsd_valid: bool
    registered_semantic_admitted: bool
    registered_semantic_category: str | None
    stricter_policy_basis: str | None = None

    @property
    def relative_path(self) -> str:
        """Return the safe canonical relative fixture path."""
        return f"cases/{self.case_id}.xml"


BASELINE_1_2: Final = """<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>eew-project-authored-xsd-fixture</Source>
  <Created>2026-08-26T00:00:00Z</Created>
  <Network code="XF" startDate="2026-01-01T00:00:00Z">
    <Station code="DIF01" startDate="2026-01-01T00:00:00Z">
      <Latitude>34</Latitude>
      <Longitude>-118</Longitude>
      <Elevation>100</Elevation>
      <Site><Name>Project-authored fixture</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2026-01-01T00:00:00Z">
        <Latitude>34</Latitude>
        <Longitude>-118</Longitude>
        <Elevation>100</Elevation>
        <Depth>0</Depth>
        <Azimuth>0</Azimuth>
        <Dip>-90</Dip>
        <SampleRate>100</SampleRate>
        <Response>
          <InstrumentSensitivity>
            <Value>2</Value>
            <Frequency>1</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
        </Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>
"""

SOURCE_LINE: Final = "  <Source>eew-project-authored-xsd-fixture</Source>\n"
CREATED_LINE: Final = "  <Created>2026-08-26T00:00:00Z</Created>\n"
SENSITIVITY_BLOCK: Final = """          <InstrumentSensitivity>
            <Value>2</Value>
            <Frequency>1</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits>
            <OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
"""


CASES: Final = (
    CaseDefinition("valid_stationxml_1_2", "baseline", True, True, None),
    CaseDefinition(
        "valid_stationxml_1_1", "compatible_minor_version", True, True, None
    ),
    CaseDefinition(
        "xsd_valid_schema_version_1_0",
        "project_version_policy",
        True,
        False,
        "invalid_root",
        "production admits only the reviewed compatible 1.1 and 1.2 declarations",
    ),
    CaseDefinition(
        "xsd_valid_timezone_free_created",
        "project_timestamp_policy",
        True,
        False,
        "invalid_timestamp",
        "production requires explicit-offset RFC 3339 timestamps",
    ),
    CaseDefinition(
        "xsd_invalid_missing_source",
        "required_element",
        False,
        False,
        "invalid_root",
    ),
    CaseDefinition(
        "xsd_invalid_created_before_source",
        "sequence_order",
        False,
        False,
        "invalid_root",
    ),
    CaseDefinition(
        "xsd_invalid_duplicate_source",
        "cardinality",
        False,
        False,
        "invalid_root",
    ),
    CaseDefinition(
        "xsd_invalid_missing_network_code",
        "required_attribute",
        False,
        False,
        "decoder_rejected",
    ),
    CaseDefinition(
        "xsd_invalid_unknown_root_child",
        "undeclared_element",
        False,
        False,
        "invalid_root",
    ),
    CaseDefinition(
        "xsd_invalid_created_datatype",
        "datatype",
        False,
        False,
        "invalid_timestamp",
    ),
    CaseDefinition(
        "xsd_invalid_missing_site_name",
        "nested_required_element",
        False,
        False,
        "decoder_rejected",
    ),
    CaseDefinition(
        "xsd_invalid_duplicate_instrument_sensitivity",
        "nested_cardinality",
        False,
        False,
        "decoder_rejected",
    ),
    CaseDefinition(
        "xsd_invalid_latitude_datatype",
        "numeric_datatype",
        False,
        False,
        "decoder_rejected",
    ),
)


def _replace_once(source: str, old: str, new: str, label: str) -> str:
    if source.count(old) != 1:
        raise StationXmlXsdReferenceError(
            f"registered fixture mutation {label} no longer has one target"
        )
    return source.replace(old, new, 1)


def registered_case_documents() -> dict[str, bytes]:
    """Build every registered project-authored fixture deterministically."""
    documents = {
        "valid_stationxml_1_2": BASELINE_1_2,
        "valid_stationxml_1_1": _replace_once(
            BASELINE_1_2, 'schemaVersion="1.2"', 'schemaVersion="1.1"', "v1.1"
        ),
        "xsd_valid_schema_version_1_0": _replace_once(
            BASELINE_1_2, 'schemaVersion="1.2"', 'schemaVersion="1.0"', "v1.0"
        ),
        "xsd_valid_timezone_free_created": _replace_once(
            BASELINE_1_2,
            CREATED_LINE,
            "  <Created>2026-08-26T00:00:00</Created>\n",
            "timezone-free Created",
        ),
        "xsd_invalid_missing_source": _replace_once(
            BASELINE_1_2, SOURCE_LINE, "", "missing Source"
        ),
        "xsd_invalid_created_before_source": _replace_once(
            BASELINE_1_2,
            SOURCE_LINE + CREATED_LINE,
            CREATED_LINE + SOURCE_LINE,
            "root sequence order",
        ),
        "xsd_invalid_duplicate_source": _replace_once(
            BASELINE_1_2,
            SOURCE_LINE,
            SOURCE_LINE + "  <Source>duplicate-project-source</Source>\n",
            "duplicate Source",
        ),
        "xsd_invalid_missing_network_code": _replace_once(
            BASELINE_1_2,
            '<Network code="XF" startDate=',
            "<Network startDate=",
            "missing Network code",
        ),
        "xsd_invalid_unknown_root_child": _replace_once(
            BASELINE_1_2,
            CREATED_LINE,
            CREATED_LINE + "  <Unexpected>project mutation</Unexpected>\n",
            "unknown root child",
        ),
        "xsd_invalid_created_datatype": _replace_once(
            BASELINE_1_2,
            CREATED_LINE,
            "  <Created>not-a-date-time</Created>\n",
            "invalid Created datatype",
        ),
        "xsd_invalid_missing_site_name": _replace_once(
            BASELINE_1_2,
            "      <Site><Name>Project-authored fixture</Name></Site>\n",
            "      <Site/>\n",
            "missing Site Name",
        ),
        "xsd_invalid_duplicate_instrument_sensitivity": _replace_once(
            BASELINE_1_2,
            SENSITIVITY_BLOCK,
            SENSITIVITY_BLOCK + SENSITIVITY_BLOCK,
            "duplicate InstrumentSensitivity",
        ),
        "xsd_invalid_latitude_datatype": _replace_once(
            BASELINE_1_2,
            '    <Station code="DIF01" startDate="2026-01-01T00:00:00Z">\n'
            "      <Latitude>34</Latitude>\n",
            '    <Station code="DIF01" startDate="2026-01-01T00:00:00Z">\n'
            "      <Latitude>north</Latitude>\n",
            "invalid Latitude datatype",
        ),
    }
    expected = {case.case_id for case in CASES}
    if set(documents) != expected:
        raise StationXmlXsdReferenceError("registered fixture definitions diverged")
    encoded = {key: value.encode("utf-8") for key, value in documents.items()}
    if any(not value.endswith(b"\n") for value in encoded.values()):
        raise StationXmlXsdReferenceError("registered XML must end in one line feed")
    return encoded


def _manifest_without_summary() -> JsonObject:
    documents = registered_case_documents()
    cases: list[JsonObject] = []
    for case in CASES:
        document = documents[case.case_id]
        cases.append(
            {
                "case_id": case.case_id,
                "relative_path": case.relative_path,
                "bytes": len(document),
                "sha256": hashlib.sha256(document).hexdigest(),
                "mutation_class": case.mutation_class,
                "registered_xsd_valid": case.registered_xsd_valid,
                "registered_semantic_admitted": case.registered_semantic_admitted,
                "registered_semantic_category": case.registered_semantic_category,
                "stricter_policy_basis": case.stricter_policy_basis,
            }
        )
    return {
        "schema_version": MANIFEST_SCHEMA,
        "fixture_identity": MANIFEST_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "qualification": QUALIFICATION,
        "schema_reference": {
            "standard": "FDSN StationXML",
            "version": FDSN_SCHEMA_VERSION,
            "release_date": FDSN_SCHEMA_RELEASE_DATE,
            "official_url": FDSN_SCHEMA_URL,
            "repository": FDSN_SCHEMA_REPOSITORY,
            "git_tag": FDSN_SCHEMA_GIT_TAG,
            "git_commit": FDSN_SCHEMA_GIT_COMMIT,
            "git_blob_sha1": FDSN_SCHEMA_GIT_BLOB,
            "bytes": FDSN_SCHEMA_BYTES,
            "sha256": FDSN_SCHEMA_SHA256,
            "license_expression": "UNKNOWN",
            "redistribution_allowed": "unknown",
            "schema_bytes_committed": False,
            "caller_supplied_path_required": True,
        },
        "validator_contract": {
            "implementation": "lxml",
            "version": LXML_VERSION,
            "engine": "libxml2_xsd_1_0",
            "network_access": False,
            "dtd_loading": False,
            "entity_resolution": False,
            "recovery": False,
            "huge_tree": False,
            "diagnostic_text_retained": False,
            "production_dependency": False,
        },
        "bounds": {
            "maximum_manifest_bytes": MAX_MANIFEST_BYTES,
            "maximum_reference_bytes": MAX_REFERENCE_BYTES,
            "maximum_cases": MAX_CASES,
            "maximum_case_bytes": MAX_CASE_BYTES,
            "maximum_total_case_bytes": MAX_TOTAL_CASE_BYTES,
            "maximum_diagnostics_per_case": MAX_DIAGNOSTICS_PER_CASE,
        },
        "cases": cases,
        "network_access": False,
        "provider_data": False,
        "external_schema_bytes_committed": False,
        "warning_capability": False,
    }


def build_manifest() -> JsonObject:
    """Build the canonical registered fixture manifest."""
    manifest = _manifest_without_summary()
    manifest["deterministic_summary_sha256"] = canonical_sha256(manifest)
    return manifest


def _pretty_json(value: Mapping[str, Any]) -> bytes:
    return (
        json.dumps(value, indent=2, sort_keys=True, allow_nan=False) + "\n"
    ).encode()


def serialized_manifest() -> bytes:
    """Return deterministic committed manifest bytes."""
    encoded = _pretty_json(build_manifest())
    if len(encoded) > MAX_MANIFEST_BYTES:
        raise StationXmlXsdReferenceError("fixture manifest exceeds its byte bound")
    return encoded


def write_fixture_package(root: Path) -> None:
    """Create the registered fixture package without replacing any file."""
    documents = registered_case_documents()
    manifest = serialized_manifest()
    root.mkdir(parents=True, exist_ok=False)
    cases_root = root / "cases"
    cases_root.mkdir()
    for case in CASES:
        path = root / PurePosixPath(case.relative_path)
        with path.open("xb") as output:
            output.write(documents[case.case_id])
            output.flush()
            os.fsync(output.fileno())
    manifest_path = root / "manifest.json"
    with manifest_path.open("xb") as output:
        output.write(manifest)
        output.flush()
        os.fsync(output.fileno())
    if manifest_path.read_bytes() != manifest:
        raise StationXmlXsdReferenceError("fixture manifest read-back changed")


def _strict_json_object(pairs: list[tuple[str, Any]]) -> JsonObject:
    result: JsonObject = {}
    for key, value in pairs:
        if key in result:
            raise StationXmlXsdReferenceError("JSON object repeats a key")
        result[key] = value
    return result


def _read_bounded(path: Path, maximum: int, label: str) -> bytes:
    if path.is_symlink():
        raise StationXmlXsdReferenceError(f"{label} must not be a symbolic link")
    try:
        size = path.stat().st_size
    except OSError as error:
        raise StationXmlXsdReferenceError(f"{label} is unavailable") from error
    if size <= 0 or size > maximum:
        raise StationXmlXsdReferenceError(f"{label} size is outside its bound")
    try:
        value = path.read_bytes()
    except OSError as error:
        raise StationXmlXsdReferenceError(f"{label} could not be read") from error
    if len(value) != size:
        raise StationXmlXsdReferenceError(f"{label} changed while being read")
    return value


def _read_exact_schema(path: Path) -> bytes:
    schema = _read_bounded(path, FDSN_SCHEMA_BYTES, "StationXML schema")
    if len(schema) != FDSN_SCHEMA_BYTES:
        raise StationXmlXsdReferenceError("StationXML schema byte count changed")
    if hashlib.sha256(schema).hexdigest() != FDSN_SCHEMA_SHA256:
        raise StationXmlXsdReferenceError("StationXML schema identity changed")
    return schema


def _bounded_directory_entries(path: Path, maximum: int, label: str) -> list[Path]:
    if path.is_symlink():
        raise StationXmlXsdReferenceError(f"{label} must not be a symbolic link")
    entries: list[Path] = []
    try:
        for entry in path.iterdir():
            entries.append(entry)
            if len(entries) > maximum:
                raise StationXmlXsdReferenceError(
                    f"{label} entry count exceeds its bound"
                )
    except OSError as error:
        raise StationXmlXsdReferenceError(f"{label} is unavailable") from error
    return entries


def _fixture_package_inventory(root: Path) -> set[str]:
    actual_files: set[str] = set()
    root_entries = _bounded_directory_entries(root, 3, "fixture package inventory")
    cases_root = root / "cases"
    for entry in root_entries:
        if entry.is_symlink():
            raise StationXmlXsdReferenceError(
                "fixture package contains a symbolic link"
            )
        if entry.name == "cases" and entry.is_dir():
            continue
        if entry.name in {"manifest.json", "reference.json"} and entry.is_file():
            actual_files.add(entry.name)
            continue
        raise StationXmlXsdReferenceError("fixture package file inventory changed")

    for entry in _bounded_directory_entries(cases_root, MAX_CASES, "fixture cases"):
        if entry.is_symlink() or not entry.is_file():
            raise StationXmlXsdReferenceError(
                "fixture package contains an unsafe case entry"
            )
        actual_files.add(f"cases/{entry.name}")

    allowed_files = {"manifest.json", "reference.json"}
    allowed_files.update(case.relative_path for case in CASES)
    required_files = allowed_files - {"reference.json"}
    if actual_files - allowed_files or not required_files.issubset(actual_files):
        raise StationXmlXsdReferenceError("fixture package file inventory changed")
    return actual_files


def _load_manifest(root: Path) -> tuple[JsonObject, list[tuple[JsonObject, bytes]]]:
    _fixture_package_inventory(root)
    manifest_bytes = _read_bounded(
        root / "manifest.json", MAX_MANIFEST_BYTES, "fixture manifest"
    )
    if manifest_bytes != serialized_manifest():
        raise StationXmlXsdReferenceError("fixture manifest bytes changed")
    try:
        parsed = json.loads(manifest_bytes, object_pairs_hook=_strict_json_object)
    except (json.JSONDecodeError, UnicodeDecodeError) as error:
        raise StationXmlXsdReferenceError(
            "fixture manifest is not strict JSON"
        ) from error
    if not isinstance(parsed, dict):
        raise StationXmlXsdReferenceError("fixture manifest root is not an object")
    manifest = cast(JsonObject, parsed)
    expected_manifest = build_manifest()
    if manifest != expected_manifest:
        raise StationXmlXsdReferenceError("fixture manifest content changed")
    cases_value = manifest.get("cases")
    if not isinstance(cases_value, list) or not 1 <= len(cases_value) <= MAX_CASES:
        raise StationXmlXsdReferenceError("fixture case count is outside its bound")

    registered_documents = registered_case_documents()
    observed: list[tuple[JsonObject, bytes]] = []
    total = 0
    seen: set[str] = set()
    for item in cases_value:
        if not isinstance(item, dict):
            raise StationXmlXsdReferenceError("fixture case is not an object")
        case = cast(JsonObject, item)
        case_id = case.get("case_id")
        relative = case.get("relative_path")
        if (
            not isinstance(case_id, str)
            or CASE_ID_PATTERN.fullmatch(case_id) is None
            or case_id in seen
            or not isinstance(relative, str)
            or relative != f"cases/{case_id}.xml"
        ):
            raise StationXmlXsdReferenceError("fixture case identity is unsafe")
        seen.add(case_id)
        pure = PurePosixPath(relative)
        if pure.is_absolute() or ".." in pure.parts:
            raise StationXmlXsdReferenceError("fixture case path is unsafe")
        document = _read_bounded(root / pure, MAX_CASE_BYTES, "fixture case")
        total += len(document)
        if total > MAX_TOTAL_CASE_BYTES:
            raise StationXmlXsdReferenceError(
                "fixture bytes exceed the aggregate bound"
            )
        if (
            case.get("bytes") != len(document)
            or case.get("sha256") != hashlib.sha256(document).hexdigest()
            or registered_documents.get(case_id) != document
        ):
            raise StationXmlXsdReferenceError("fixture case evidence changed")
        observed.append((case, document))

    return manifest, observed


def _secure_parser() -> etree.XMLParser:
    return etree.XMLParser(
        resolve_entities=False,
        no_network=True,
        load_dtd=False,
        dtd_validation=False,
        recover=False,
        huge_tree=False,
        remove_comments=False,
        remove_pis=False,
        strip_cdata=False,
    )


def _compile_schema(schema: bytes) -> etree.XMLSchema:
    try:
        document = etree.fromstring(schema, parser=_secure_parser())
        return etree.XMLSchema(document)
    except (etree.XMLSyntaxError, etree.XMLSchemaParseError) as error:
        raise StationXmlXsdReferenceError(
            "exact StationXML schema could not be compiled"
        ) from error


def _xsd_verdict(validator: etree.XMLSchema, document: bytes) -> bool:
    try:
        parsed = etree.fromstring(document, parser=_secure_parser())
    except etree.XMLSyntaxError:
        return False
    try:
        valid = bool(validator.validate(parsed))
    except etree.XMLSchemaError as error:
        raise StationXmlXsdReferenceError(
            "XSD validator could not produce a verdict"
        ) from error
    if len(validator.error_log) > MAX_DIAGNOSTICS_PER_CASE:
        raise StationXmlXsdReferenceError("XSD diagnostics exceed their count bound")
    return valid


def _reference_without_summary(
    manifest: JsonObject,
    cases: list[tuple[JsonObject, bytes]],
    validator: etree.XMLSchema,
) -> JsonObject:
    runtime_lxml_version = ".".join(str(part) for part in etree.LXML_VERSION[:3])
    if runtime_lxml_version != LXML_VERSION:
        raise StationXmlXsdReferenceError("lxml validator version changed")
    results: list[JsonObject] = []
    quadrants = {
        "xsd_valid_semantic_admitted": 0,
        "xsd_valid_semantic_rejected": 0,
        "xsd_invalid_semantic_rejected": 0,
        "xsd_invalid_semantic_admitted": 0,
    }
    for case, document in cases:
        xsd_valid = _xsd_verdict(validator, document)
        if xsd_valid is not case["registered_xsd_valid"]:
            raise StationXmlXsdReferenceError("registered XSD verdict changed")
        semantic_admitted = cast(bool, case["registered_semantic_admitted"])
        quadrant = ("xsd_valid" if xsd_valid else "xsd_invalid") + (
            "_semantic_admitted" if semantic_admitted else "_semantic_rejected"
        )
        quadrants[quadrant] += 1
        results.append(
            {
                "case_id": case["case_id"],
                "fixture_bytes": case["bytes"],
                "fixture_sha256": case["sha256"],
                "xsd_valid": xsd_valid,
                "registered_semantic_admitted": semantic_admitted,
                "registered_semantic_category": case["registered_semantic_category"],
                "stricter_policy_basis": case["stricter_policy_basis"],
                "quadrant": quadrant,
            }
        )
    return {
        "schema_version": REFERENCE_SCHEMA,
        "reference_identity": REFERENCE_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "qualification": QUALIFICATION,
        "schema_reference": manifest["schema_reference"],
        "fixture_manifest_sha256": hashlib.sha256(serialized_manifest()).hexdigest(),
        "validator": {
            "implementation": "lxml",
            "version": runtime_lxml_version,
            "engine": "libxml2_xsd_1_0",
            "network_access": False,
            "diagnostic_text_retained": False,
            "production_dependency": False,
        },
        "cases": results,
        "aggregate": {
            "case_count": len(results),
            "quadrants": quadrants,
            "all_registered_xsd_verdicts_match": True,
            "xsd_invalid_semantic_admitted_count": quadrants[
                "xsd_invalid_semantic_admitted"
            ],
        },
        "claim_limits": {
            "provider_metadata_correctness": False,
            "inventory_completeness": False,
            "response_calibration": False,
            "live_retrieval": False,
            "latency_performance": False,
            "scientific_performance": False,
            "warning_capability": False,
            "operational_qualification": False,
        },
        "network_access": False,
        "provider_data": False,
        "schema_bytes_committed": False,
    }


def run_reference(schema_path: Path, fixture_root: Path) -> JsonObject:
    """Run the exact no-network XSD reference over the registered fixtures."""
    schema = _read_exact_schema(schema_path)
    validator = _compile_schema(schema)
    manifest, cases = _load_manifest(fixture_root)
    result = _reference_without_summary(manifest, cases, validator)
    result["deterministic_summary_sha256"] = canonical_sha256(result)
    if result["aggregate"]["xsd_invalid_semantic_admitted_count"] != 0:
        raise StationXmlXsdReferenceError(
            "an XSD-invalid fixture is registered as semantically admitted"
        )
    return result


def serialized_reference(schema_path: Path, fixture_root: Path) -> bytes:
    """Return bounded canonical reference evidence bytes."""
    encoded = _pretty_json(run_reference(schema_path, fixture_root))
    if len(encoded) > MAX_REFERENCE_BYTES:
        raise StationXmlXsdReferenceError("XSD reference exceeds its byte bound")
    return encoded


def _write_no_clobber(path: Path, value: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=".stationxml-xsd-reference-", dir=path.parent
    )
    temporary = Path(temporary_name)
    linked = False
    try:
        with os.fdopen(descriptor, "wb") as output:
            output.write(value)
            output.flush()
            os.fsync(output.fileno())
        if temporary.read_bytes() != value:
            raise StationXmlXsdReferenceError("temporary output read-back changed")
        try:
            os.link(temporary, path)
            linked = True
        except FileExistsError as error:
            raise StationXmlXsdReferenceError("output already exists") from error
        if path.read_bytes() != value:
            raise StationXmlXsdReferenceError("output read-back changed")
    except BaseException:
        if linked:
            path.unlink(missing_ok=True)
        raise
    finally:
        temporary.unlink(missing_ok=True)


def main() -> int:
    """Run the caller-supplied exact schema and create one immutable result."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--schema", type=Path, required=True)
    parser.add_argument("--fixture-root", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        _write_no_clobber(
            args.output, serialized_reference(args.schema, args.fixture_root)
        )
    except (OSError, StationXmlXsdReferenceError) as error:
        print(f"stationxml XSD reference failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
