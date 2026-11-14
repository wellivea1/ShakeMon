from __future__ import annotations

import copy
import hashlib
import json
import struct
from pathlib import Path
from typing import Any

import pytest

from eew_reference.physical_development import (
    COMPACT_SCHEMA,
    PhysicalDevelopmentError,
    expanded_frames,
    load,
)


def fixture() -> tuple[dict[str, Any], dict[str, Any]]:
    corrected = {"method_identity": "correction/4", "gain": 0.5}
    resampled = {"method_identity": "resampling/2", "input_basis": corrected}
    channel = {"canonical_source": "FDSN:XX_TEST__H_H_Z", "availability": "available"}
    component = {"observed_grid": {"phase_nanos": 8394000}, "originals_retained": True}
    correction = {
        "channels": [channel],
        "health_assessed_window": {"component_window": component},
        "continuity": {"state": "reset", "reason": "gap"},
    }
    sampling = {"channels": [channel], "correction_window": correction}
    orientation = {"resampling_window": sampling}
    frame: dict[str, Any] = {
        "processing": {"component_coherence": {"orientation_window": orientation}},
        "component_window": component,
        "response_correction": correction,
        "resampling": sampling,
        "orientation": orientation,
        "slices": [{"source_first_index": 1, "sample_count": 2}],
        "corrected_channels": [
            {"summary": channel, "samples": {"basis": corrected, "values": [-0.0, 2.0]}}
        ],
        "resampled_channels": [
            {"summary": channel, "samples": {"basis": resampled, "values": [-0.0]}}
        ],
        "canonical": {
            "basis": {"inputs": [{"resampling_basis": resampled}]},
            "validity": {"valid_from_output_sample_index": None},
            "values": [[-0.0, 1.0, 2.0]],
        },
    }
    compact = copy.deepcopy(frame)
    for name in (
        "component_window",
        "response_correction",
        "resampling",
        "orientation",
    ):
        compact.pop(name)
    for name, reference in (
        ("corrected_channels", "a" * 64),
        ("resampled_channels", "b" * 64),
    ):
        item = compact[name][0]
        item["canonical_source"] = item.pop("summary")["canonical_source"]
        item["samples"].pop("basis")
        item["samples"]["basis_reference_sha256"] = reference
    row = compact["canonical"]["basis"]["inputs"][0]
    row.pop("resampling_basis")
    row["resampling_basis_reference_sha256"] = "b" * 64
    document = {
        "schema_version": COMPACT_SCHEMA,
        "frames": [compact],
        "corrected_bases": {"a" * 64: corrected},
        "resampled_bases": {
            "b" * 64: {
                "method_identity": "resampling/2",
                "input_basis_reference_sha256": "a" * 64,
            }
        },
    }
    return document, frame


@pytest.mark.parametrize("generation", [3, 4, 5, 6])
def test_expansion_retains_values_basis_resets_and_signed_zero(generation: int) -> None:
    document, original = fixture()
    document["schema_version"] = (
        f"eew.physical-detector-input-development-production/{generation}"
    )
    before = copy.deepcopy(document)
    expanded = list(expanded_frames(document))
    assert expanded == [original]
    assert struct.pack(
        ">d", expanded[0]["corrected_channels"][0]["samples"]["values"][0]
    ) == struct.pack(">d", -0.0)
    assert document == before
    expanded[0]["corrected_channels"][0]["samples"]["basis"]["gain"] = 99
    assert document == before


@pytest.mark.parametrize("generation", [1, 2, 3, 4, 5, 6])
def test_released_generations_and_unavailable_states_remain_readable(
    generation: int,
) -> None:
    compact, original = fixture()
    original["canonical"] = None
    original["resampled_channels"][0]["samples"] = None
    if generation >= 3:
        document = compact
        document["schema_version"] = (
            f"eew.physical-detector-input-development-production/{generation}"
        )
        document["frames"][0]["canonical"] = None
        document["frames"][0]["resampled_channels"][0]["samples"] = None
    else:
        document = {
            "schema_version": (
                f"eew.physical-detector-input-development-production/{generation}"
            ),
            "frames": [original],
        }
    assert list(expanded_frames(document)) == [original]


@pytest.mark.parametrize("fault", ["corrected", "resampled", "malformed", "owner"])
def test_missing_or_ambiguous_owners_never_create_a_fallback(fault: str) -> None:
    document, _ = fixture()
    if fault == "corrected":
        document["corrected_bases"].clear()
    elif fault == "resampled":
        document["resampled_bases"].clear()
    elif fault == "malformed":
        document["frames"][0]["corrected_channels"][0]["samples"][
            "basis_reference_sha256"
        ] = "bad"
    else:
        owner = document["frames"][0]["processing"]["component_coherence"][
            "orientation_window"
        ]
        owner["resampling_window"]["channels"] *= 2
    with pytest.raises(PhysicalDevelopmentError):
        list(expanded_frames(document))


def test_pinned_file_reader_refuses_wrong_identity_and_nonfinite_numbers(
    tmp_path: Path,
) -> None:
    document, original = fixture()
    data = json.dumps(document).encode()
    path = tmp_path / "physical.json"
    path.write_bytes(data)
    digest = hashlib.sha256(data).hexdigest()
    assert list(expanded_frames(load(path, digest))) == [original]
    with pytest.raises(PhysicalDevelopmentError, match="hash disagrees"):
        load(path, "0" * 64)
    for token in (b"NaN", b"1e309"):
        data = b'{"number":' + token + b"}"
        path.write_bytes(data)
        with pytest.raises(PhysicalDevelopmentError, match="nonfinite"):
            load(path, hashlib.sha256(data).hexdigest())
