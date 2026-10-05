"""Inspectable development comparison using the production count-domain path."""

from __future__ import annotations

import argparse
import hashlib
import json
import platform
import shutil
import sys
from pathlib import Path
from typing import Any, Final

import numpy as np
import obspy  # type: ignore[import-untyped]
import scipy  # type: ignore[import-untyped]

from . import exp0018_qualified_count_domain_evaluation as count
from . import exp0018_qualified_count_domain_public_fixture as public
from . import gate_a_native_passband as base
from . import gate_a_stage_two as legacy

JsonObject = dict[str, Any]
PRODUCTION_SCHEMA: Final = "eew.qualified-count-development-production/2"
ADMITTED_SCHEMA: Final = "eew.qualified-count-development-admitted/2"
CANDIDATE_SCHEMA: Final = "eew.qualified-count-development-candidate/2"
RESULT_SCHEMA: Final = "eew.qualified-count-development-evaluation/2"
LEGACY_PRODUCTION_SCHEMA: Final = "eew.qualified-count-development-production/1"
ANCHORED_PIPELINE: Final = "eew-core/qualified-count-detector-input/2"


def _sidecar(value: JsonObject, schema: str, manifest: JsonObject) -> None:
    legacy._require_exact_fields(
        value,
        {
            "schema_version",
            "development_only",
            "configuration_sha256",
            "development_request_sha256",
            "value_domain",
            "streams",
        },
        "development sidecar",
    )
    if (
        value.get("schema_version") != schema
        or value.get("development_only") is not True
        or value.get("value_domain") != "digital_counts"
        or value.get("configuration_sha256") != manifest["configuration_sha256"]
        or value.get("development_request_sha256")
        != manifest["development_request_sha256"]
    ):
        raise ValueError("development sidecar identity disagrees")


def evaluate(args: argparse.Namespace) -> JsonObject:
    """Compare one bounded development export without opening waveform payloads."""
    directory = count._argument_path(
        args.production_directory, "production", existing=True
    )
    output = count._argument_path(args.output, "development result", existing=False)
    legacy._require_private_path(directory, "development production", existing=True)
    legacy._require_private_path(output, "development result", existing=False)
    if output.exists() or not output.parent.is_dir():
        raise ValueError("development result must be new under an existing parent")
    if {path.name for path in directory.iterdir()} != {
        "manifest.json",
        "admitted-integers.json",
        "candidate-values.json",
    } or any(path.is_symlink() or not path.is_file() for path in directory.iterdir()):
        raise ValueError("development production directory shape disagrees")
    production_bytes = sum(path.stat().st_size for path in directory.iterdir())
    if production_bytes > count.MAXIMUM_PRODUCTION_BYTES:
        raise ValueError("development production exceeds its 80 MiB limit")
    _, manifest = count._read_bound_json(
        directory / "manifest.json",
        args.manifest_sha256,
        count.MAXIMUM_PRODUCTION_BYTES,
        "development manifest",
    )
    anchored = manifest.get("schema_version") == PRODUCTION_SCHEMA
    if manifest.get("schema_version") not in {
        PRODUCTION_SCHEMA,
        LEGACY_PRODUCTION_SCHEMA,
    }:
        raise ValueError("development manifest scope disagrees")
    legacy._require_exact_fields(
        manifest,
        {
            "schema_version",
            "development_only",
            "registered_experiment_run",
            "evidence_class",
            "configuration_sha256",
            "development_request_sha256",
            "receipt_sha256",
            "plan",
            "passband_design",
            "value_domain",
            "sensitivity_applied",
            "response_removed",
            "lookahead_samples",
            "profile_qualification",
            "full_raw_decode_count",
            "network_access",
            "protected_access",
            "public_redistribution_authorized",
            "maximum_production_directory_bytes",
            "files",
        }
        | ({"input_conditioning", "product_pipeline_identity"} if anchored else set())
        | (
            {"miniseed_parser_identity"}
            if "miniseed_parser_identity" in manifest
            else set()
        ),
        "development manifest",
    )
    if (
        manifest["schema_version"] not in {PRODUCTION_SCHEMA, LEGACY_PRODUCTION_SCHEMA}
        or manifest["development_only"] is not True
        or manifest["registered_experiment_run"] is not False
        or manifest["evidence_class"] != count.EVIDENCE_CLASS
        or manifest["value_domain"] != "digital_counts"
        or manifest["sensitivity_applied"] is not False
        or manifest["response_removed"] is not False
        or manifest["lookahead_samples"] != 0
        or manifest["full_raw_decode_count"] != 1
        or manifest["network_access"] is not False
        or manifest["protected_access"] is not False
        or manifest["public_redistribution_authorized"] is not False
        or manifest["maximum_production_directory_bytes"]
        != count.MAXIMUM_PRODUCTION_BYTES
    ):
        raise ValueError("development manifest scope disagrees")
    if anchored and (
        manifest["input_conditioning"] != count.FIRST_SAMPLE_ANCHOR_IDENTITY
        or manifest["product_pipeline_identity"]
        not in {ANCHORED_PIPELINE, "eew-core/qualified-count-detector-input/3"}
    ):
        raise ValueError("development conditioning identity disagrees")
    parser_identity = manifest.get("miniseed_parser_identity")
    if parser_identity is not None and parser_identity not in {
        "miniseed-rs/0.2.1+eew-preflight/1",
        "miniseed-rs/0.2.1+eew-preflight/2+eew-steim/1",
    }:
        raise ValueError("unknown development miniSEED parser identity")
    bound: dict[str, JsonObject] = {}
    for name in ("configuration", "receipt", "development_request"):
        path = count._argument_path(getattr(args, name), name, existing=True)
        _, bound[name] = count._read_bound_json(
            path,
            legacy._sha256(manifest[f"{name}_sha256"], name),
            count.MAXIMUM_PRODUCTION_BYTES,
            name,
        )
    configuration, receipt, request = (
        bound[name] for name in ("configuration", "receipt", "development_request")
    )
    if (
        request.get("stage") != "gate_a_development"
        or request.get("plan_id") != configuration["corpus"]["plan_id"]
        or any(
            legacy._object(item, "station").get("split_role") != "development"
            for item in legacy._array(request.get("stations"), "development stations")
        )
    ):
        raise ValueError("only declared development inputs may be compared")
    plan = legacy._object(manifest["plan"], "development plan")
    legacy._require_exact_fields(
        plan,
        {
            "record_rows_count",
            "record_rows_sha256",
            "profile_rows_sha256",
            "candidate_valid_samples_by_stream",
        },
        "development plan",
    )
    qualification = legacy._object(
        manifest["profile_qualification"], "profile qualification"
    )
    if (
        qualification.get("completed_before_sample_decode") is not True
        or qualification.get("records_inspected")
        != qualification.get("qualified_records")
        or legacy._integer(qualification.get("qualified_records"), "qualified records")
        <= 0
    ):
        raise ValueError("development headers were not fully qualified")
    if (
        anchored
        and manifest["product_pipeline_identity"]
        == "eew-core/qualified-count-detector-input/3"
        and "identity" not in qualification
    ):
        raise ValueError("development pipeline requires explicit profile qualification")
    required_profiles: set[str] | None = None
    if "identity" in qualification:
        additional = "39495b9151adc561130a2db7c6fa867c038366b144ae1cfe3651e3ce8974d128"
        if (
            qualification["identity"]
            != "eew-core/qualified-count-development-profile-qualification/1"
            or qualification.get("additional_development_signature") != additional
        ):
            raise ValueError("development profile qualification identity disagrees")
        required_profiles = public.REQUIRED_PROFILES | {additional}
    design = legacy._object(manifest["passband_design"], "passband design")
    if (
        design.get("sample_rate_hz") != 100.0
        or design.get("high_pass_hz") != 0.5
        or design.get("low_pass_hz") != 20.0
        or design.get("order_per_section") != 2
        or design.get("total_order") != 4
        or design.get("section_order") != ["high_pass", "low_pass"]
        or design.get("direct_form") != "direct_form_ii_transposed"
        or design.get("stable") is not True
        or design.get("lookahead_samples") != 0
        or design.get("constant_group_delay_samples") is not None
    ):
        raise ValueError("development passband design disagrees")
    coefficients = public._coefficient_vector(design)
    coefficient_error = float(
        np.max(np.abs(coefficients - base._sections().reshape(-1)))
    )
    if coefficient_error > count.COEFFICIENT_TOLERANCE:
        raise ValueError("production filter differs from independent SciPy design")
    descriptors = [
        legacy._object(item, "sidecar descriptor")
        for item in legacy._array(manifest["files"], "sidecar files")
    ]
    if (
        len(descriptors) != 2
        or [item.get("relative_path") for item in descriptors]
        != ["admitted-integers.json", "candidate-values.json"]
        or [item.get("artifact_kind") for item in descriptors]
        != ["development_admitted_counts", "development_candidate_counts"]
    ):
        raise ValueError("development sidecar descriptors disagree")
    _, admitted, admitted_sha = count._read_sidecar(
        directory, descriptors[0], "admitted counts"
    )
    _sidecar(
        admitted,
        ADMITTED_SCHEMA if anchored else ADMITTED_SCHEMA.replace("/2", "/1"),
        manifest,
    )
    object_root = count._argument_path(args.object_root, "object root", existing=True)
    legacy._require_private_path(object_root, "object root", existing=True)
    inventories = base._read_inventories(object_root, receipt, configuration)
    required_units: dict[str, str] | None = None
    if (
        configuration.get("schema_version")
        == "eew.qualified-count-development-run-configuration/1"
    ):
        if (
            configuration.get("runner_identity")
            != "eew-core/qualified-count-development/1"
            or configuration.get("result_schema") != PRODUCTION_SCHEMA
        ):
            raise ValueError("development configuration identity disagrees")
        required_units = {}
        at_nanos = configuration["intervals"][0]["start_unix_nanos"]
        for station in configuration["stations"]:
            for stream in station["streams"]:
                if stream["role"] != "vertical":
                    continue
                fdsn = stream["fdsn"]
                response = inventories[station["station_id"]].get_response(
                    base._obspy_id(fdsn), obspy.UTCDateTime(ns=at_nanos)
                )
                if response.instrument_sensitivity is None:
                    raise ValueError("development StationXML sensitivity is absent")
                # Bind units to the exact metadata epoch.
                required_units[fdsn] = str(
                    response.instrument_sensitivity.input_units
                ).upper()
    references = count.reconstruct_references(
        admitted["streams"],
        admitted_sha256=admitted_sha,
        configuration=configuration,
        inventories=inventories,
        plan=plan,
        coefficient_vector=coefficients,
        first_sample_anchor=anchored,
        miniseed_parser_identity=parser_identity,
        required_units=required_units,
        required_profiles=required_profiles,
    )
    del admitted
    review: JsonObject = {
        "non_catalog_interval_ids": list(count._configured_bounds(configuration)),
        "catalog_contexts": [],
    }
    review_hash: str | None = None
    if args.review_criteria:
        review_path = count._argument_path(
            args.review_criteria, "review criteria", existing=True
        )
        if not args.review_criteria_sha256:
            raise ValueError("review criteria require their content hash")
        review_bytes = count._read_bound_file(
            review_path,
            args.review_criteria_sha256,
            count.MAXIMUM_RESULT_BYTES,
            "review criteria",
        )
        review_hash = hashlib.sha256(review_bytes).hexdigest()
        review_document = legacy._object(json.loads(review_bytes), "review criteria")
        review = legacy._object(review_document.get("review_plan"), "review plan")
    selection = count._select_review_slices(
        review, configuration, references, required_profiles=required_profiles
    )
    # Both reference values and inspection windows are fixed before this read.
    _, candidate, candidate_sha = count._read_sidecar(
        directory, descriptors[1], "candidate counts"
    )
    _sidecar(
        candidate,
        CANDIDATE_SCHEMA if anchored else CANDIDATE_SCHEMA.replace("/2", "/1"),
        manifest,
    )
    comparison = count.compare_candidate_streams(
        candidate["streams"],
        references,
        coefficient_error,
        first_sample_anchor=anchored,
        required_streams=None if required_units is None else set(required_units),
        pipeline_identity=manifest.get("product_pipeline_identity")
        if anchored
        else None,
    )
    del candidate
    result: JsonObject = {
        "schema_version": RESULT_SCHEMA,
        "input_conditioning": count.FIRST_SAMPLE_ANCHOR_IDENTITY
        if anchored
        else "zero_state",
        "development_only": True,
        "registered_experiment_run": False,
        "miniseed_parser_identity": parser_identity,
        "evidence_class": count.EVIDENCE_CLASS,
        "input_sha256": {
            name: manifest[f"{name}_sha256"]
            for name in ("configuration", "receipt", "development_request")
        },
        "production_manifest_sha256": args.manifest_sha256,
        "admitted_sha256": admitted_sha,
        "candidate_sha256": candidate_sha,
        "review_criteria_sha256": review_hash,
        "reference_freeze_sha256": references.freeze_sha256,
        "reference_and_selection_before_candidate_open": True,
        "independent_waveform_decode_count": 0,
        "runtime": {
            "python": platform.python_version(),
            "numpy": np.__version__,
            "scipy": scipy.__version__,
            "obspy": obspy.__version__,
        },
        "profile_qualification": qualification,
        "record_plan": plan,
        "numerical_comparisons": comparison.metrics,
        "numerical_verdict": count._numerical_verdict(comparison.metrics),
        "gate_a": "pending_development_review",
        "review_selection": selection,
        "protected_access": False,
        "detector_selection": False,
        "physical_amplitude_claim": False,
        "latency_claim": False,
        "public_redistribution_authorized": False,
        "operationally_qualified": False,
    }
    diagnostics: Path | None = None
    if args.diagnostic_directory:
        diagnostics = count._argument_path(
            args.diagnostic_directory, "diagnostics", existing=False
        )
        legacy._require_private_path(
            diagnostics, "development diagnostics", existing=False
        )
        result["diagnostics"] = count._write_review_aids(
            diagnostics, references, comparison, selection, development=True
        )
    try:
        encoded = (
            json.dumps(result, indent=2, sort_keys=True, allow_nan=False) + "\n"
        ).encode()
        if len(encoded) > count.MAXIMUM_RESULT_BYTES:
            raise ValueError("development result exceeds 1 MiB")
        legacy._atomic_write_new(output, encoded)
    except BaseException:
        if diagnostics is not None:
            shutil.rmtree(diagnostics, ignore_errors=True)
        raise
    return result


def main() -> int:
    """Evaluate a development export; no registered-trial claim is emitted."""
    parser = argparse.ArgumentParser(description=__doc__)
    for name in (
        "production-directory",
        "manifest-sha256",
        "configuration",
        "receipt",
        "development-request",
        "object-root",
        "output",
    ):
        parser.add_argument(f"--{name}", required=True)
    parser.add_argument("--review-criteria")
    parser.add_argument("--review-criteria-sha256")
    parser.add_argument("--diagnostic-directory")
    try:
        result = evaluate(parser.parse_args())
    except (
        OSError,
        ValueError,
        legacy.StageTwoError,
        base.NativePassbandError,
        count.QualifiedCountEvaluationError,
    ) as error:
        print(f"Development comparison failed: {error}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "schema_version": RESULT_SCHEMA,
                "numerical_verdict": result["numerical_verdict"],
                "gate_a": result["gate_a"],
            },
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
