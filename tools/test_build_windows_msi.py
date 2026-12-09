# SPDX-License-Identifier: GPL-3.0-only

import hashlib
import json
import struct
from pathlib import Path
from runpy import run_path
from tempfile import TemporaryDirectory
from unittest import TestCase
from xml.etree import ElementTree

builder = run_path(Path(__file__).with_name("build-windows-msi.py"))
snapshot_stage = builder["snapshot_stage"]
write_payload_authoring = builder["write_payload_authoring"]
check_version = builder["check_version"]


class MsiStageTest(TestCase):
    def setUp(self):
        scratch = TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        stage = self.root / "stage"
        self.payload = stage / "payload"

        def put(path, content):
            data = content if isinstance(content, bytes) else json.dumps(content).encode()
            target = stage / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
            return {"path": path, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}

        pe = bytearray(90)
        pe[:2] = b"MZ"
        struct.pack_into("<I", pe, 60, 64)
        pe[64:70] = b"PE\0\0\x64\x86"
        pe[88:90] = b"\x0b\x02"
        files = {file: b"authored test" for file in ("LICENSE", "NOTICE", "regions.json", "build-provenance.json")}
        files.update({"eewd.exe": bytes(pe), "eew-console.exe": bytes(pe)})
        for region in ("metropolitan-france", "southern-california"):
            session = {"session.json", "stations.xml"}
            session.update(f"TEST{station}-HH{channel}.mseed" for station in range(3) for channel in "ENZ")
            for member in session:
                files[f"sessions/{region}/{member}"] = b"authored test"
        inventory = []
        for path, content in sorted(files.items()):
            entry = put(f"payload/{path}", content)
            inventory.append({**entry, "path": path})
        identity = {
            "commit": "a" * 40, "tree": "b" * 40, "target": "x86_64-pc-windows-msvc",
            "release_stage": "R0 local offline development",
        }
        manifest = put("payload/package-manifest.json", {**identity, "files": inventory})
        stage_receipt = put("stage-receipt.json", {
            **identity, "manifest_members": len(inventory), "staged_manifest_sha256": manifest["sha256"],
            "build_provenance_sha256": hashlib.sha256(files["build-provenance.json"]).hexdigest(),
        })
        self.receipt_pin = put("launcher-receipt.json", {
            "stage_receipt_sha256": stage_receipt["sha256"], "staged_manifest_sha256": manifest["sha256"],
            "launcher": put("payload/ShakeMon.exe", bytes(pe)),
        })["sha256"]

    def test_exact_inventory_drives_authoring(self):
        (self.payload / "private.txt").write_text("not listed", encoding="utf-8")
        isolated = self.root / "snapshot"
        admitted = snapshot_stage(self.payload.parent, self.receipt_pin, isolated)
        self.assertEqual(len(admitted["files"]), 30)
        self.assertFalse((isolated / "private.txt").exists())
        authoring = self.root / "Payload.wxs"
        write_payload_authoring(admitted["files"], authoring, "0.1.1")
        root = ElementTree.parse(authoring).getroot()
        files = root.findall(".//w:File", {"w": builder["NAMESPACE"]})
        self.assertEqual({file.attrib["Source"] for file in files}, {f"payload/{name}" for name in admitted["files"]})
        launcher, = [file for file in files if file.attrib["Id"] == "ShakeMonLauncher"]
        self.assertEqual(launcher.attrib["Name"], "ShakeMon.exe")

    def test_versions_create_disjoint_file_and_registry_components(self):
        first_file = self.root / "first.wxs"
        second_file = self.root / "second.wxs"
        names = ("ShakeMon.exe", "sessions/southern-california/session.json")
        write_payload_authoring(names, first_file, "0.1.1")
        write_payload_authoring(names, second_file, "0.1.2")
        ns = {"w": builder["NAMESPACE"]}
        first = ElementTree.parse(first_file).getroot()
        second = ElementTree.parse(second_file).getroot()
        for root in (first, second):
            self.assertEqual(len(root.findall(".//w:File", ns)), len(names))
        first_guids = {entry.attrib["Guid"] for entry in first.findall(".//w:Component", ns)}
        second_guids = {entry.attrib["Guid"] for entry in second.findall(".//w:Component", ns)}
        self.assertTrue(first_guids and first_guids.isdisjoint(second_guids))
        first_keys = {entry.attrib["Key"] for entry in first.findall(".//w:RegistryValue", ns)}
        second_keys = {entry.attrib["Key"] for entry in second.findall(".//w:RegistryValue", ns)}
        self.assertTrue(first_keys and first_keys.isdisjoint(second_keys))

    def test_rejects_substituted_launcher(self):
        changed = bytearray((self.payload / "ShakeMon.exe").read_bytes())
        changed[-1] ^= 1
        (self.payload / "ShakeMon.exe").write_bytes(changed)
        with self.assertRaisesRegex(ValueError, "file does not match manifest: ShakeMon.exe"):
            snapshot_stage(self.payload.parent, self.receipt_pin, self.root / "snapshot")

    def test_rejects_mismatched_receipt_before_copying(self):
        destination = self.root / "snapshot"
        with self.assertRaisesRegex(ValueError, "does not match its pin: launcher-receipt.json"):
            snapshot_stage(self.payload.parent, "0" * 64, destination)
        self.assertFalse(destination.exists())


class MsiVersionTest(TestCase):
    def test_three_field_windows_installer_version(self):
        check_version("255.255.65535")
        for rejected in ("0.1.0-test", "01.1.1", "0.1.1.1", "256.0.0", "0.0.65536"):
            with self.subTest(version=rejected), self.assertRaises(ValueError):
                check_version(rejected)


class MsiMaintenanceFolderTest(TestCase):
    """Static guard for the saved-folder behavior verified in the per-user MSI lab."""

    def test_maintenance_uses_only_the_recorded_folder(self):
        namespace = {"w": "http://wixtoolset.org/schemas/v4/wxs"}
        root = ElementTree.parse(Path(__file__).parent / "windows-installer/Product.wxs").getroot()
        saved = root.find(".//w:Property[@Id='SAVEDINSTALLFOLDER']", namespace)
        self.assertEqual(saved.get("Secure"), "yes")
        resets = [
            item for item in root.iterfind(".//w:SetProperty", namespace)
            if item.get("Id") == "SAVEDINSTALLFOLDER"
        ]
        self.assertEqual(len(resets), 1)
        self.assertEqual(
            (resets[0].get("Value"), resets[0].get("Before"), resets[0].get("Sequence")),
            ("", "AppSearch", "first"),
        )
        conditions = [item.get("Condition") for item in root.iterfind(".//w:Launch", namespace)]
        self.assertIn("NOT Installed OR SAVEDINSTALLFOLDER", conditions)
        self.assertFalse(any("SHAKEMON_TARGET_FOLDER" in condition for condition in conditions))
        folders = {
            item.get("Action"): item.get("Condition")
            for item in root.iterfind(".//w:SetProperty", namespace)
            if item.get("Id") == "INSTALLFOLDER"
        }
        self.assertEqual(folders["UseSavedInstallFolder"], "Installed AND SAVEDINSTALLFOLDER")
        self.assertTrue(folders["UseRequestedInstallFolder"].startswith("NOT Installed AND "))
        self.assertTrue(folders["UseDefaultInstallFolder"].startswith("NOT Installed AND "))


class MsiWizardTest(TestCase):
    def setUp(self):
        folder = Path(__file__).parent / "windows-installer"
        self.ns = {"w": builder["NAMESPACE"]}
        self.product = ElementTree.parse(folder / "Product.wxs").getroot()
        self.ui = ElementTree.parse(folder / "SetupUI.wxs").getroot()

    def test_the_msi_opens_setup_or_maintenance_before_progress(self):
        self.assertIsNotNone(self.product.find(".//w:UIRef[@Id='ShakeMonSetup']", self.ns))
        visible = {
            item.attrib["Dialog"]: item.attrib
            for item in self.ui.findall(".//w:InstallUISequence/w:Show", self.ns)
        }
        self.assertEqual(visible["ShakeMonWelcome"]["Condition"], "NOT Installed")
        self.assertIn("Installed", visible["ShakeMonMaintenance"]["Condition"])
        self.assertIn("NOT Preselected", visible["ShakeMonMaintenance"]["Condition"])
        self.assertTrue(all(dialog["Before"] == "ProgressDlg" for dialog in visible.values()))
        self.assertIsNotNone(self.ui.find(".//w:DialogRef[@Id='ProgressDlg']", self.ns))

    def test_finish_only_opens_the_launcher_after_a_selected_fresh_install(self):
        finish = {
            item.attrib["Event"]: item.attrib
            for item in self.ui.findall(".//w:Publish[@Dialog='ExitDialog'][@Control='Finish']", self.ns)
        }
        self.assertEqual(finish["DoAction"]["Value"], "OpenInstalledShakeMon")
        self.assertEqual(finish["DoAction"]["Condition"], "NOT Installed AND WIXUI_EXITDIALOGOPTIONALCHECKBOX = 1")
        self.assertGreater(int(finish["EndDialog"]["Order"]), int(finish["DoAction"].get("Order", 1)))
        launch = self.ui.find(".//w:CustomAction[@Id='OpenInstalledShakeMon']", self.ns)
        self.assertEqual(launch.attrib["FileRef"], "ShakeMonLauncher")
        self.assertEqual(launch.attrib["Execute"], "immediate")
        self.assertIsNone(self.ui.find(".//w:InstallExecuteSequence", self.ns))
