# SPDX-License-Identifier: GPL-3.0-only
"""Build and validate an unsigned, version-specific runtime MSI for the Windows bundle."""

import argparse
import hashlib
import json
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path, PurePosixPath
from runpy import run_path
from uuid import UUID, uuid5
from xml.etree import ElementTree

TOOLS = Path(__file__).resolve().parent
STAGER = run_path(TOOLS / "stage-windows-runtime.py")
REQUIRE = STAGER["require"]
NAMESPACE = "http://wixtoolset.org/schemas/v4/wxs"
COMPONENT_NAMESPACE = UUID("cde7e345-277c-454b-9610-706457e6f6be")
VERSION_REGISTRY = r"Software\ShakeMon\Installer\Versions"
MANIFEST = "package-manifest.json"
LAUNCHER = "ShakeMon.exe"
APP_ICON = "app-icon.ico"
WIX_UI = "WixToolset.UI.wixext"
MAX_PAYLOAD_BYTES = STAGER["MAXIMUM_ARCHIVE_BYTES"]
REGION_FILE = re.compile(
    r"sessions/(southern-california|metropolitan-france)/"
    r"(session\.json|stations\.xml|[A-Z0-9]{1,5}-HH[ENZ]\.mseed)"
)


def verify_digest(pin):
    REQUIRE(STAGER["SHA256"].fullmatch(pin), "expected a lowercase SHA-256")


def read_pinned_json(path, pin):
    verify_digest(pin)
    with path.open("rb") as source:
        data = source.read(STAGER["MAXIMUM_JSON_BYTES"] + 1)
    REQUIRE(
        len(data) <= STAGER["MAXIMUM_JSON_BYTES"] and STAGER["digest_bytes"](data) == pin,
        f"JSON does not match its pin: {path.name}",
    )
    return data, json.loads(data)


def copy_pinned_member(payload, target, member):
    path = payload / member["path"]
    REQUIRE(path.resolve(strict=True) == path and path.is_file(), f"not a regular staged file: {path.name}")
    target.parent.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256()
    written = 0
    with path.open("rb") as source, target.open("xb") as destination:
        while chunk := source.read(1024 * 1024):
            written += len(chunk)
            REQUIRE(written <= member["bytes"], f"staged file is larger than declared: {path.name}")
            digest.update(chunk)
            destination.write(chunk)
    REQUIRE(
        written == member["bytes"] and digest.hexdigest() == member["sha256"],
        f"staged file does not match manifest: {member['path']}",
    )


def snapshot_stage(stage, launcher_pin, destination):
    payload = stage.resolve(strict=True) / "payload"
    REQUIRE(payload.resolve(strict=True) == payload, "staged payload directory was redirected")
    _, launcher_receipt = read_pinned_json(stage / "launcher-receipt.json", launcher_pin)
    stage_pin = launcher_receipt["stage_receipt_sha256"]
    _, receipt = read_pinned_json(stage / "stage-receipt.json", stage_pin)
    manifest_pin = receipt["staged_manifest_sha256"]
    REQUIRE(launcher_receipt["staged_manifest_sha256"] == manifest_pin, "launcher binds a different manifest")
    manifest_bytes, manifest = read_pinned_json(payload / MANIFEST, manifest_pin)
    REQUIRE(
        all(receipt[key] == manifest[key] for key in ("commit", "tree", "target", "release_stage"))
        and manifest["target"] == STAGER["TARGET"]
        and manifest["release_stage"] in STAGER["RELEASE_STAGES"],
        "expected a pinned Windows x64 development stage",
    )
    members = STAGER["read_inventory"](manifest["files"], "path")
    root_files = STAGER["ROOT_FILES"] | {STAGER["BUILD_PROVENANCE"]}
    REQUIRE(
        receipt["manifest_members"] == len(members) == 28
        and root_files <= members.keys()
        and members["build-provenance.json"]["sha256"] == receipt["build_provenance_sha256"],
        "incomplete staged file inventory",
    )
    region_paths = members.keys() - root_files
    REQUIRE(
        all(REGION_FILE.fullmatch(path) for path in region_paths)
        and all(
            sum(path.startswith(f"sessions/{region}/") for path in region_paths) == 11
            and {f"sessions/{region}/session.json", f"sessions/{region}/stations.xml"} <= region_paths
            for region in STAGER["REGIONS"]
        ),
        "expected exactly the two authored replay inventories",
    )
    launcher = launcher_receipt["launcher"]
    STAGER["read_inventory"]([launcher], "path")
    REQUIRE(launcher["path"] == f"payload/{LAUNCHER}", "unexpected Windows launcher path")
    members[LAUNCHER] = {**launcher, "path": LAUNCHER}
    REQUIRE(sum(member["bytes"] for member in members.values()) <= MAX_PAYLOAD_BYTES, "oversized MSI payload")

    for name, member in sorted(members.items()):
        copy_pinned_member(payload, destination / name, member)
    for name in sorted(STAGER["BINARIES"] | {LAUNCHER}):
        STAGER["verify_x64"](destination / name)
    (destination / MANIFEST).write_bytes(manifest_bytes)
    return {
        "commit": manifest["commit"],
        "tree": manifest["tree"],
        "release_stage": manifest["release_stage"],
        "launcher_receipt_sha256": launcher_pin,
        "launcher_sha256": launcher["sha256"],
        "stage_receipt_sha256": stage_pin,
        "staged_manifest_sha256": manifest_pin,
        "files": sorted([*members, MANIFEST]),
    }


def write_payload_authoring(paths, destination, version):
    ElementTree.register_namespace("", NAMESPACE)
    wix = ElementTree.Element(f"{{{NAMESPACE}}}Wix")
    fragment = ElementTree.SubElement(wix, "Fragment")
    group = ElementTree.SubElement(fragment, "ComponentGroup", Id="VerifiedRuntime")
    root = ElementTree.SubElement(fragment, "DirectoryRef", Id="INSTALLFOLDER")
    directories = {PurePosixPath("."): (root, "INSTALLFOLDER")}

    def component(role, path, directory_id):
        guid = uuid5(COMPONENT_NAMESPACE, f"{version}/{role}/{path.as_posix().lower()}")
        name = f"Component_{guid.hex}"
        node = ElementTree.SubElement(group, "Component", Id=name, Guid=str(guid), Directory=directory_id)
        ElementTree.SubElement(
            node, "RegistryValue", Root="HKCU", Key=rf"{VERSION_REGISTRY}\{version}\Components", Name=name,
            Type="integer", Value="1", KeyPath="yes",
        )
        return node

    def add_cleanup(directory, directory_id):
        node = component("directory", directory, directory_id)
        ElementTree.SubElement(node, "RemoveFolder", Id=f"Remove_{directory_id}", On="uninstall")

    add_cleanup(PurePosixPath("."), "INSTALLFOLDER")
    for name in paths:
        path = PurePosixPath(name)
        for parent in reversed(path.parents):
            if parent in directories:
                continue
            directory_id = f"Directory_{uuid5(COMPONENT_NAMESPACE, parent.as_posix()).hex}"
            node = ElementTree.SubElement(directories[parent.parent][0], "Directory", Id=directory_id, Name=parent.name)
            directories[parent] = (node, directory_id)
            add_cleanup(parent, directory_id)

        node = component("file", path, directories[path.parent][1])
        member_id = node.attrib["Id"].removeprefix("Component_")
        file_id = "ShakeMonLauncher" if name == LAUNCHER else f"File_{member_id}"
        ElementTree.SubElement(node, "File", Id=file_id, Name=path.name, Source=f"payload/{name}")

    ElementTree.indent(wix)
    ElementTree.ElementTree(wix).write(destination, encoding="UTF-8", xml_declaration=True)


def check_version(version):
    REQUIRE(
        re.fullmatch(r"(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,2})\.(0|[1-9][0-9]{0,4})", version),
        "MSI version must be major.minor.build",
    )
    REQUIRE(
        all(int(part) <= limit for part, limit in zip(version.split("."), (255, 255, 65535), strict=True)),
        "MSI version exceeds the Windows Installer limit",
    )


def build_msi(stage, launcher_pin, version, wix, output):
    check_version(version)
    REQUIRE(not output.exists() and not output.is_symlink(), "MSI output directory already exists")
    output.parent.mkdir(parents=True, exist_ok=True)
    wix = wix.resolve(strict=True)
    wix_version = subprocess.check_output([wix, "--version"], text=True, encoding="utf-8").strip()
    with tempfile.TemporaryDirectory(prefix=".shakemon-msi-", dir=output.parent) as directory:
        work = Path(directory)
        inputs = snapshot_stage(stage, launcher_pin, work / "payload")
        icon = work / "payload" / APP_ICON
        shutil.copyfile(TOOLS.parent / "assets/brand" / APP_ICON, icon)
        files = sorted([*inputs["files"], APP_ICON])
        write_payload_authoring(files, work / "Payload.wxs", version)
        product = work / "Product.wxs"
        shutil.copyfile(TOOLS / "windows-installer/Product.wxs", product)
        setup_ui = work / "SetupUI.wxs"
        shutil.copyfile(TOOLS / "windows-installer/SetupUI.wxs", setup_ui)
        ui_extension = f"{WIX_UI}/{wix_version.split('+', 1)[0]}"
        upgrade_code = str(uuid5(COMPONENT_NAMESPACE, f"runtime/{version}"))
        registration_guid = str(uuid5(COMPONENT_NAMESPACE, f"registration/{version}"))
        registry_key = rf"{VERSION_REGISTRY}\{version}"
        live_tester = int(inputs["release_stage"] == STAGER["LIVE_TESTER_STAGE"])
        shortcut_guid = str(uuid5(COMPONENT_NAMESPACE, f"tester-shortcut/{version}"))
        artifact = work / "artifact"
        artifact.mkdir()
        msi_name = "ShakeMon-x64.msi"
        msi = artifact / msi_name
        subprocess.run([
            wix, "build", "-ext", ui_extension, "-arch", "x64", "-d", f"Version={version}",
            "-d", f"VersionUpgradeCode={upgrade_code}",
            "-d", f"VersionRegistrationGuid={registration_guid}",
            "-d", f"VersionRegistryKey={registry_key}",
            "-d", f"LiveTester={live_tester}", "-d", f"ShortcutGuid={shortcut_guid}", "-b", str(work),
            "-intermediateFolder", str(work / "build"), "-out", str(msi),
            str(product), str(setup_ui), str(work / "Payload.wxs"),
        ], cwd=work, check=True, stdout=sys.stderr)
        subprocess.run([
            wix, "msi", "validate", "-intermediateFolder", str(work / "validate"), str(msi),
        ], cwd=work, check=True, stdout=sys.stderr)
        with msi.open("rb") as source:
            msi_digest = hashlib.file_digest(source, "sha256").hexdigest()
        result = {
            **inputs, "version": version, "wix_version": wix_version,
            "files": files, "version_upgrade_code": upgrade_code,
            "relative_install_directory": f"Versions/{version}",
            "product_authoring_sha256": STAGER["digest_bytes"](product.read_bytes()),
            "installer_ui_authoring_sha256": STAGER["digest_bytes"](setup_ui.read_bytes()),
            "wix_ui_extension": ui_extension,
            "brand_icon_sha256": STAGER["digest_bytes"](icon.read_bytes()),
            "msi": {"path": msi_name, "bytes": msi.stat().st_size, "sha256": msi_digest},
            "signed": False, "scope": "per-user", "stock_ice_validated": True,
        }
        (artifact / "msi-build-receipt.json").write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
        (artifact / "ShakeMon-x64.wixpdb").unlink(missing_ok=True)
        REQUIRE(not output.exists() and not output.is_symlink(), "MSI output directory already exists")
        artifact.rename(output)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--launcher-receipt-sha256", required=True)
    parser.add_argument("--version", required=True)
    parser.add_argument("--wix", required=True, type=Path)
    args = parser.parse_args()
    try:
        result = build_msi(args.stage, args.launcher_receipt_sha256, args.version, args.wix, args.output.absolute())
    except (KeyError, OSError, TypeError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Windows MSI build refused: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
