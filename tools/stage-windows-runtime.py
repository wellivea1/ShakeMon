# SPDX-License-Identifier: GPL-3.0-only
"""Stage verified offline Windows runtime files from the developer rehearsal ZIP."""

import argparse
import hashlib
import json
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
from pathlib import Path
from xml.etree import ElementTree
from zipfile import BadZipFile, ZipFile

TARGET = "x86_64-pc-windows-msvc"
REGIONS = {"southern-california", "metropolitan-france"}
BINARIES = {"eew-console.exe", "eewd.exe"}
ROOT_FILES = BINARIES | {"LICENSE", "NOTICE", "regions.json"}
SOURCE_MANIFEST = "payload/package-manifest.json"
BUILD_PROVENANCE = "build-provenance.json"
DEVELOPER_FILES = {"Install-ShakeMon.ps1", "START-HERE.txt"}
DEVELOPER_LAUNCHER = "Start-ShakeMon.ps1"
OFFLINE_STAGE = "R0 local offline development"
LIVE_TESTER_STAGE = "Bounded regional development tester"
RELEASE_STAGES = {OFFLINE_STAGE, LIVE_TESTER_STAGE}
MAXIMUM_ARCHIVE_BYTES = 512 * 1024**2
MAXIMUM_JSON_BYTES = 1024**2
MAXIMUM_STATIONXML_BYTES = 16 * 1024**2
STATIONXML = {"s": "http://www.fdsn.org/xml/station/1"}
SHA256 = re.compile(r"[0-9a-f]{64}")


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest_bytes(data):
    return hashlib.sha256(data).hexdigest()


def read_json(archive, name):
    def distinct_fields(pairs):
        fields = dict(pairs)
        require(len(fields) == len(pairs), f"duplicate JSON field in {name}")
        return fields

    info = archive.getinfo(name)
    require(info.file_size <= MAXIMUM_JSON_BYTES, f"oversized JSON in {name}")
    data = archive.read(info)
    return data, json.loads(data, object_pairs_hook=distinct_fields)


def read_inventory(rows, name):
    inventory = {row[name]: row for row in rows}
    require(len(inventory) == len(rows), f"duplicate inventory {name}")
    for row in inventory.values():
        require(
            set(row) == {name, "bytes", "sha256"}
            and type(row["bytes"]) is int and row["bytes"] > 0
            and SHA256.fullmatch(row["sha256"]),
            f"invalid inventory row for {row[name]}",
        )
    return inventory


def verify_region_geography(archive, metadata_path, region):
    region_id = region["id"]
    extent = region["extent"]
    require(
        isinstance(extent, list) and len(extent) == 4
        and all(type(value) in (int, float) for value in extent),
        f"invalid region extent in {region_id}",
    )
    west, south, east, north = extent
    require(
        -180 <= west < east <= 180 and -90 <= south < north <= 90,
        f"invalid region extent in {region_id}",
    )

    info = archive.getinfo(metadata_path)
    require(info.file_size <= MAXIMUM_STATIONXML_BYTES, f"oversized StationXML in {region_id}")
    with archive.open(info) as source:
        stations = ElementTree.parse(source).findall("s:Network[@code='XF']/s:Station", STATIONXML)
    metadata_stations = {node.attrib["code"]: node for node in stations}
    require(
        len(metadata_stations) == len(stations) == len(region["stations"]),
        f"catalog station roster differs from StationXML in {region_id}",
    )
    for station in region["stations"]:
        station_id = station["id"]
        lat, lon = station["lat"], station["lon"]
        require(
            type(lat) in (int, float) and type(lon) in (int, float)
            and south <= lat <= north and west <= lon <= east,
            f"{station_id} is outside the region extent in {region_id}",
        )
        node = metadata_stations.get(station_id.split(".")[1])
        require(node is not None, f"{station_id} missing from StationXML in {region_id}")
        channels = node.findall("s:Channel[@locationCode='00']", STATIONXML)
        require(
            sorted(channel.attrib["code"] for channel in channels) == sorted(station["channels"]),
            f"{station_id} channels differ from StationXML in {region_id}",
        )
        for geometry in [node, *channels]:
            latitude = float(geometry.findtext("s:Latitude", namespaces=STATIONXML))
            longitude = float(geometry.findtext("s:Longitude", namespaces=STATIONXML))
            require(
                (latitude, longitude) == (lat, lon),
                f"{station_id} position differs from StationXML in {region_id}",
            )


def verify_regions(archive, members):
    _, regions = read_json(archive, "payload/regions.json")
    require(
        len(regions) == len(REGIONS) and {region["id"] for region in regions} == REGIONS,
        "expected the two authored offline regions",
    )
    allowed = set(ROOT_FILES)
    for region in regions:
        region_id = region["id"]
        require(
            set(region) == {
                "duration_s", "extent", "id", "label", "sample_rate_hz",
                "session_id", "session_path", "session_sha256", "stations",
            },
            f"unexpected catalog fields in {region_id}",
        )
        directory = f"sessions/{region_id}"
        descriptor_path = f"{directory}/session.json"
        require(region["session_path"] == descriptor_path, f"unexpected descriptor path in {region_id}")
        data, descriptor = read_json(archive, f"payload/{descriptor_path}")
        require(
            digest_bytes(data) == region["session_sha256"] == members[descriptor_path]["sha256"],
            f"catalog descriptor digest mismatch in {region_id}",
        )
        require(
            set(descriptor) == {
                "channels", "end_exclusive_unix_nanos", "endpoint", "evidence_class", "files",
                "metadata_source_url", "provider", "schema_version", "session_id", "start_unix_nanos",
            }
            and descriptor["schema_version"] == "eew.historical-session/2"
            and descriptor["provider"] == "shakemon-authored-offline"
            and descriptor["endpoint"] == "bundled-authored-replay"
            and descriptor["evidence_class"] == "synthetic_fault_injection"
            and descriptor["session_id"] == region["session_id"] == f"shakemon.authored.{region_id}"
            and descriptor["metadata_source_url"]
            == f"https://example.invalid/shakemon/authored/{region_id}/stations.xml"
            and region["sample_rate_hz"] == 100
            and region["duration_s"] == 12
            and descriptor["end_exclusive_unix_nanos"] - descriptor["start_unix_nanos"]
            == 12_000_000_000,
            f"unsupported authored replay contract in {region_id}",
        )

        waveforms = {}
        for station in region["stations"]:
            station_id = re.fullmatch(r"XF\.([A-Z0-9]{1,5})\.00", station["id"])
            require(
                set(station) == {"id", "lat", "lon", "channels"}
                and station_id and sorted(station["channels"]) == ["HHE", "HHN", "HHZ"],
                f"invalid authored station in {region_id}",
            )
            code = station_id.group(1)
            for channel in station["channels"]:
                waveforms[f"{code}-{channel}.mseed"] = f"FDSN:XF_{code}_00_H_H_{channel[-1]}"
        require(
            len(region["stations"]) == 3 and len(waveforms) == 9
            and descriptor["channels"] == list(waveforms.values()),
            f"catalog and descriptor channel identities differ in {region_id}",
        )
        files = {entry["path"]: entry for entry in descriptor["files"]}
        require(
            len(descriptor["files"]) == 10 and set(files) == set(waveforms) | {"stations.xml"},
            f"unexpected or duplicate authored replay files in {region_id}",
        )
        for name, reference in files.items():
            source = waveforms.get(name)
            expected = {"kind": "station_metadata", "path": name, "sha256": reference["sha256"]}
            if source is not None:
                expected.update(kind="waveform_object", canonical_source=source)
            path = f"{directory}/{name}"
            require(
                reference == expected and reference["sha256"] == members[path]["sha256"],
                f"replay reference does not match the package manifest for {path}",
            )
            allowed.add(path)
        verify_region_geography(archive, f"payload/{directory}/stations.xml", region)
        allowed.add(descriptor_path)
    return allowed


def verify_zip(archive, manifest_sha256):
    infos = archive.infolist()
    require(
        len(infos) <= 32 and sum(info.file_size for info in infos) <= MAXIMUM_ARCHIVE_BYTES,
        "rehearsal package exceeds the supported member or byte budget",
    )
    names = {info.filename for info in infos}
    require(len({name.casefold() for name in names}) == len(infos), "duplicate archive path")
    for info in infos:
        mode = stat.S_IFMT(info.external_attr >> 16)
        require(
            mode in (0, stat.S_IFREG)
            and not info.is_dir()
            and not (info.external_attr & 0x0400)
            and info.filename == info.orig_filename
            and not (info.flag_bits & 1),
            "archive members must be regular, unencrypted files",
        )
    raw, manifest = read_json(archive, SOURCE_MANIFEST)
    require(digest_bytes(raw) == manifest_sha256, "rehearsal manifest SHA-256 mismatch")
    require(
        set(manifest) == {"id", "commit", "tree", "target", "release_stage", "files"},
        "unsupported rehearsal manifest fields",
    )
    members = read_inventory(manifest["files"], "path")
    allowed = verify_regions(archive, members)
    require(
        set(members) == allowed | {DEVELOPER_LAUNCHER}
        and names == {f"payload/{path}" for path in members}
        | {SOURCE_MANIFEST, BUILD_PROVENANCE} | DEVELOPER_FILES,
        "unexpected file in the rehearsal package",
    )

    build_bytes, build = read_json(archive, BUILD_PROVENANCE)
    require(
        set(build) == {
            "commit", "tree", "toolchain", "target", "lockfile_sha256",
            "started_utc", "completed_utc", "binaries",
        }
        and manifest["target"] == build["target"] == TARGET
        and all(
            re.fullmatch(r"[0-9a-f]{40}", manifest[field]) and manifest[field] == build[field]
            for field in ("commit", "tree")
        )
        and manifest["id"] == f"0.1.0-test-{manifest['commit'][:8]}"
        and manifest["release_stage"] in RELEASE_STAGES
        and SHA256.fullmatch(build["lockfile_sha256"]),
        "unsupported or inconsistent development build provenance",
    )
    binaries = read_inventory(build["binaries"], "name")
    require(set(binaries) == BINARIES, "build provenance must describe the exact binary pair")
    for name, expected in binaries.items():
        require(
            all(expected[field] == members[name][field] for field in ("sha256", "bytes")),
            f"{name} does not match the paired build provenance",
        )
    return manifest, members, allowed, build_bytes


def verify_x64(path):
    with path.open("rb") as file:
        header = file.read(64)
        require(len(header) == 64 and header[:2] == b"MZ", f"{path.name} has no PE header")
        offset, = struct.unpack_from("<I", header, 60)
        require(64 <= offset <= path.stat().st_size - 26, f"{path.name} has an invalid PE offset")
        file.seek(offset)
        pe = file.read(26)
        require(
            pe[:6] == b"PE\0\0\x64\x86" and pe[24:26] == b"\x0b\x02",
            f"{path.name} is not a Windows x64 PE32+ image",
        )


def verified_member(archive, path, expected, destination):
    info = archive.getinfo(f"payload/{path}")
    require(info.file_size == expected["bytes"], f"size mismatch for {path}")
    sha256 = hashlib.sha256()
    with archive.open(info) as source:
        if destination is None:
            # Check the rehearsal launcher without retaining it in the payload.
            observed_sha256 = hashlib.file_digest(source, "sha256").hexdigest()
        else:
            destination.parent.mkdir(parents=True, exist_ok=True)
            with destination.open("xb") as output:
                for part in iter(lambda: source.read(1024**2), b""):
                    sha256.update(part)
                    output.write(part)
            observed_sha256 = sha256.hexdigest()
    require(observed_sha256 == expected["sha256"], f"digest mismatch for {path}")


def json_bytes(data):
    return (json.dumps(data, ensure_ascii=False, sort_keys=True, indent=2) + "\n").encode("utf-8")


def build_offline_launcher(payload, build, manifest_sha256):
    source = Path(__file__).resolve().with_name("windows-offline-launcher")
    manifest = (payload / "package-manifest.json").resolve()
    build = build.resolve()
    subprocess.run(
        [
            "cmake", "-S", str(source), "-B", str(build),
            "-G", "Visual Studio 17 2022", "-A", "x64",
            f"-DSHAKEMON_STAGED_MANIFEST={manifest}",
            f"-DSHAKEMON_STAGED_MANIFEST_SHA256={manifest_sha256}",
        ],
        check=True,
        stdout=sys.stderr,
    )
    subprocess.run(
        ["cmake", "--build", str(build), "--config", "Release", "--target", "ShakeMon", "--parallel", "1"],
        check=True,
        stdout=sys.stderr,
    )
    destination = payload / "ShakeMon.exe"
    with (build / "Release" / destination.name).open("rb") as binary, destination.open("xb") as output:
        shutil.copyfileobj(binary, output)
    verify_x64(destination)
    with destination.open("rb") as binary:
        launcher_sha256 = hashlib.file_digest(binary, "sha256").hexdigest()
    require(
        digest_bytes(manifest.read_bytes()) == manifest_sha256,
        "staged manifest changed during launcher build",
    )
    return {
        "path": f"payload/{destination.name}",
        "bytes": destination.stat().st_size,
        "sha256": launcher_sha256,
    }


def stage(archive_path, archive_sha256, manifest_sha256, output, *, launcher_manifest_sha256=None):
    require(SHA256.fullmatch(archive_sha256), "expected a lowercase ZIP SHA-256")
    require(SHA256.fullmatch(manifest_sha256), "expected a lowercase manifest SHA-256")
    require(
        launcher_manifest_sha256 is None or SHA256.fullmatch(launcher_manifest_sha256),
        "expected a lowercase picker-compatible staged manifest SHA-256",
    )
    require(not output.exists() and not output.is_symlink(), "staging destination already exists")
    with archive_path.open("rb") as source:
        require(archive_path.stat().st_size <= MAXIMUM_ARCHIVE_BYTES, "oversized rehearsal ZIP")
        require(hashlib.file_digest(source, "sha256").hexdigest() == archive_sha256, "ZIP SHA-256 mismatch")
        with ZipFile(source) as archive:
            manifest, members, allowed, build_bytes = verify_zip(archive, manifest_sha256)
            output.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.TemporaryDirectory(prefix=".windows-payload-", dir=output.parent) as workspace:
                staged = Path(workspace) / "stage"
                payload = staged / "payload"
                payload.mkdir(parents=True)
                for path, expected in sorted(members.items()):
                    destination = payload / path if path in allowed else None
                    verified_member(archive, path, expected, destination)
                for name in BINARIES:
                    verify_x64(payload / name)
                (payload / BUILD_PROVENANCE).write_bytes(build_bytes)
                staged_members = [members[path] for path in sorted(allowed)]
                staged_members.append({
                    "path": BUILD_PROVENANCE,
                    "bytes": len(build_bytes),
                    "sha256": digest_bytes(build_bytes),
                })
                manifest["files"] = sorted(staged_members, key=lambda entry: entry["path"])
                manifest_bytes = json_bytes(manifest)
                (payload / "package-manifest.json").write_bytes(manifest_bytes)
                receipt = {
                    "source_archive_sha256": archive_sha256,
                    "source_manifest_sha256": manifest_sha256,
                    "staged_manifest_sha256": digest_bytes(manifest_bytes),
                    "build_provenance_sha256": digest_bytes(build_bytes),
                    "commit": manifest["commit"],
                    "tree": manifest["tree"],
                    "target": manifest["target"],
                    "release_stage": manifest["release_stage"],
                    "manifest_members": len(staged_members),
                }
                receipt_bytes = json_bytes(receipt)
                (staged / "stage-receipt.json").write_bytes(receipt_bytes)
                if launcher_manifest_sha256 is not None:
                    require(
                        launcher_manifest_sha256 == receipt["staged_manifest_sha256"],
                        "stage differs from the verified picker-compatible manifest",
                    )
                    launcher_receipt = {
                        "stage_receipt_sha256": digest_bytes(receipt_bytes),
                        "staged_manifest_sha256": launcher_manifest_sha256,
                        "launcher": build_offline_launcher(
                            payload, Path(workspace) / "launcher-build", launcher_manifest_sha256,
                        ),
                    }
                    (staged / "launcher-receipt.json").write_bytes(json_bytes(launcher_receipt))
                source.seek(0)
                require(
                    hashlib.file_digest(source, "sha256").hexdigest() == archive_sha256,
                    "rehearsal ZIP changed during staging",
                )
                require(not output.exists() and not output.is_symlink(), "staging destination already exists")
                staged.rename(output)
    return receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("archive", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--archive-sha256", required=True)
    parser.add_argument("--manifest-sha256", required=True)
    parser.add_argument(
        "--build-offline-launcher", metavar="PICKER_STAGE_SHA256",
        help="Build the unsigned Windows x64 offline launcher for a verified picker-compatible staged manifest.",
    )
    args = parser.parse_args()
    try:
        receipt = stage(
            args.archive, args.archive_sha256, args.manifest_sha256, args.output,
            launcher_manifest_sha256=args.build_offline_launcher,
        )
    except (
        BadZipFile, ElementTree.ParseError, KeyError, OSError,
        subprocess.CalledProcessError, TypeError, ValueError,
    ) as error:
        print(f"Windows runtime staging refused: {error}", file=sys.stderr)
        return 1
    print(json_bytes(receipt).decode("utf-8").rstrip())
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
