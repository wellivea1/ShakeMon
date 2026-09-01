"""Bounded EXP-0018 diagnostic artifact contract."""

from __future__ import annotations

import hashlib
import json
import os
import shutil
from pathlib import Path
from typing import Final, TypedDict

import numpy as np
import numpy.typing as npt
from PIL import Image

SCHEMA_VERSION: Final = "eew.exp0018-qualified-count-domain-diagnostic/1"
IDENTITY: Final = "eew-reference/exp0018-qualified-count-domain-diagnostic/1"
WIDTH: Final = 960
HEIGHT: Final = 720
MAXIMUM_ARTIFACTS: Final = 32
MAXIMUM_BYTES_PER_ARTIFACT: Final = 1_048_576
MAXIMUM_TOTAL_BYTES: Final = 33_554_432
MAXIMUM_PREFLIGHT_AND_PLAN_BYTES: Final = 8_388_608
MAXIMUM_PRODUCTION_BYTES: Final = 83_886_080
MAXIMUM_RESULT_BYTES: Final = 1_048_576
MAXIMUM_ALL_PRIVATE_OUTPUTS_BYTES: Final = 134_217_728


class DiagnosticContractError(RuntimeError):
    """Fail-closed diagnostic cap boundary."""


class ArtifactSummary(TypedDict):
    """One bounded PNG descriptor."""

    relative_path: str
    bytes: int
    sha256: str


class DiagnosticSummary(TypedDict):
    """Exact public cap-probe summary."""

    schema_version: str
    diagnostic_identity: str
    probe: str
    width_pixels: int
    height_pixels: int
    color_model: str
    artifacts: list[ArtifactSummary]
    artifact_count: int
    maximum_artifacts: int
    maximum_bytes_per_artifact: int
    total_bytes: int
    maximum_total_bytes: int


class ArtifactBudgetProof(TypedDict):
    """Worst-case arithmetic frozen before private execution."""

    preflight_and_plan_bytes: int
    production_bytes: int
    diagnostic_bytes: int
    result_bytes: int
    sum_of_individual_maxima_bytes: int
    maximum_all_private_outputs_bytes: int
    unallocated_margin_bytes: int
    within_total_cap: bool


def identity_fields() -> dict[str, str]:
    """Return the exact registered diagnostic identity."""
    return {
        "diagnostic_schema_version": SCHEMA_VERSION,
        "diagnostic_identity": IDENTITY,
    }


def artifact_budget_proof() -> ArtifactBudgetProof:
    """Return the exact registered worst-case private artifact arithmetic."""
    total = (
        MAXIMUM_PREFLIGHT_AND_PLAN_BYTES
        + MAXIMUM_PRODUCTION_BYTES
        + MAXIMUM_TOTAL_BYTES
        + MAXIMUM_RESULT_BYTES
    )
    margin = MAXIMUM_ALL_PRIVATE_OUTPUTS_BYTES - total
    return {
        "preflight_and_plan_bytes": MAXIMUM_PREFLIGHT_AND_PLAN_BYTES,
        "production_bytes": MAXIMUM_PRODUCTION_BYTES,
        "diagnostic_bytes": MAXIMUM_TOTAL_BYTES,
        "result_bytes": MAXIMUM_RESULT_BYTES,
        "sum_of_individual_maxima_bytes": total,
        "maximum_all_private_outputs_bytes": MAXIMUM_ALL_PRIVATE_OUTPUTS_BYTES,
        "unallocated_margin_bytes": margin,
        "within_total_cap": total <= MAXIMUM_ALL_PRIVATE_OUTPUTS_BYTES,
    }


def _high_entropy_indices(index: int) -> npt.NDArray[np.uint8]:
    generator = np.random.Generator(np.random.PCG64(0xE0018 + index))
    return generator.integers(0, 256, size=(HEIGHT, WIDTH), dtype=np.uint8)


def _palette() -> list[int]:
    values: list[int] = []
    for index in range(256):
        values.extend((index, (index * 73) % 256, (index * 151) % 256))
    return values


def write_high_entropy_cap_probe(output: Path) -> DiagnosticSummary:
    """Write the exact worst-case public 32-image cap probe atomically."""
    if not output.is_absolute() or output.exists():
        raise DiagnosticContractError(
            "diagnostic output must be a new absolute directory"
        )
    parent = output.parent.resolve(strict=True)
    if not parent.is_dir():
        raise DiagnosticContractError("diagnostic parent must be a directory")
    temporary = parent / f".{output.name}.{os.getpid()}.tmp"
    if temporary.exists():
        raise DiagnosticContractError("diagnostic temporary directory already exists")
    temporary.mkdir()
    artifacts: list[ArtifactSummary] = []
    try:
        for index in range(MAXIMUM_ARTIFACTS):
            name = f"artifact-{index:02}.png"
            path = temporary / name
            image = Image.fromarray(_high_entropy_indices(index), mode="P")
            image.putpalette(_palette())
            image.save(path, format="PNG", optimize=False, compress_level=9)
            with Image.open(path) as observed:
                observed.load()
                if observed.size != (WIDTH, HEIGHT) or observed.mode != "P":
                    raise DiagnosticContractError("diagnostic raster shape changed")
            size = path.stat().st_size
            if size > MAXIMUM_BYTES_PER_ARTIFACT:
                raise DiagnosticContractError("diagnostic per-artifact cap exceeded")
            artifacts.append(
                {
                    "relative_path": name,
                    "bytes": size,
                    "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
                }
            )
        total = sum(item["bytes"] for item in artifacts)
        if len(artifacts) != MAXIMUM_ARTIFACTS or total > MAXIMUM_TOTAL_BYTES:
            raise DiagnosticContractError("diagnostic count or total cap exceeded")
        summary: DiagnosticSummary = {
            "schema_version": SCHEMA_VERSION,
            "diagnostic_identity": IDENTITY,
            "probe": "deterministic_high_entropy_indexed_png_worst_case",
            "width_pixels": WIDTH,
            "height_pixels": HEIGHT,
            "color_model": "indexed_256_color",
            "artifacts": artifacts,
            "artifact_count": len(artifacts),
            "maximum_artifacts": MAXIMUM_ARTIFACTS,
            "maximum_bytes_per_artifact": MAXIMUM_BYTES_PER_ARTIFACT,
            "total_bytes": total,
            "maximum_total_bytes": MAXIMUM_TOTAL_BYTES,
        }
        manifest = temporary / "manifest.json"
        with manifest.open("x", encoding="utf-8", newline="\n") as handle:
            handle.write(
                json.dumps(summary, indent=2, sort_keys=True, allow_nan=False) + "\n"
            )
            handle.flush()
            os.fsync(handle.fileno())
        temporary.replace(output)
        return summary
    except BaseException:
        shutil.rmtree(temporary, ignore_errors=True)
        raise
