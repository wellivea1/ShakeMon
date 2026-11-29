import re
import tomllib
from pathlib import Path


def test_wheel_hash_constraints_cover_every_pinned_build_input() -> None:
    package = Path(__file__).resolve().parents[1]
    with (package / "pyproject.toml").open("rb") as manifest:
        pins = tomllib.load(manifest)["build-system"]["requires"]

    checked_pins = []
    constraints = (package / "build-constraints.txt").read_text(encoding="utf-8")
    for raw_line in constraints.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        pin, digest = line.split(" --hash=sha256:", 1)
        assert re.fullmatch(r"[0-9a-f]{64}", digest)
        checked_pins.append(pin)

    assert sorted(checked_pins) == sorted(pins)
