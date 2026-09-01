from __future__ import annotations

import json
import shutil
from pathlib import Path

import pytest

from eew_reference import miniseed_profile_qualification as qualification

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
CORPUS_ROOT = REPOSITORY_ROOT / "tests" / "fixtures" / "miniseed-differential" / "v2"


def test_locked_obspy_snapshot_recomputes_byte_exactly() -> None:
    assert (
        qualification.serialized_snapshot(CORPUS_ROOT)
        == (CORPUS_ROOT / qualification.SNAPSHOT_FILE).read_bytes()
    )


def test_snapshot_retains_all_six_profiles_and_narrow_claims() -> None:
    snapshot = qualification.build_snapshot(CORPUS_ROOT)
    assert snapshot["schema_version"] == qualification.SNAPSHOT_SCHEMA
    assert snapshot["registration_sha256"] == qualification.REGISTRATION_SHA256
    assert snapshot["case_count"] == 7
    observations = snapshot["observations"]
    assert isinstance(observations, list)
    assert {row["signature_id"] for row in observations} == {
        "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d",
        "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766",
        "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
        "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b",
        "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35",
        "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13",
    }
    assert {row["sample_count"] for row in observations} >= {4, 200, 692}
    assert {row["timing_quality"] for row in observations} == {80, 90, 100}
    assert {row["frame_count"] for row in observations} == {1, 2, 3, 5, 6, 7}
    assert {row["blockette_1001_reserved"] for row in observations} == {0, 70}
    assert all(row["status"] == "accept" for row in observations)
    assert all(row["warnings"] == [] for row in observations)
    assert set(snapshot["claim_limits"].values()) == {False}


def test_snapshot_generation_is_no_clobber(tmp_path: Path) -> None:
    output = tmp_path / "snapshot.json"
    qualification.write_snapshot(CORPUS_ROOT, output)
    with pytest.raises(FileExistsError):
        qualification.write_snapshot(CORPUS_ROOT, output)


def test_raw_identity_and_manifest_mutations_fail_closed(tmp_path: Path) -> None:
    changed_record = tmp_path / "changed-record"
    shutil.copytree(CORPUS_ROOT, changed_record)
    record = next((changed_record / "records").glob("exp0016-*.mseed"))
    encoded = bytearray(record.read_bytes())
    encoded[62] ^= 1
    record.write_bytes(encoded)
    with pytest.raises(
        qualification.MiniSeedProfileQualificationError, match="raw identity"
    ):
        qualification.build_snapshot(changed_record)

    changed_manifest = tmp_path / "changed-manifest"
    shutil.copytree(CORPUS_ROOT, changed_manifest)
    manifest_path = changed_manifest / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["exp0016_registration_sha256"] = "0" * 64
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    with pytest.raises(
        qualification.MiniSeedProfileQualificationError, match="registration"
    ):
        qualification.build_snapshot(changed_manifest)


def test_duplicate_manifest_keys_fail_closed(tmp_path: Path) -> None:
    changed = tmp_path / "duplicate"
    shutil.copytree(CORPUS_ROOT, changed)
    manifest_path = changed / "manifest.json"
    encoded = manifest_path.read_bytes()
    manifest_path.write_bytes(
        encoded.replace(
            b'{\n  "schema":', b'{\n  "schema": "duplicate",\n  "schema":', 1
        )
    )
    with pytest.raises(
        qualification.MiniSeedProfileQualificationError, match="repeats key"
    ):
        qualification.build_snapshot(changed)
