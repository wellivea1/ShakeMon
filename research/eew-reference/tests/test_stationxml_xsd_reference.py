from __future__ import annotations

import json
import os
import shutil
import sys
from pathlib import Path

import pytest
from lxml import etree  # type: ignore[import-untyped]

from eew_reference import stationxml_xsd_reference as reference
from eew_reference.canonical import canonical_sha256

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
COMMITTED_ROOT = (
    REPOSITORY_ROOT / "tests" / "fixtures" / "stationxml-xsd-reference" / "v1"
)
SCHEMA_ENVIRONMENT_VARIABLE = "EEW_FDSN_STATIONXML_1_2_XSD"


def _committed_files(root: Path) -> dict[str, bytes]:
    return {
        path.relative_to(root).as_posix(): path.read_bytes()
        for path in root.rglob("*")
        if path.is_file() and path.name != "reference.json"
    }


def _schema_from_environment() -> Path:
    value = os.environ.get(SCHEMA_ENVIRONMENT_VARIABLE)
    if value is None:
        pytest.skip(f"set {SCHEMA_ENVIRONMENT_VARIABLE} to the exact local FDSN schema")
    return Path(value)


def test_generated_fixture_package_is_byte_exact(tmp_path: Path) -> None:
    generated = tmp_path / "package"
    reference.write_fixture_package(generated)

    assert _committed_files(generated) == _committed_files(COMMITTED_ROOT)


def test_fixture_package_generation_is_no_clobber(tmp_path: Path) -> None:
    generated = tmp_path / "package"
    reference.write_fixture_package(generated)

    with pytest.raises(FileExistsError):
        reference.write_fixture_package(generated)


def test_committed_reference_is_bounded_value_free_and_complete() -> None:
    encoded = (COMMITTED_ROOT / "reference.json").read_bytes()
    assert 0 < len(encoded) <= reference.MAX_REFERENCE_BYTES
    result = json.loads(encoded)

    assert result["schema_version"] == reference.REFERENCE_SCHEMA
    assert result["reference_identity"] == reference.REFERENCE_IDENTITY
    assert result["evidence_class"] == reference.EVIDENCE_CLASS
    assert result["schema_reference"]["sha256"] == reference.FDSN_SCHEMA_SHA256
    assert result["schema_reference"]["license_expression"] == "UNKNOWN"
    assert result["schema_reference"]["schema_bytes_committed"] is False
    assert result["validator"] == {
        "diagnostic_text_retained": False,
        "engine": "libxml2_xsd_1_0",
        "implementation": "lxml",
        "network_access": False,
        "production_dependency": False,
        "version": reference.LXML_VERSION,
    }
    assert result["aggregate"] == {
        "all_registered_xsd_verdicts_match": True,
        "case_count": 13,
        "quadrants": {
            "xsd_invalid_semantic_admitted": 0,
            "xsd_invalid_semantic_rejected": 9,
            "xsd_valid_semantic_admitted": 2,
            "xsd_valid_semantic_rejected": 2,
        },
        "xsd_invalid_semantic_admitted_count": 0,
    }
    assert len(result["cases"]) == len(reference.CASES)
    assert set(result["claim_limits"].values()) == {False}
    assert result["network_access"] is False
    assert result["provider_data"] is False
    assert result["schema_bytes_committed"] is False
    assert result["deterministic_summary_sha256"] == canonical_sha256(
        {
            key: value
            for key, value in result.items()
            if key != "deterministic_summary_sha256"
        }
    )

    forbidden_keys = {
        "diagnostic",
        "diagnostics",
        "document",
        "provider_metadata",
        "schema_bytes",
        "xml",
    }

    def assert_value_free(value: object) -> None:
        if isinstance(value, dict):
            assert forbidden_keys.isdisjoint(value)
            for child in value.values():
                assert_value_free(child)
        elif isinstance(value, list):
            for child in value:
                assert_value_free(child)
        elif isinstance(value, str):
            assert "<FDSNStationXML" not in value

    assert_value_free(result)


@pytest.mark.requires_fdsn_stationxml_xsd
def test_exact_schema_regenerates_committed_reference() -> None:
    schema = _schema_from_environment()

    assert (
        reference.serialized_reference(schema, COMMITTED_ROOT)
        == (COMMITTED_ROOT / "reference.json").read_bytes()
    )


def test_schema_identity_is_checked_before_fixture_access(tmp_path: Path) -> None:
    wrong_schema = tmp_path / "wrong.xsd"
    wrong_schema.write_bytes(b"x" * reference.FDSN_SCHEMA_BYTES)

    with pytest.raises(reference.StationXmlXsdReferenceError, match="identity"):
        reference.run_reference(wrong_schema, tmp_path / "missing-fixtures")


def test_fixture_hash_and_inventory_mutations_fail_closed(tmp_path: Path) -> None:
    changed_case = tmp_path / "changed-case"
    shutil.copytree(COMMITTED_ROOT, changed_case)
    case_path = changed_case / "cases" / "valid_stationxml_1_2.xml"
    case_bytes = case_path.read_bytes()
    case_path.write_bytes(case_bytes.replace(b"DIF01", b"DIF02", 1))
    with pytest.raises(reference.StationXmlXsdReferenceError, match="evidence"):
        reference._load_manifest(changed_case)

    extra_file = tmp_path / "extra-file"
    shutil.copytree(COMMITTED_ROOT, extra_file)
    (extra_file / "unexpected.txt").write_text("unexpected", encoding="utf-8")
    with pytest.raises(reference.StationXmlXsdReferenceError, match="inventory"):
        reference._load_manifest(extra_file)

    nested_entry = tmp_path / "nested-entry"
    shutil.copytree(COMMITTED_ROOT, nested_entry)
    (nested_entry / "cases" / "nested").mkdir()
    with pytest.raises(reference.StationXmlXsdReferenceError, match="unsafe"):
        reference._load_manifest(nested_entry)


def test_manifest_and_duplicate_json_keys_fail_closed(tmp_path: Path) -> None:
    changed = tmp_path / "changed-manifest"
    shutil.copytree(COMMITTED_ROOT, changed)
    manifest_path = changed / "manifest.json"
    manifest_path.write_bytes(manifest_path.read_bytes().replace(b'"v1.2"', b'"v1.3"'))
    with pytest.raises(reference.StationXmlXsdReferenceError, match="manifest bytes"):
        reference._load_manifest(changed)

    with pytest.raises(reference.StationXmlXsdReferenceError, match="repeats a key"):
        reference._strict_json_object([("same", 1), ("same", 2)])


def test_secure_parser_does_not_load_external_entities(tmp_path: Path) -> None:
    secret = tmp_path / "secret.txt"
    secret.write_text("must-not-be-loaded", encoding="utf-8")
    schema = b"""\
<xs:schema xmlns:xs="http://www.w3.org/2001/XMLSchema">
  <xs:element name="root" type="xs:string"/>
</xs:schema>
"""
    document = (
        '<!DOCTYPE root [<!ENTITY external SYSTEM "'
        + secret.as_uri()
        + '">]><root>&external;</root>'
    ).encode()
    parsed = etree.fromstring(document, parser=reference._secure_parser())

    assert parsed.text is None
    assert b"must-not-be-loaded" not in etree.tostring(parsed)
    with pytest.raises(
        reference.StationXmlXsdReferenceError, match="could not produce a verdict"
    ):
        reference._xsd_verdict(reference._compile_schema(schema), document)


def test_cli_output_is_atomic_and_no_clobber(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "result.json"
    monkeypatch.setattr(reference, "serialized_reference", lambda *_args: b"{}\n")
    monkeypatch.setattr(
        sys,
        "argv",
        [
            "eew-stationxml-xsd-reference",
            "--schema",
            str(tmp_path / "unused.xsd"),
            "--fixture-root",
            str(tmp_path / "unused-fixtures"),
            "--output",
            str(output),
        ],
    )

    assert reference.main() == 0
    assert output.read_bytes() == b"{}\n"
    assert reference.main() == 1
    assert output.read_bytes() == b"{}\n"


def test_atomic_output_failure_leaves_no_destination(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "result.json"

    def fail_link(_source: Path, _destination: Path) -> None:
        raise OSError("simulated promotion failure")

    monkeypatch.setattr(os, "link", fail_link)
    with pytest.raises(OSError, match="simulated promotion failure"):
        reference._write_no_clobber(output, b"complete\n")

    assert not output.exists()
    assert list(tmp_path.iterdir()) == []


def test_reference_output_limit_fails_closed(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(
        reference,
        "run_reference",
        lambda *_args: {"oversized": "x" * reference.MAX_REFERENCE_BYTES},
    )

    with pytest.raises(reference.StationXmlXsdReferenceError, match="byte bound"):
        reference.serialized_reference(tmp_path / "schema", tmp_path / "fixtures")
