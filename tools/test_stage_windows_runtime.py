# SPDX-License-Identifier: GPL-3.0-only

import json
import struct
from io import BytesIO
from pathlib import Path
from runpy import run_path
from subprocess import CalledProcessError
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch
from zipfile import ZipFile

staging = run_path(Path(__file__).with_name("stage-windows-runtime.py"))
verify_region_geography = staging["verify_region_geography"]
stage = staging["stage"]
digest_bytes = staging["digest_bytes"]


class RegionGeographyTest(TestCase):
    def setUp(self):
        self.station = {
            "id": "XF.SCA1.00", "lat": 34.42, "lon": -118.52,
            "channels": ["HHZ", "HHN", "HHE"],
        }
        self.region = {
            "id": "southern-california", "extent": [-121.2, 31.55, -115.1, 36.4],
            "stations": [self.station],
        }

    def verify(self, east_latitude=34.42):
        channels = "".join(
            f'<Channel code="{code}" locationCode="00">'
            f'<Latitude>{east_latitude if code == "HHE" else 34.42}</Latitude>'
            '<Longitude>-118.52</Longitude></Channel>'
            for code in self.station["channels"]
        )
        metadata = (
            '<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1">'
            '<Network code="XF"><Station code="SCA1">'
            '<Latitude>34.42</Latitude><Longitude>-118.52</Longitude>'
            f'{channels}</Station></Network></FDSNStationXML>'
        )
        with ZipFile(BytesIO(), "w") as archive:
            archive.writestr("stations.xml", metadata)
            verify_region_geography(archive, "stations.xml", self.region)

    def test_catalog_matches_original_station_position(self):
        self.verify()
        self.station["lat"] = 34.67
        with self.assertRaisesRegex(ValueError, "position differs from StationXML"):
            self.verify()

    def test_extent_must_contain_the_station(self):
        self.region["extent"][2] = -119.0
        with self.assertRaisesRegex(ValueError, "outside the region extent"):
            self.verify()

    def test_channel_coordinates_must_agree_with_the_catalog(self):
        with self.assertRaisesRegex(ValueError, "position differs from StationXML"):
            self.verify(east_latitude=34.43)


class OfflineLauncherStageTest(TestCase):
    def setUp(self):
        folder = TemporaryDirectory(prefix="offline launcher ")
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.archive = self.root / "rehearsal.zip"
        self.manifest_pin = digest_bytes(b"independent rehearsal manifest")
        self.pe = bytearray(90)
        self.pe[:2] = b"MZ"
        struct.pack_into("<I", self.pe, 60, 64)
        self.pe[64:70] = b"PE\0\0\x64\x86"
        self.pe[88:90] = b"\x0b\x02"
        self.launcher_pe = self.pe + b"authored launcher fixture"
        self.inputs = {"eewd.exe": self.pe, "eew-console.exe": self.pe, "regions.json": b"catalog"}
        manifest = {
            "commit": "a" * 40, "tree": "b" * 40,
            "target": "x86_64-pc-windows-msvc", "release_stage": "R0 local offline development",
        }
        members = {
            name: {"path": name, "bytes": len(data), "sha256": digest_bytes(data)}
            for name, data in self.inputs.items()
        }
        verified_zip = patch.dict(
            stage.__globals__, {"verify_zip": lambda *_: (dict(manifest), members, set(members), b"{}\n")},
        )
        verified_zip.start()
        self.addCleanup(verified_zip.stop)
        with ZipFile(self.archive, "w") as archive:
            for name, data in self.inputs.items():
                archive.writestr(f"payload/{name}", data)

    def stage(self, name, *, launcher_manifest_sha256=None):
        return stage(
            self.archive, digest_bytes(self.archive.read_bytes()), self.manifest_pin,
            self.root / name, launcher_manifest_sha256=launcher_manifest_sha256,
        )

    def test_opt_in_build_and_legacy_stage_keep_identical_pins(self):
        def compile_fixture(command, **_):
            if command[1] == "--build":
                build_root = Path(command[2])
                self.assertTrue(build_root.is_relative_to(self.root))
                release = build_root / "Release"
                release.mkdir(parents=True)
                (release / "ShakeMon.exe").write_bytes(self.launcher_pe)

        with patch("subprocess.run", side_effect=compile_fixture) as run:
            legacy = self.stage("legacy")
            run.assert_not_called()
            opted_in = self.stage("launchable", launcher_manifest_sha256=legacy["staged_manifest_sha256"])

        self.assertEqual(opted_in, legacy)
        setup, build = [call.args[0] for call in run.call_args_list]
        self.assertEqual(setup[0:2], ["cmake", "-S"])
        self.assertTrue(Path(setup[2], "CMakeLists.txt").is_file())
        self.assertEqual(setup[3:9], ["-B", build[2], "-G", "Visual Studio 17 2022", "-A", "x64"])
        self.assertEqual(build, [
            "cmake", "--build", build[2], "--config", "Release", "--target", "ShakeMon", "--parallel", "1",
        ])
        prefix = "-DSHAKEMON_STAGED_MANIFEST="
        self.assertTrue(setup[9].startswith(prefix))
        manifest = Path(setup[9].removeprefix(prefix))
        self.assertEqual(manifest.name, "package-manifest.json")
        self.assertEqual(manifest.parent.parent.parent, Path(build[2]).parent)
        self.assertIn(" ", str(manifest))
        self.assertEqual(setup[10], f"-DSHAKEMON_STAGED_MANIFEST_SHA256={legacy['staged_manifest_sha256']}")

        for name in ("payload/package-manifest.json", "stage-receipt.json"):
            self.assertEqual((self.root / "legacy" / name).read_bytes(),
                             (self.root / "launchable" / name).read_bytes())
        payload = self.root / "launchable/payload"
        self.assertEqual((payload / "ShakeMon.exe").read_bytes(), self.launcher_pe)
        self.assertFalse((self.root / "legacy/payload/ShakeMon.exe").exists())
        self.assertFalse((self.root / "legacy/launcher-receipt.json").exists())
        self.assertEqual(json.loads((payload / "package-manifest.json").read_bytes())["files"], [
            {"path": name, "bytes": len(data), "sha256": digest_bytes(data)}
            for name, data in sorted((self.inputs | {"build-provenance.json": b"{}\n"}).items())
        ])
        self.assertEqual(json.loads((payload.parent / "launcher-receipt.json").read_bytes()), {
            "stage_receipt_sha256": digest_bytes((payload.parent / "stage-receipt.json").read_bytes()),
            "staged_manifest_sha256": legacy["staged_manifest_sha256"],
            "launcher": {
                "path": "payload/ShakeMon.exe", "bytes": len(self.launcher_pe),
                "sha256": digest_bytes(self.launcher_pe),
            },
        })

    def test_failed_launcher_build_leaves_no_stage(self):
        staged = self.stage("legacy")
        with patch("subprocess.run", side_effect=CalledProcessError(1, ["cmake"])):
            with self.assertRaises(CalledProcessError):
                self.stage("incomplete", launcher_manifest_sha256=staged["staged_manifest_sha256"])
        self.assertFalse((self.root / "incomplete").exists())
        self.assertEqual(set(self.root.iterdir()), {self.archive, self.root / "legacy"})

    def test_different_staged_inputs_refuse_before_cmake(self):
        with patch("subprocess.run") as run:
            with self.assertRaisesRegex(ValueError, "verified picker-compatible manifest"):
                self.stage("incompatible", launcher_manifest_sha256="0" * 64)
            run.assert_not_called()
        self.assertFalse((self.root / "incompatible").exists())
