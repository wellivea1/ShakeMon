"""Frozen typed native sensitivity/passband planners and evaluators.

The planner reads only bounded object bytes, exact miniSEED headers, hashes, and
StationXML/configuration identity. It emits a value-free record/segment plan
before the Rust exporter may run. The evaluator later re-verifies that plan,
decodes the same exact raw records independently with ObsPy/libmseed, applies
the registered scalar sensitivity and SciPy causal passband, and compares only
the exact source-owned samples selected before production values are opened.

Neither command is a production runtime or evidence of detector accuracy,
latency, warning capability, or operational qualification.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import platform
import shutil
import sys
import tempfile
import warnings
from collections import Counter, defaultdict
from dataclasses import dataclass
from io import BytesIO
from itertools import pairwise
from pathlib import Path
from typing import Any, Final

import numpy as np
import numpy.typing as npt
import obspy  # type: ignore[import-untyped]
import scipy  # type: ignore[import-untyped]
from obspy import UTCDateTime, read_inventory
from obspy.core.inventory import Inventory  # type: ignore[import-untyped]
from obspy.core.inventory.response import Response  # type: ignore[import-untyped]
from scipy import signal

from . import gate_a_record_reference as record
from . import gate_a_stage_two as legacy

JsonObject = dict[str, Any]
FloatArray = npt.NDArray[np.float64]

PLAN_SCHEMA: Final = "eew.exp0012-native-passband-plan/1"
PLAN_IDENTITY: Final = "eew-reference/exp0012-native-passband-plan/1"
PRODUCTION_SCHEMA: Final = "eew.exp0012-native-passband-production/2"
PRODUCTION_IDENTITY: Final = "eew-core/exp0012-native-passband-production-export/2"
RESULT_SCHEMA: Final = "eew.exp0012-native-passband-evaluation/1"
EVALUATOR_IDENTITY: Final = "eew-reference/exp0012-native-passband-evaluation/1"
REGISTRATION_SCHEMA: Final = "eew.exp0012-native-sensitivity-passband-registration/1"
REGISTRATION_STATUS: Final = (
    "registered_after_public_contract_before_private_access_or_"
    "natural_harness_implementation"
)
REGISTRATION_SHA256: Final = (
    "1b9540bfeebc9e95e2ceae7e6fbd3a15dd6f901378a6579034884585df42caf5"
)
REVIEW_CRITERIA_SHA256: Final = (
    "3bf06360566b723ab6a5c6c57451b25338c02c68b4c7887cdac7ad7708908a59"
)
RECEIPT_SHA256: Final = (
    "8322683c85aacc2711308d1e5b23e0e3cfa9ab43148f0264b0276bbdede89185"
)
CONFIGURATION_SHA256: Final = (
    "6edd782110e7a11f3ea6b54f84838f897eb4cd6ce3f91bf61399824d886687cd"
)
ADR_SHA256: Final = "d46bd9bac022d408b7bc0d99ac24c1b0c2e74158065a5432219e48b9a2dbc186"
EVIDENCE_CLASS: Final = "historical_scientific_replay_without_latency_claim"
RECORD_ROWS_HASH_DOMAIN: Final = b"eew-exp0012-native-passband-record-rows-v1\0"
PLAN_SUMMARY_HASH_DOMAIN: Final = b"eew-exp0012-native-passband-plan-summary-v1\0"
RESULT_HASH_DOMAIN: Final = b"eew-exp0012-native-passband-evaluation-v1\0"
SAMPLE_RATE_HZ: Final = 100.0
SAMPLE_PERIOD_NANOS: Final = 10_000_000
REVIEW_WINDOW_NANOS: Final = 60_000_000_000
REVIEW_WINDOW_SAMPLES: Final = 6_000
WARMUP_SAMPLES: Final = 150
HIGH_PASS_HZ: Final = 0.5
LOW_PASS_HZ: Final = 20.0
FILTER_ORDER: Final = 2
MAX_PLAN_BYTES: Final = 16 * 1_048_576
MAX_PRIVATE_ARTIFACT_BYTES: Final = 128 * 1_048_576
SAMPLE_FLOOR: Final = 30_000
SCALAR_ABSOLUTE_TOLERANCE: Final = 1.0e-15
SCALAR_RELATIVE_TOLERANCE: Final = 1.0e-12
COEFFICIENT_ABSOLUTE_TOLERANCE: Final = 5.0e-15
OUTPUT_ABSOLUTE_TOLERANCE: Final = 5.0e-13
OUTPUT_RELATIVE_TOLERANCE: Final = 5.0e-12
NRMSE_MAXIMUM: Final = 1.0e-9
RATIO_MINIMUM: Final = 0.999999999
RATIO_MAXIMUM: Final = 1.000000001
PEARSON_MINIMUM: Final = 0.999999999999
REFERENCE_RMS_FLOOR: Final = 1.0e-20
REGISTERED_DAYS: Final = (
    "2017-010",
    "2017-011",
    "2017-041",
    "2017-046",
    "2017-073",
)
REGISTERED_STREAMS: Final = {
    "GSC": "CI.GSC.--.HNZ",
    "PASC": "CI.PASC.00.HHZ",
}
EXP0012_REGISTERED_UNITS: Final = {
    "CI.GSC.--.HNZ": "M/S",
    "CI.PASC.00.HHZ": "M/S",
}
EXP0013_PLAN_SCHEMA: Final = "eew.exp0013-typed-native-passband-plan/1"
EXP0013_PLAN_IDENTITY: Final = "eew-reference/exp0013-typed-native-passband-plan/1"
EXP0013_PRODUCTION_SCHEMA: Final = "eew.exp0013-typed-native-passband-production/1"
EXP0013_PRODUCTION_IDENTITY: Final = (
    "eew-core/exp0013-typed-native-passband-production-export/1"
)
EXP0013_RESULT_SCHEMA: Final = "eew.exp0013-typed-native-passband-evaluation/1"
EXP0013_EVALUATOR_IDENTITY: Final = (
    "eew-reference/exp0013-typed-native-passband-evaluation/1"
)
EXP0013_REGISTRATION_SCHEMA: Final = "eew.exp0013-typed-native-passband-registration/1"
EXP0013_REGISTRATION_STATUS: Final = (
    "registered_after_EXP_0012_terminal_unit_contradiction_before_public_"
    "successor_implementation_or_private_reaccess"
)
EXP0013_REGISTRATION_SHA256: Final = (
    "32af6644bf1484ffdd186118d63f03d3d80457bd67fbdf6225a0a800219e0d11"
)
EXP0013_ADR_SHA256: Final = (
    "a0c642a090e3ed7b600f566486a54f7b266e41ee140b58aea8f8d74dc8cd6f12"
)
EXP0013_ATTEMPT_REPORT_SHA256: Final = (
    "b56979ba2d059b8b3af01a873d8e1fac016648f1f5e9d8db396dd48a1a18ec99"
)
EXP0013_REGISTERED_UNITS: Final = {
    "CI.GSC.--.HNZ": "M/S**2",
    "CI.PASC.00.HHZ": "M/S",
}
EXP0014_PLAN_SCHEMA: Final = (
    "eew.exp0014-qualified-admitted-sample-typed-reference-plan/1"
)
EXP0014_PLAN_IDENTITY: Final = (
    "eew-reference/exp0014-qualified-admitted-sample-typed-reference-plan/1"
)
EXP0014_PRODUCTION_SCHEMA: Final = (
    "eew.exp0014-qualified-admitted-sample-typed-production/1"
)
EXP0014_PRODUCTION_IDENTITY: Final = (
    "eew-core/exp0014-qualified-admitted-sample-typed-production-export/1"
)
EXP0014_RESULT_SCHEMA: Final = (
    "eew.exp0014-qualified-admitted-sample-typed-evaluation/1"
)
EXP0014_EVALUATOR_IDENTITY: Final = (
    "eew-reference/exp0014-qualified-admitted-sample-typed-evaluation/1"
)
EXP0014_DIAGNOSTIC_SCHEMA: Final = (
    "eew.exp0014-qualified-admitted-sample-typed-diagnostic/1"
)
EXP0014_DIAGNOSTIC_IDENTITY: Final = (
    "eew-reference/exp0014-qualified-admitted-sample-typed-diagnostic/1"
)
EXP0014_REGISTRATION_SCHEMA: Final = (
    "eew.exp0014-qualified-admitted-sample-typed-reference-registration/1"
)
EXP0014_REGISTRATION_STATUS: Final = (
    "registered_after_ADR_0077_public_fixture_before_EXP_0014_implementation_"
    "or_private_access"
)
EXP0014_REGISTRATION_SHA256: Final = (
    "13f240c8d8a6e5046a3e3699c76643962b3350351115b2aa802f0f90ca555734"
)
EXP0014_ADR_SHA256: Final = (
    "9478046a0da9153cb152ae49f7dc69b184dc74aa358b5a8d3cafb168f3c85876"
)
EXP0014_PREDECESSOR_REPORT_SHA256: Final = (
    "f7b3e8f8e4343cb9b6810273ac1c5cdcd6976f43154d26b5e763fd2b484a069b"
)
EXP0014_PUBLIC_MAIN: Final = "98c3e2dfbc75485779182611e527796be187650d"
EXP0014_PUBLIC_TREE: Final = "ff5da1c0393bf584101c410014557d879c08920e"
EXP0014_PUBLIC_MANIFEST_SHA256: Final = (
    "5863a577bdccb7a3f2ea05fa37b702c254451333525bf616b26aa568d9e43aa8"
)
EXP0014_PUBLIC_RESULT_SHA256: Final = (
    "36e81e6d55a75bf5873182ed0393f9b13d87f91f03fb592b310f9c49d8f2a4e5"
)
EXP0014_PROFILE_PREFLIGHT_SCHEMA: Final = (
    "eew.exp0014-qualified-admitted-sample-profile-preflight/1"
)
EXP0014_PROFILE_PREFLIGHT_IDENTITY: Final = (
    "eew-core/exp0014-qualified-admitted-sample-profile-preflight/1"
)
EXP0014_PROFILE_INSPECTION_IDENTITY: Final = (
    "eew-ingest/strict-miniseed-profile-inspection/1"
)
EXP0014_PROFILE_ROWS_HASH_DOMAIN: Final = (
    b"eew-exp0014-qualified-admitted-sample-profile-rows-v1\0"
)
EXP0014_PROFILE_OBJECTS_HASH_DOMAIN: Final = (
    b"eew-exp0014-qualified-admitted-sample-profile-objects-v1\0"
)
EXP0014_PROFILE_PREFLIGHT_HASH_DOMAIN: Final = (
    b"eew-exp0014-qualified-admitted-sample-profile-preflight-v1\0"
)
EXP0014_ADMITTED_KIND: Final = "exp0014_admitted_integer_reference_input"
EXP0014_CANDIDATE_KIND: Final = "exp0014_production_candidate_values"
EXP0014_ADMITTED_HASH_DOMAIN: Final = (
    b"eew-exp0014-qualified-admitted-integer-reference-input-v1\0"
)
EXP0014_CANDIDATE_HASH_DOMAIN: Final = (
    b"eew-exp0014-qualified-admitted-sample-candidate-values-v1\0"
)
EXP0014_FRAME_TOPOLOGY_HASH_DOMAIN: Final = (
    b"eew-exp0014-qualified-admitted-sample-frame-topology-v1\0"
)
EXP0014_PRODUCTION_SUMMARY_HASH_DOMAIN: Final = (
    b"eew-exp0014-qualified-admitted-sample-typed-production-v1\0"
)
EXP0014_REFERENCE_SEGMENT_HASH_DOMAIN: Final = (
    b"eew-exp0014-qualified-admitted-sample-reference-segment-v1\0"
)
EXP0014_REFERENCE_FREEZE_HASH_DOMAIN: Final = (
    b"eew-exp0014-qualified-admitted-sample-reference-freeze-v1\0"
)
EXP0014_PRODUCTION_QUALIFICATION: Final = (
    "private EXP-0014 profile-qualified admitted-integer and typed candidate "
    "values for one registered offline comparison; not universal decode "
    "equivalence, response removal, detector accuracy, latency, warning, or "
    "qualification"
)
EXP0014_STEIM2_PROFILE: Final = "v2_steim2_big_512_b1000_b1001"
EXP0014_INT16_PROFILE: Final = "v2_int16_big_512_b1000_b1001"
EXP0014_REGISTERED_UNITS: Final = {
    "CI.GSC.--.HNZ": "M/S**2",
    "CI.PASC.00.HHZ": "M/S",
}
EXP0017_PLAN_SCHEMA: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-typed-reference-plan/1"
)
EXP0017_PLAN_IDENTITY: Final = (
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-plan-export/1"
)
EXP0017_PRODUCTION_SCHEMA: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-typed-production/1"
)
EXP0017_PRODUCTION_IDENTITY: Final = (
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-typed-"
    "production-export/1"
)
EXP0017_RESULT_SCHEMA: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-evaluation/1"
)
EXP0017_EVALUATOR_IDENTITY: Final = (
    "eew-reference/exp0017-observed-profile-qualified-admitted-sample-evaluation/1"
)
EXP0017_DIAGNOSTIC_SCHEMA: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-diagnostic/1"
)
EXP0017_DIAGNOSTIC_IDENTITY: Final = (
    "eew-reference/exp0017-observed-profile-qualified-admitted-sample-diagnostic/1"
)
EXP0017_REVIEW_AID_SCHEMA: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-review-aid/1"
)
EXP0017_REVIEW_AID_IDENTITY: Final = (
    "eew-reference/exp0017-observed-profile-qualified-admitted-sample-review-aid/1"
)
EXP0017_REGISTRATION_SCHEMA: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-typed-reference-"
    "registration/1"
)
EXP0017_REGISTRATION_STATUS: Final = (
    "registered_before_public_implementation_or_private_access"
)
EXP0017_REGISTRATION_SHA256: Final = (
    "036c623dfbfcec54c08e061abf0d91327c70fc260f468216b8f01a356ec8bed2"
)
EXP0017_PROFILE_PREFLIGHT_SCHEMA: Final = (
    "eew.exp0017-observed-profile-qualified-admitted-sample-profile-preflight/1"
)
EXP0017_PROFILE_PREFLIGHT_IDENTITY: Final = (
    "eew-core/exp0017-observed-profile-qualified-admitted-sample-profile-preflight/1"
)
EXP0017_PROFILE_ROWS_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-profile-rows-v1\0"
)
EXP0017_FRAME_TOPOLOGY_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-admitted-sample-frame-topology-v1\0"
)
EXP0017_REFERENCE_SEGMENT_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-admitted-sample-reference-segment-v1\0"
)
EXP0017_REFERENCE_FREEZE_HASH_DOMAIN: Final = (
    b"eew-exp0017-observed-profile-qualified-admitted-sample-reference-freeze-v1\0"
)
EXP0017_PROFILE_IDS: Final = {
    "21da2bd1c5f0b65d535c707574d4c147d82b62bb1c205c499eac29d051736b0d",
    "6b9114cf486cc9a9c0fd4e52ab9f7be976b081a001e8ac47e8ded40fa0545766",
    "85bb6162de57353422cddbb37556351eb98adab5b08546f763146c3f8c43b75f",
    "8e934d763f98c005315ef14e3270262241721b65ab9d87e36672a7ed5d736b3b",
    "96224b7d74bfb6f2908d65452ad674a3045f4b3701c29b0c7865d69d6b4bea35",
    "ebb13074bd98ef7e00f832ed74870d087c000929f1207dd30a16d5bf2e27ed13",
}
ADR0077_PUBLIC_MANIFEST_SCHEMA: Final = "eew.adr0077-typed-reference-manifest/1"
ADR0077_ADMITTED_SCHEMA: Final = "eew.adr0077-admitted-digital-samples/1"
ADR0077_EVALUATION_SCHEMA: Final = "eew.adr0077-typed-reference-evaluation/1"
ADR0077_GENERATOR_IDENTITY: Final = (
    "eew-core/adr0077-composed-typed-reference-fixture/1"
)
ADR0077_REFERENCE_IDENTITY: Final = (
    "qualified-decoder-admitted-sample-typed-reference/1"
)
ADR0077_ADMITTED_HASH_DOMAIN: Final = b"eew-adr0077-admitted-digital-samples-v1\0"
ADR0077_RESULT_HASH_DOMAIN: Final = b"eew-adr0077-typed-reference-evaluation-v1\0"
ADR0077_MAX_BUNDLE_BYTES: Final = 16 * 1_048_576
ADR0077_PUBLIC_UNITS: Final = {
    "CI.AAA.--.HNZ": "M/S**2",
    "CI.BBB.00.HHZ": "M/S",
}
ADR0077_EXPECTED_FILE_KINDS: Final = {
    "admitted-samples.json": "rust_admitted_sample_boundary",
    "configuration.json": "event_rich_configuration",
    "inputs/continuous/AAA/HNE-window_01.mseed": "miniseed3_int32",
    "inputs/continuous/AAA/HNE-window_02.mseed": "miniseed3_int32",
    "inputs/continuous/AAA/HNN-window_01.mseed": "miniseed3_int32",
    "inputs/continuous/AAA/HNN-window_02.mseed": "miniseed3_int32",
    "inputs/continuous/AAA/HNZ-window_01.mseed": "miniseed2_steim2_big",
    "inputs/continuous/AAA/HNZ-window_02.mseed": "miniseed2_steim2_big",
    "inputs/continuous/BBB/HHE-window_01.mseed": "miniseed3_int32",
    "inputs/continuous/BBB/HHE-window_02.mseed": "miniseed3_int32",
    "inputs/continuous/BBB/HHN-window_01.mseed": "miniseed3_int32",
    "inputs/continuous/BBB/HHN-window_02.mseed": "miniseed3_int32",
    "inputs/continuous/BBB/HHZ-window_01.mseed": "miniseed2_int16_big",
    "inputs/continuous/BBB/HHZ-window_02.mseed": "miniseed2_int16_big",
    "inputs/stationxml/AAA.xml": "stationxml",
    "inputs/stationxml/BBB.xml": "stationxml",
    "plan.json": "value_free_plan",
    "production.json": "rust_production_artifact",
    "receipt.json": "project_authored_receipt",
}
ADR0077_VERTICAL_OBJECTS: Final = {
    "inputs/continuous/AAA/HNZ-window_01.mseed": (
        "AAA",
        "window_01",
        "CI.AAA.--.HNZ",
        "v2_steim2_big",
    ),
    "inputs/continuous/AAA/HNZ-window_02.mseed": (
        "AAA",
        "window_02",
        "CI.AAA.--.HNZ",
        "v2_steim2_big",
    ),
    "inputs/continuous/BBB/HHZ-window_01.mseed": (
        "BBB",
        "window_01",
        "CI.BBB.00.HHZ",
        "v2_int16_big",
    ),
    "inputs/continuous/BBB/HHZ-window_02.mseed": (
        "BBB",
        "window_02",
        "CI.BBB.00.HHZ",
        "v2_int16_big",
    ),
}
_COMPONENT_QUALITY_REASON_FIELDS: Final[dict[str, dict[str, str]]] = {
    "incomplete_sample_coverage": {
        "canonical_source": "string",
        "covered": "integer",
        "required": "integer",
    },
    "incomplete_component_count": {"observed": "integer", "required": "integer"},
    "missing_vertical": {"observed": "integer"},
    "unexpected_horizontal_count": {
        "observed": "integer",
        "required": "integer",
    },
    "oblique_orientation": {
        "canonical_source": "string",
        "azimuth_degrees": "number",
        "dip_degrees": "number",
    },
    "channel_orientation_mismatch": {
        "canonical_source": "string",
        "channel": "string",
        "azimuth_degrees": "number",
        "dip_degrees": "number",
    },
    "unsupported_orientation_code": {
        "canonical_source": "string",
        "channel": "string",
    },
    "non_orthogonal_axes": {
        "first_source": "string",
        "second_source": "string",
        "deviation_degrees": "number",
    },
    "component_position_mismatch": {"canonical_source": "string"},
    "sample_rate_mismatch": {
        "canonical_source": "string",
        "reference_hz": "number",
        "observed_hz": "number",
        "maximum_relative_error": "number",
    },
    "physical_unavailable": {
        "canonical_source": "string",
        "detail": "reason_object",
    },
    "physical_unit_mismatch": {
        "canonical_source": "string",
        "reference": "physical_unit",
        "observed": "physical_unit",
    },
    "gap_before_record": {
        "canonical_source": "string",
        "duration_nanos": "integer",
    },
    "overlap_before_record": {
        "canonical_source": "string",
        "duration_nanos": "integer",
    },
    "gap_inside_window": {
        "canonical_source": "string",
        "previous_capture_record_id": "string",
        "current_capture_record_id": "string",
        "duration_nanos": "integer",
    },
    "overlap_inside_window": {
        "canonical_source": "string",
        "previous_capture_record_id": "string",
        "current_capture_record_id": "string",
        "duration_nanos": "integer",
    },
    "metadata_transition": {"canonical_source": "string"},
    "response_transition": {"canonical_source": "string"},
    "sample_rate_transition": {
        "canonical_source": "string",
        "previous_hz": "number",
        "current_hz": "number",
    },
    "transport_session_transition": {
        "canonical_source": "string",
        "previous": "string",
        "current": "string",
    },
    "continuous_processing_unavailable": {
        "canonical_source": "string",
        "reset_count": "integer",
    },
}
_PHYSICAL_UNIT_TAGS: Final = {
    "metres_per_second_squared",
    "metres_per_second",
    "metres",
}


@dataclass(frozen=True)
class NativePassbandSpec:
    """Immutable schema, registration, unit, and hash identities for one lineage."""

    experiment_id: str
    plan_schema: str
    planner_identity: str
    production_schema: str
    production_identity: str
    result_schema: str
    evaluator_identity: str
    registration_schema: str
    registration_status: str
    registration_sha256: str
    registration_field: str
    record_rows_hash_domain: bytes
    plan_summary_hash_domain: bytes
    result_hash_domain: bytes
    review_context_hash_domain: bytes
    review_selection_identity: str
    review_aid_schema: str
    registered_units: dict[str, str]
    profile_preflight_schema: str | None
    profile_preflight_identity: str | None
    profile_rows_hash_domain: bytes | None


EXP0012_SPEC: Final = NativePassbandSpec(
    experiment_id="EXP-0012",
    plan_schema=PLAN_SCHEMA,
    planner_identity=PLAN_IDENTITY,
    production_schema=PRODUCTION_SCHEMA,
    production_identity=PRODUCTION_IDENTITY,
    result_schema=RESULT_SCHEMA,
    evaluator_identity=EVALUATOR_IDENTITY,
    registration_schema=REGISTRATION_SCHEMA,
    registration_status=REGISTRATION_STATUS,
    registration_sha256=REGISTRATION_SHA256,
    registration_field="exp0012_registration_sha256",
    record_rows_hash_domain=RECORD_ROWS_HASH_DOMAIN,
    plan_summary_hash_domain=PLAN_SUMMARY_HASH_DOMAIN,
    result_hash_domain=RESULT_HASH_DOMAIN,
    review_context_hash_domain=b"eew-exp0012-review-frame-context-v1\0",
    review_selection_identity="EXP-0012-frozen-review-selection/1",
    review_aid_schema="eew.exp0012-native-passband-review-aid/1",
    registered_units=EXP0012_REGISTERED_UNITS,
    profile_preflight_schema=None,
    profile_preflight_identity=None,
    profile_rows_hash_domain=None,
)
EXP0013_SPEC: Final = NativePassbandSpec(
    experiment_id="EXP-0013",
    plan_schema=EXP0013_PLAN_SCHEMA,
    planner_identity=EXP0013_PLAN_IDENTITY,
    production_schema=EXP0013_PRODUCTION_SCHEMA,
    production_identity=EXP0013_PRODUCTION_IDENTITY,
    result_schema=EXP0013_RESULT_SCHEMA,
    evaluator_identity=EXP0013_EVALUATOR_IDENTITY,
    registration_schema=EXP0013_REGISTRATION_SCHEMA,
    registration_status=EXP0013_REGISTRATION_STATUS,
    registration_sha256=EXP0013_REGISTRATION_SHA256,
    registration_field="exp0013_registration_sha256",
    record_rows_hash_domain=b"eew-exp0013-typed-native-passband-record-rows-v1\0",
    plan_summary_hash_domain=b"eew-exp0013-typed-native-passband-plan-summary-v1\0",
    result_hash_domain=b"eew-exp0013-typed-native-passband-evaluation-v1\0",
    review_context_hash_domain=b"eew-exp0013-typed-native-passband-review-frame-context-v1\0",
    review_selection_identity="EXP-0013-frozen-typed-review-selection/1",
    review_aid_schema="eew.exp0013-typed-native-passband-review-aid/1",
    registered_units=EXP0013_REGISTERED_UNITS,
    profile_preflight_schema=None,
    profile_preflight_identity=None,
    profile_rows_hash_domain=None,
)
EXP0014_SPEC: Final = NativePassbandSpec(
    experiment_id="EXP-0014",
    plan_schema=EXP0014_PLAN_SCHEMA,
    planner_identity=EXP0014_PLAN_IDENTITY,
    production_schema=EXP0014_PRODUCTION_SCHEMA,
    production_identity=EXP0014_PRODUCTION_IDENTITY,
    result_schema=EXP0014_RESULT_SCHEMA,
    evaluator_identity=EXP0014_EVALUATOR_IDENTITY,
    registration_schema=EXP0014_REGISTRATION_SCHEMA,
    registration_status=EXP0014_REGISTRATION_STATUS,
    registration_sha256=EXP0014_REGISTRATION_SHA256,
    registration_field="exp0014_registration_sha256",
    record_rows_hash_domain=(
        b"eew-exp0014-qualified-admitted-sample-typed-reference-record-rows-v1\0"
    ),
    plan_summary_hash_domain=(
        b"eew-exp0014-qualified-admitted-sample-typed-reference-plan-v1\0"
    ),
    result_hash_domain=(b"eew-exp0014-qualified-admitted-sample-typed-evaluation-v1\0"),
    review_context_hash_domain=(
        b"eew-exp0014-qualified-admitted-sample-review-frame-context-v1\0"
    ),
    review_selection_identity="EXP-0014-frozen-qualified-review-selection/1",
    review_aid_schema=("eew.exp0014-qualified-admitted-sample-typed-review-aid/1"),
    registered_units=EXP0014_REGISTERED_UNITS,
    profile_preflight_schema=EXP0014_PROFILE_PREFLIGHT_SCHEMA,
    profile_preflight_identity=EXP0014_PROFILE_PREFLIGHT_IDENTITY,
    profile_rows_hash_domain=EXP0014_PROFILE_ROWS_HASH_DOMAIN,
)
EXP0017_SPEC: Final = NativePassbandSpec(
    experiment_id="EXP-0017",
    plan_schema=EXP0017_PLAN_SCHEMA,
    planner_identity=EXP0017_PLAN_IDENTITY,
    production_schema=EXP0017_PRODUCTION_SCHEMA,
    production_identity=EXP0017_PRODUCTION_IDENTITY,
    result_schema=EXP0017_RESULT_SCHEMA,
    evaluator_identity=EXP0017_EVALUATOR_IDENTITY,
    registration_schema=EXP0017_REGISTRATION_SCHEMA,
    registration_status=EXP0017_REGISTRATION_STATUS,
    registration_sha256=EXP0017_REGISTRATION_SHA256,
    registration_field="exp0017_registration_sha256",
    record_rows_hash_domain=(
        b"eew-exp0017-observed-profile-qualified-admitted-sample-record-rows-v1\0"
    ),
    plan_summary_hash_domain=(
        b"eew-exp0017-observed-profile-qualified-admitted-sample-plan-v1\0"
    ),
    result_hash_domain=(
        b"eew-exp0017-observed-profile-qualified-admitted-sample-evaluation-v1\0"
    ),
    review_context_hash_domain=(
        b"eew-exp0017-observed-profile-qualified-admitted-sample-review-frame-context-v1\0"
    ),
    review_selection_identity=(
        "EXP-0017-frozen-observed-profile-qualified-review-selection/1"
    ),
    review_aid_schema=EXP0017_REVIEW_AID_SCHEMA,
    registered_units=EXP0014_REGISTERED_UNITS,
    profile_preflight_schema=EXP0017_PROFILE_PREFLIGHT_SCHEMA,
    profile_preflight_identity=EXP0017_PROFILE_PREFLIGHT_IDENTITY,
    profile_rows_hash_domain=EXP0017_PROFILE_ROWS_HASH_DOMAIN,
)


class NativePassbandError(RuntimeError):
    """Typed fail-closed native-passband boundary."""


@dataclass(frozen=True)
class PlanBinding:
    """One exact value-free object topology retained for later verification."""

    station_id: str
    interval_id: str
    fdsn: str
    object_sha256: str
    path: Path
    topology: record.RecordTopology


@dataclass(frozen=True)
class ReferenceSample:
    """One independently decoded source-owned reference sample."""

    raw_value: float
    scalar_value: float
    filtered_value: float
    source_timestamp: int
    archive_record_ordinal: int
    timing_precision_basis: str
    timing_quantum_nanos: int
    segment_index: int
    segment_sample_offset: int
    valid: bool
    sensitivity_value: float
    sensitivity_frequency_hz: float
    physical_unit: str


@dataclass(frozen=True)
class StreamComparison:
    """Aggregated exact production/reference vectors for one stream."""

    station_id: str
    fdsn: str
    physical_unit: str
    production: FloatArray
    reference: FloatArray
    scalar_production: FloatArray
    scalar_reference: FloatArray
    timestamps: npt.NDArray[np.int64]
    raw_values: FloatArray
    all_production: FloatArray
    all_reference: FloatArray
    all_scalar_production: FloatArray
    all_scalar_reference: FloatArray
    all_timestamps: npt.NDArray[np.int64]
    all_raw_values: FloatArray
    all_valid: npt.NDArray[np.bool_]
    all_sensitivity_values: FloatArray
    all_sensitivity_frequencies_hz: FloatArray
    all_interval_ids: tuple[str, ...]
    review_frames: tuple[JsonObject, ...]


def _exact_false_claims(value: object, label: str) -> JsonObject:
    claims = legacy._object(value, label)
    if not claims or any(item is not False for item in claims.values()):
        raise NativePassbandError(f"{label} must contain only explicit false claims")
    return claims


def _validate_exp0012_registration(registration: JsonObject) -> None:
    """Validate the frozen internal registration without copying it publicly."""
    if (
        registration.get("schema_version") != REGISTRATION_SCHEMA
        or registration.get("experiment_id") != "EXP-0012"
        or registration.get("status") != REGISTRATION_STATUS
    ):
        raise NativePassbandError("EXP-0012 registration identity is unsupported")
    decision = legacy._object(registration.get("durable_decision"), "durable decision")
    if decision.get("id") != "ADR-0075" or decision.get("sha256") != ADR_SHA256:
        raise NativePassbandError("EXP-0012 durable decision binding changed")
    strategy = legacy._object(registration.get("new_strategy"), "new strategy")
    if (
        strategy.get("identity")
        != "native-100hz-vertical-scalar-sensitivity-causal-passband/1"
        or strategy.get("both_registered_streams_must_pass") is not True
        or strategy.get("single_stream_or_single_instrument_pass_is_sufficient")
        is not False
    ):
        raise NativePassbandError("EXP-0012 strategy boundary changed")
    public = legacy._object(
        registration.get("public_cross_language_contract"), "public contract"
    )
    if (
        public.get("schema_version") != "eew.scipy-sensitivity-passband-contract/1"
        or public.get("fixture_sha256")
        != "81fa86db65c7681192ccd8b1ea5e06a322e46ed58e43bb0e6f2af940cadd2927"
        or public.get("implementation_commit")
        != "c5e8e12d471db11502c5e8c480abab2d3c63a1be"
        or public.get("tree") != "d64ab9ef48fc16d9f77065313fd3c6406a1f29ff"
        or public.get("claims_natural_waveform_suitability") is not False
        or public.get("claims_gate_a_or_c1_pass") is not False
    ):
        raise NativePassbandError("EXP-0012 public contract binding changed")
    data = legacy._object(registration.get("data_and_splits"), "data and splits")
    streams = legacy._array(data.get("streams"), "registered streams")
    observed_streams = {
        legacy._string(legacy._object(item, "stream").get("fdsn"), "stream FDSN")
        for item in streams
    }
    if (
        data.get("receipt_sha256") != RECEIPT_SHA256
        or data.get("run_configuration_sha256") != CONFIGURATION_SHA256
        or tuple(data.get("days", ())) != REGISTERED_DAYS
        or observed_streams != set(REGISTERED_STREAMS.values())
        or data.get(
            "prior_derived_export_aggregate_plot_or_sealed_artifact_may_be_opened_or_reused"
        )
        is not False
    ):
        raise NativePassbandError("EXP-0012 corpus or non-reuse boundary changed")
    production = legacy._object(
        registration.get("production_representation"), "production representation"
    )
    if (
        production.get("sample_rate_hz") != SAMPLE_RATE_HZ
        or legacy._object(production.get("high_pass"), "high pass").get("order")
        != FILTER_ORDER
        or legacy._object(production.get("high_pass"), "high pass").get("cutoff_hz")
        != HIGH_PASS_HZ
        or legacy._object(production.get("low_pass"), "low pass").get("order")
        != FILTER_ORDER
        or legacy._object(production.get("low_pass"), "low pass").get("cutoff_hz")
        != LOW_PASS_HZ
        or production.get("warmup_samples") != WARMUP_SAMPLES
        or production.get("lookahead_samples") != 0
        or any(
            production.get(name) is not False
            for name in (
                "response_removed",
                "mean_removal",
                "time_taper",
                "frequency_taper",
                "full_response_inverse",
                "resampling",
                "interpolation",
                "orientation",
                "fitted_shift",
                "timestamp_relabeling",
                "component_fallback",
            )
        )
    ):
        raise NativePassbandError("EXP-0012 production representation changed")
    limits = legacy._object(
        legacy._object(
            registration.get("frozen_metrics_and_tolerances"), "frozen metrics"
        ).get("natural_output"),
        "natural output limits",
    )
    if (
        limits.get("reference_rms_floor") != REFERENCE_RMS_FLOOR
        or limits.get("normalized_rmse_maximum") != NRMSE_MAXIMUM
        or tuple(limits.get("rms_ratio", ())) != (RATIO_MINIMUM, RATIO_MAXIMUM)
        or tuple(limits.get("absolute_peak_ratio", ()))
        != (RATIO_MINIMUM, RATIO_MAXIMUM)
        or limits.get("zero_lag_pearson_minimum") != PEARSON_MINIMUM
        or tuple(limits.get("cross_correlation_lags", ())) != (-2, -1, 0, 1, 2)
        or limits.get("best_lag") != 0
        or limits.get("all_limits_required_for_both_streams") is not True
    ):
        raise NativePassbandError("EXP-0012 natural numerical limits changed")
    review = legacy._object(registration.get("real_record_review"), "real review")
    if (
        review.get("selection_must_not_use_production_reference_disagreement")
        is not True
        or review.get("quiet_noisy")
        != (
            "lowest_and_highest_five_percent_trimmed_reference_output_RMS_"
            "eligible_60_second_interval_per_station_outside_all_registered_"
            "catalog_contexts"
        )
        or review.get("catalog_context")
        != "all_three_predeclared_EXP_0008_event_intervals_at_both_stations"
        or review.get("instrument_classes")
        != "GSC_strong_motion_vertical_and_PASC_broadband_vertical_both_required"
        or review.get("continuity")
        != "every_vertical_stream_reset_plus_its_first_post_warmup_recovery_interval"
        or review.get("reviewer_blind_to_candidate_name") is not True
    ):
        raise NativePassbandError("EXP-0012 real-record review boundary changed")
    resource = legacy._object(
        registration.get("resource_and_execution_boundary"), "resource boundary"
    )
    if (
        resource.get("maximum_total_private_artifact_bytes")
        != MAX_PRIVATE_ARTIFACT_BYTES
        or resource.get("network_access_during_execution") is not False
        or resource.get("fresh_verified_empty_no_clobber_parent_required") is not True
        or resource.get("partial_output_inspection") is not False
        or resource.get("production_export_invocations_per_bound_attempt") != 1
        or resource.get("offline_evaluator_invocations_per_bound_attempt") != 1
    ):
        raise NativePassbandError("EXP-0012 resource or invocation boundary changed")
    _exact_false_claims(registration.get("claim_limits"), "claim limits")


def _validate_exp0013_registration(registration: JsonObject) -> None:
    if (
        registration.get("schema_version") != EXP0013_REGISTRATION_SCHEMA
        or registration.get("experiment_id") != "EXP-0013"
        or registration.get("status") != EXP0013_REGISTRATION_STATUS
    ):
        raise NativePassbandError("EXP-0013 registration identity is unsupported")
    decision = legacy._object(registration.get("durable_decision"), "durable decision")
    if decision.get("id") != "ADR-0076" or decision.get("sha256") != EXP0013_ADR_SHA256:
        raise NativePassbandError("EXP-0013 durable decision binding changed")
    predecessor = legacy._object(registration.get("predecessor"), "predecessor")
    if (
        predecessor.get("experiment_id") != "EXP-0012"
        or predecessor.get("disposition")
        != "terminal_insufficient_evidence_unit_contract_unsatisfied"
        or predecessor.get("attempt_report_sha256") != EXP0013_ATTEMPT_REPORT_SHA256
        or predecessor.get("production_artifact_created") is not False
        or predecessor.get("natural_metrics_reached") is not False
        or predecessor.get("same_experiment_retry_authorized") is not False
        or predecessor.get("registration_correction_authorized") is not False
        or predecessor.get("single_stream_narrowing_authorized") is not False
        or predecessor.get("value_free_plan_or_partial_artifact_reuse_authorized")
        is not False
    ):
        raise NativePassbandError("EXP-0013 predecessor boundary changed")
    strategy = legacy._object(registration.get("new_strategy"), "new strategy")
    unit_contract = {
        legacy._string(item.get("fdsn"), "unit-contract FDSN"): (
            legacy._string(item.get("stationxml_input_unit"), "input unit"),
            legacy._string(item.get("stationxml_output_unit"), "output unit"),
            legacy._string(item.get("typed_quantity"), "typed quantity"),
        )
        for item in (
            legacy._object(value, "unit contract")
            for value in legacy._array(
                strategy.get("stream_unit_contract"), "stream unit contract"
            )
        )
    }
    if (
        strategy.get("identity")
        != "typed-native-100hz-vertical-scalar-sensitivity-causal-passband/1"
        or unit_contract
        != {
            "CI.GSC.--.HNZ": ("M/S**2", "COUNTS", "acceleration"),
            "CI.PASC.00.HHZ": ("M/S", "COUNTS", "velocity"),
        }
        or strategy.get("same_unit_required_across_streams") is not False
        or strategy.get("implicit_unit_conversion") is not False
        or strategy.get("cross_unit_amplitude_pooling") is not False
        or strategy.get("shared_cross_unit_filter_or_normalization_state") is not False
        or strategy.get("both_registered_streams_must_pass") is not True
        or strategy.get("single_stream_or_single_instrument_pass_is_sufficient")
        is not False
    ):
        raise NativePassbandError("EXP-0013 strategy or unit boundary changed")
    public = legacy._object(
        registration.get("public_pre_access_contract"), "public contract"
    )
    if (
        public.get("must_merge_and_pass_before_new_private_access") is not True
        or public.get("provider_data") is not False
        or public.get("fixture_path")
        != "tests/fixtures/scipy-typed-native-passband/v1/end_to_end_reference.json"
        or public.get("schema_version") != "eew.scipy-typed-native-passband-contract/1"
        or set(public.get("required_station_classes", ()))
        != {
            "M/S**2_to_COUNTS_strong_motion_vertical",
            "M/S_to_COUNTS_broadband_vertical",
        }
        or public.get("claims_natural_waveform_suitability") is not False
        or public.get("claims_gate_a_or_c1_pass") is not False
    ):
        raise NativePassbandError("EXP-0013 public prerequisite changed")
    data = legacy._object(registration.get("data_and_splits"), "data and splits")
    streams = {
        legacy._string(item.get("fdsn"), "stream FDSN"): legacy._string(
            item.get("typed_quantity"), "stream typed quantity"
        )
        for item in (
            legacy._object(value, "stream")
            for value in legacy._array(data.get("streams"), "registered streams")
        )
    }
    if (
        data.get("receipt_sha256") != RECEIPT_SHA256
        or data.get("run_configuration_sha256") != CONFIGURATION_SHA256
        or tuple(data.get("days", ())) != REGISTERED_DAYS
        or streams
        != {
            "CI.GSC.--.HNZ": "acceleration",
            "CI.PASC.00.HHZ": "velocity",
        }
        or data.get("new_provider_listing_request_download_substitution_or_expansion")
        is not False
        or data.get(
            "prior_EXP_0012_plan_export_result_plot_or_partial_artifact_may_be_"
            "opened_or_reused"
        )
        is not False
    ):
        raise NativePassbandError("EXP-0013 corpus or non-reuse boundary changed")
    schemas = legacy._object(
        registration.get("schemas_and_commands_to_implement"), "schemas and commands"
    )
    if (
        schemas.get("plan_schema") != EXP0013_PLAN_SCHEMA
        or schemas.get("planner_identity") != EXP0013_PLAN_IDENTITY
        or schemas.get("production_schema") != EXP0013_PRODUCTION_SCHEMA
        or schemas.get("exporter_identity") != EXP0013_PRODUCTION_IDENTITY
        or schemas.get("evaluation_schema") != EXP0013_RESULT_SCHEMA
        or schemas.get("evaluator_identity") != EXP0013_EVALUATOR_IDENTITY
        or schemas.get("review_aid_schema")
        != "eew.exp0013-typed-native-passband-review-aid/1"
        or schemas.get("legacy_EXP_0012_reader_and_failure_evidence_preserved")
        is not True
    ):
        raise NativePassbandError("EXP-0013 schema boundary changed")
    production = legacy._object(
        registration.get("production_representation"), "production representation"
    )
    if (
        production.get("sample_rate_hz") != SAMPLE_RATE_HZ
        or legacy._object(production.get("high_pass"), "high pass").get("order")
        != FILTER_ORDER
        or legacy._object(production.get("high_pass"), "high pass").get("cutoff_hz")
        != HIGH_PASS_HZ
        or legacy._object(production.get("low_pass"), "low pass").get("order")
        != FILTER_ORDER
        or legacy._object(production.get("low_pass"), "low pass").get("cutoff_hz")
        != LOW_PASS_HZ
        or production.get("warmup_samples") != WARMUP_SAMPLES
        or production.get("lookahead_samples") != 0
        or production.get("state_partition")
        != "exact_stream_and_metadata_epoch_never_shared_between_units"
        or any(
            production.get(name) is not False
            for name in (
                "response_removed",
                "mean_removal",
                "time_or_frequency_taper",
                "full_response_inverse",
                "integration",
                "differentiation",
                "unit_coercion",
                "resampling",
                "interpolation",
                "orientation",
                "fitted_shift",
                "timestamp_relabeling",
                "component_fallback",
            )
        )
    ):
        raise NativePassbandError("EXP-0013 production representation changed")
    limits = legacy._object(
        legacy._object(
            registration.get("frozen_metrics_and_tolerances"), "frozen metrics"
        ).get("natural_output_per_stream_same_unit_only"),
        "natural output limits",
    )
    if (
        limits.get("reference_rms_floor") != REFERENCE_RMS_FLOOR
        or limits.get("normalized_rmse_maximum") != NRMSE_MAXIMUM
        or tuple(limits.get("rms_ratio", ())) != (RATIO_MINIMUM, RATIO_MAXIMUM)
        or tuple(limits.get("absolute_peak_ratio", ()))
        != (RATIO_MINIMUM, RATIO_MAXIMUM)
        or limits.get("zero_lag_pearson_minimum") != PEARSON_MINIMUM
        or tuple(limits.get("cross_correlation_lags", ())) != (-2, -1, 0, 1, 2)
        or limits.get("best_lag") != 0
        or limits.get("all_limits_required_for_both_streams") is not True
        or limits.get("cross_unit_numerical_comparison") is not False
    ):
        raise NativePassbandError("EXP-0013 natural numerical limits changed")
    review = legacy._object(registration.get("real_record_review"), "real review")
    if (
        review.get("selection_must_not_use_production_reference_disagreement")
        is not True
        or review.get("catalog_context")
        != "all_three_predeclared_EXP_0008_event_intervals_at_both_stations"
        or review.get("instrument_and_unit_classes")
        != "GSC_strong_motion_acceleration_and_PASC_broadband_velocity_both_required"
        or review.get("continuity")
        != "every_vertical_stream_reset_plus_its_first_post_warmup_recovery_interval"
        or review.get("reviewer_blind_to_candidate_name") is not True
    ):
        raise NativePassbandError("EXP-0013 real-record review boundary changed")
    resource = legacy._object(
        registration.get("resource_and_execution_boundary"), "resource boundary"
    )
    if (
        resource.get("maximum_total_private_artifact_bytes")
        != MAX_PRIVATE_ARTIFACT_BYTES
        or resource.get("maximum_value_free_plan_bytes") != MAX_PLAN_BYTES
        or resource.get("network_access_during_execution") is not False
        or resource.get("fresh_verified_empty_no_clobber_parent_required") is not True
        or resource.get("partial_output_inspection") is not False
        or resource.get("value_free_planner_invocations_per_bound_attempt") != 1
        or resource.get("production_export_invocations_per_bound_attempt") != 1
        or resource.get("offline_evaluator_invocations_per_bound_attempt") != 1
    ):
        raise NativePassbandError("EXP-0013 resource or invocation boundary changed")
    _exact_false_claims(registration.get("claim_limits"), "claim limits")


def _validate_exp0014_registration(registration: JsonObject) -> None:
    if (
        registration.get("schema_version") != EXP0014_REGISTRATION_SCHEMA
        or registration.get("experiment_id") != "EXP-0014"
        or registration.get("status") != EXP0014_REGISTRATION_STATUS
    ):
        raise NativePassbandError("EXP-0014 registration identity is unsupported")
    decision = legacy._object(registration.get("durable_decision"), "durable decision")
    predecessor = legacy._object(registration.get("predecessor"), "predecessor")
    strategy = legacy._object(registration.get("new_strategy"), "new strategy")
    if (
        decision.get("id") != "ADR-0077"
        or decision.get("sha256") != EXP0014_ADR_SHA256
        or decision.get("selected_reference_identity")
        != "qualified-decoder-admitted-sample-typed-reference/1"
        or predecessor.get("experiment_id") != "EXP-0013"
        or predecessor.get("disposition") != "terminal_complete_fail"
        or predecessor.get("attempt_report_sha256") != EXP0014_PREDECESSOR_REPORT_SHA256
        or predecessor.get("same_lineage_retry_authorized") is not False
        or predecessor.get(
            "plan_production_result_diagnostic_plot_or_outcome_reuse_authorized"
        )
        is not False
        or strategy.get("identity")
        != "qualified-decoder-admitted-sample-typed-reference/1"
        or strategy.get("production_decoder_is_unchecked_or_universal_oracle")
        is not False
        or strategy.get(
            "production_scalar_coefficient_filtered_residual_or_prior_outcome_"
            "used_as_reference_input"
        )
        is not False
        or strategy.get("both_registered_streams_must_pass") is not True
        or strategy.get("single_stream_or_single_instrument_pass_is_sufficient")
        is not False
    ):
        raise NativePassbandError("EXP-0014 decision or strategy boundary changed")
    public = legacy._object(
        registration.get("public_pre_access_contract"), "public prerequisite"
    )
    if (
        public.get("satisfied_before_registration") is not True
        or public.get("provider_data") is not False
        or public.get("private_or_predecessor_artifact_used") is not False
        or public.get("merged_main_commit") != EXP0014_PUBLIC_MAIN
        or public.get("merged_main_tree") != EXP0014_PUBLIC_TREE
        or public.get("manifest_sha256") != EXP0014_PUBLIC_MANIFEST_SHA256
        or public.get("result_file_sha256") != EXP0014_PUBLIC_RESULT_SHA256
        or public.get("all_registered_public_invariants_pass") is not True
        or public.get("claims_natural_waveform_suitability") is not False
        or public.get("claims_gate_a_or_C1_pass") is not False
    ):
        raise NativePassbandError("EXP-0014 public prerequisite changed")
    raw_profiles = legacy._object(
        registration.get("qualified_raw_profiles"), "qualified raw profiles"
    )
    profiles = {
        legacy._string(item.get("profile_id"), "profile id"): item
        for item in (
            legacy._object(value, "qualified profile")
            for value in legacy._array(raw_profiles.get("profiles"), "profiles")
        )
    }
    if (
        raw_profiles.get("classification_occurs_before_full_decode_or_amplitude_access")
        is not True
        or raw_profiles.get("unknown_ambiguous_or_unqualified_profile_verdict")
        != "insufficient_evidence"
        or raw_profiles.get("post_access_profile_addition_or_substitution_authorized")
        is not False
        or set(profiles) != {EXP0014_STEIM2_PROFILE, EXP0014_INT16_PROFILE}
    ):
        raise NativePassbandError("EXP-0014 profile gate changed")
    for profile_id, encoding in (
        (EXP0014_STEIM2_PROFILE, "Steim_2"),
        (EXP0014_INT16_PROFILE, "INT16"),
    ):
        profile = profiles[profile_id]
        if (
            profile.get("miniSEED_version") != 2
            or profile.get("encoding_name") != encoding
            or profile.get("byte_order") != "big"
            or profile.get("record_length_bytes") != 512
            or profile.get("data_offset_bytes") != 64
            or tuple(profile.get("blockette_chain", ())) != (1000, 1001)
            or profile.get("sample_rate_factor") != 100
            or profile.get("sample_rate_multiplier") != 1
            or profile.get("effective_sample_rate_hz") != SAMPLE_RATE_HZ
            or profile.get("timing_correction_field") != 0
            or profile.get("io_clock_locked") is not True
            or profile.get("blockette_1001_required") is not True
            or profile.get("timing_precision_basis") != "mini_seed2_blockette1001"
            or profile.get("timing_quantum_nanos") != 1_000
        ):
            raise NativePassbandError("EXP-0014 exact profile predicate changed")
    data = legacy._object(registration.get("data_and_splits"), "data and splits")
    if (
        data.get("receipt_sha256") != RECEIPT_SHA256
        or data.get("run_configuration_sha256") != CONFIGURATION_SHA256
        or tuple(data.get("days", ())) != REGISTERED_DAYS
        or data.get("protected_holdout") is not None
        or data.get("new_provider_listing_request_download_substitution_or_expansion")
        is not False
        or data.get(
            "prior_EXP_0012_or_EXP_0013_plan_production_result_diagnostic_plot_"
            "review_aid_or_outcome_may_be_opened_or_reused"
        )
        is not False
    ):
        raise NativePassbandError("EXP-0014 corpus or non-reuse boundary changed")
    schemas = legacy._object(
        registration.get("schemas_and_commands_to_implement"), "schemas and commands"
    )
    if (
        schemas.get("plan_schema") != EXP0014_PLAN_SCHEMA
        or schemas.get("planner_identity") != EXP0014_PLAN_IDENTITY
        or schemas.get("production_schema") != EXP0014_PRODUCTION_SCHEMA
        or schemas.get("exporter_identity") != EXP0014_PRODUCTION_IDENTITY
        or schemas.get("evaluation_schema") != EXP0014_RESULT_SCHEMA
        or schemas.get("evaluator_identity") != EXP0014_EVALUATOR_IDENTITY
        or schemas.get("diagnostic_schema") != EXP0014_DIAGNOSTIC_SCHEMA
        or schemas.get("review_aid_schema") != EXP0014_SPEC.review_aid_schema
        or schemas.get("profile_preflight_schema") != EXP0014_PROFILE_PREFLIGHT_SCHEMA
        or schemas.get(
            "legacy_EXP_0008_through_EXP_0013_readers_and_terminal_evidence_preserved"
        )
        is not True
        or schemas.get("EXP_0013_schema_or_artifact_accepted_by_EXP_0014_reader")
        is not False
    ):
        raise NativePassbandError("EXP-0014 schema boundary changed")
    production = legacy._object(
        registration.get("production_artifact_contract"), "production contract"
    )
    if (
        production.get("one_full_private_decode_per_bound_attempt") is not True
        or production.get("sample_rate_hz") != SAMPLE_RATE_HZ
        or production.get("warmup_samples") != WARMUP_SAMPLES
        or production.get("lookahead_samples") != 0
        or any(
            production.get(name) is not False
            for name in (
                "response_removed",
                "full_response_inverse",
                "integration",
                "differentiation",
                "unit_coercion",
                "resampling",
                "interpolation",
                "orientation",
                "fitted_shift",
                "timestamp_relabeling",
                "hidden_delay",
                "value_selected_exclusion",
            )
        )
    ):
        raise NativePassbandError("EXP-0014 production contract changed")
    reference = legacy._object(
        registration.get("independent_reference"), "independent reference"
    )
    if (
        reference.get("identity")
        != "qualified-decoder-admitted-sample-typed-reference/1"
        or reference.get("raw_decode") != "not_repeated_for_private_natural_records"
        or reference.get(
            "reference_topology_frozen_and_hashed_before_production_values_are_read"
        )
        is not True
        or reference.get(
            "production_coefficient_scalar_filtered_residual_plot_or_prior_result_"
            "used_by_reference"
        )
        is not False
    ):
        raise NativePassbandError("EXP-0014 independent reference changed")
    limits = legacy._object(
        legacy._object(
            registration.get("frozen_metrics_and_tolerances"), "frozen metrics"
        ).get("natural_output_per_stream_same_unit_only"),
        "natural output limits",
    )
    if (
        limits.get("reference_rms_floor") != REFERENCE_RMS_FLOOR
        or limits.get("normalized_rmse_maximum") != NRMSE_MAXIMUM
        or tuple(limits.get("rms_ratio", ())) != (RATIO_MINIMUM, RATIO_MAXIMUM)
        or tuple(limits.get("absolute_peak_ratio", ()))
        != (RATIO_MINIMUM, RATIO_MAXIMUM)
        or limits.get("zero_lag_pearson_minimum") != PEARSON_MINIMUM
        or tuple(limits.get("cross_correlation_lags", ())) != (-2, -1, 0, 1, 2)
        or limits.get("best_lag") != 0
        or limits.get("all_limits_required_for_both_streams") is not True
    ):
        raise NativePassbandError("EXP-0014 numerical limits changed")
    resource = legacy._object(
        registration.get("resource_and_execution_boundary"), "resource boundary"
    )
    if (
        resource.get("maximum_total_private_artifact_bytes")
        != MAX_PRIVATE_ARTIFACT_BYTES
        or resource.get("maximum_value_free_preflight_and_plan_bytes") != MAX_PLAN_BYTES
        or resource.get("network_access_during_execution") is not False
        or resource.get("profile_preflight_invocations_per_bound_attempt") != 1
        or resource.get("value_free_planner_invocations_per_bound_attempt") != 1
        or resource.get("production_export_invocations_per_bound_attempt") != 1
        or resource.get("offline_evaluator_invocations_per_bound_attempt") != 1
    ):
        raise NativePassbandError("EXP-0014 resource or invocation boundary changed")
    _exact_false_claims(registration.get("claim_limits"), "claim limits")


def validate_registration(
    registration: JsonObject, spec: NativePassbandSpec = EXP0012_SPEC
) -> None:
    """Validate one frozen internal registration without copying it publicly."""
    if spec is EXP0012_SPEC:
        _validate_exp0012_registration(registration)
    elif spec is EXP0013_SPEC:
        _validate_exp0013_registration(registration)
    elif spec is EXP0014_SPEC:
        _validate_exp0014_registration(registration)
    else:
        raise NativePassbandError("native-passband experiment specification is unknown")


def _validate_review_criteria(criteria: JsonObject) -> JsonObject:
    legacy.validate_criteria(criteria)
    review = legacy._object(criteria.get("review_plan"), "review plan")
    if (
        review.get("review_all_predeclared_catalog_contexts") is not True
        or review.get("required_morphologies") != ["impulsive", "emergent"]
        or review.get("continuity_identity") != "every-reset-plus-first-recovery/1"
        or review.get("catalog_supplies_phase_truth") is not False
    ):
        raise NativePassbandError("EXP-0012 inherited review plan changed")
    return review


def _require_registered_corpus_hashes(
    receipt_sha256: str, configuration_sha256: str
) -> None:
    if receipt_sha256 != RECEIPT_SHA256 or configuration_sha256 != CONFIGURATION_SHA256:
        raise NativePassbandError("EXP-0012 receipt or configuration hash changed")


def _validate_configuration(
    configuration: JsonObject, registration: JsonObject
) -> None:
    data = legacy._object(registration.get("data_and_splits"), "registration data")
    if (
        configuration.get("schema_version") != legacy.CONFIGURATION_SCHEMA
        or configuration.get("native_sample_rate_hz") != 100
        or configuration.get("candidate_valid_sample_floor_per_station") != SAMPLE_FLOOR
    ):
        raise NativePassbandError("EXP-0012 run configuration identity changed")
    intervals = legacy._array(configuration.get("intervals"), "configuration intervals")
    if len(intervals) != len(REGISTERED_DAYS):
        raise NativePassbandError("EXP-0012 configuration interval count changed")
    stations = legacy._array(configuration.get("stations"), "configuration stations")
    station_ids = {
        legacy._string(legacy._object(item, "station").get("station_id"), "station id")
        for item in stations
    }
    if station_ids != set(REGISTERED_STREAMS):
        raise NativePassbandError("EXP-0012 configuration station set changed")
    for station_value in stations:
        station = legacy._object(station_value, "station")
        station_id = legacy._string(station.get("station_id"), "station id")
        verticals = [
            legacy._object(stream, "stream")
            for stream in legacy._array(station.get("streams"), "station streams")
            if legacy._object(stream, "stream").get("role") == "vertical"
        ]
        if (
            len(verticals) != 1
            or verticals[0].get("fdsn") != REGISTERED_STREAMS[station_id]
        ):
            raise NativePassbandError("EXP-0012 exact vertical stream changed")
        if len(legacy._array(verticals[0].get("objects"), "vertical objects")) != len(
            intervals
        ):
            raise NativePassbandError("EXP-0012 vertical object coverage changed")
    corpus = legacy._object(configuration.get("corpus"), "configuration corpus")
    if corpus.get("acquisition_receipt_sha256") != data.get("receipt_sha256"):
        raise NativePassbandError("EXP-0012 receipt binding changed")


def _validate_exp0014_profile_preflight(
    preflight: JsonObject,
    *,
    preflight_sha256: str,
    configuration_sha256: str,
    receipt_sha256: str = RECEIPT_SHA256,
) -> None:
    legacy._require_exact_fields(
        preflight,
        {
            "schema_version",
            "inspector_identity",
            "header_inspection_identity",
            "evidence_class",
            "experiment_id",
            "exp0014_registration_sha256",
            "configuration_sha256",
            "receipt_sha256",
            "provider_id",
            "qualified_profiles",
            "object_summaries",
            "object_summaries_sha256",
            "observed_profile_counts",
            "records_inspected",
            "qualified_records",
            "profile_rows_sha256",
            "retained_failures",
            "unretained_failure_count",
            "verdict",
            "claim_limits",
            "deterministic_summary_sha256",
        },
        "EXP-0014 profile preflight",
    )
    if (
        preflight.get("schema_version") != EXP0014_PROFILE_PREFLIGHT_SCHEMA
        or preflight.get("inspector_identity") != EXP0014_PROFILE_PREFLIGHT_IDENTITY
        or preflight.get("header_inspection_identity")
        != EXP0014_PROFILE_INSPECTION_IDENTITY
        or preflight.get("evidence_class") != EVIDENCE_CLASS
        or preflight.get("experiment_id") != "EXP-0014"
        or preflight.get("exp0014_registration_sha256") != EXP0014_REGISTRATION_SHA256
        or preflight.get("configuration_sha256") != configuration_sha256
        or preflight.get("receipt_sha256") != receipt_sha256
        or preflight.get("provider_id") != "scedc-pds"
        or preflight.get("verdict") != "pass"
        or preflight.get("retained_failures") != []
        or preflight.get("unretained_failure_count") != 0
    ):
        raise NativePassbandError(
            "EXP-0014 profile preflight did not pass its frozen identity"
        )
    profiles = legacy._array(preflight.get("qualified_profiles"), "qualified profiles")
    if len(profiles) != 2:
        raise NativePassbandError("EXP-0014 qualified profile count changed")
    observed_profile_ids: list[str] = []
    for value in profiles:
        profile = legacy._object(value, "qualified profile")
        legacy._require_exact_fields(
            profile,
            {
                "profile_id",
                "format_version",
                "data_quality_indicator",
                "encoding",
                "encoding_code",
                "byte_order",
                "record_length_bytes",
                "fixed_header_bytes",
                "data_offset_bytes",
                "blockette_count",
                "blockette_chain",
                "blockette_1000_word_order",
                "blockette_1000_record_length_exponent",
                "blockette_1000_reserved",
                "sample_rate_factor",
                "sample_rate_multiplier",
                "effective_sample_rate_hz",
                "timing_correction_units_100_microseconds",
                "activity_time_correction_applied",
                "io_clock_locked",
                "data_quality_flags",
                "blockette_1001_required",
                "blockette_1001_microsecond_correction",
                "blockette_1001_reserved",
                "timing_quality_minimum",
                "timing_quality_maximum",
                "blockette_1001_frame_count",
                "timing_precision_basis",
                "timing_quantum_nanos",
                "sample_count_minimum",
                "sample_count_maximum",
                "official_libmseed_public_case",
                "secondary_decoder",
            },
            "qualified profile",
        )
        profile_id = legacy._string(profile.get("profile_id"), "profile id")
        expected_encoding = (
            ("steim2", 11, "v2-steim2-big-multiframe")
            if profile_id == EXP0014_STEIM2_PROFILE
            else ("int16", 1, "v2-int16-big")
            if profile_id == EXP0014_INT16_PROFILE
            else None
        )
        if expected_encoding is None or (
            profile.get("format_version") != "v2"
            or profile.get("data_quality_indicator") != "D"
            or profile.get("encoding") != expected_encoding[0]
            or profile.get("encoding_code") != expected_encoding[1]
            or profile.get("byte_order") != "big"
            or profile.get("record_length_bytes") != 512
            or profile.get("fixed_header_bytes") != 48
            or profile.get("data_offset_bytes") != 64
            or profile.get("blockette_count") != 2
            or profile.get("blockette_chain") != [1000, 1001]
            or profile.get("blockette_1000_word_order") != 1
            or profile.get("blockette_1000_record_length_exponent") != 9
            or profile.get("blockette_1000_reserved") != 0
            or profile.get("sample_rate_factor") != 100
            or profile.get("sample_rate_multiplier") != 1
            or profile.get("effective_sample_rate_hz") != SAMPLE_RATE_HZ
            or profile.get("timing_correction_units_100_microseconds") != 0
            or profile.get("activity_time_correction_applied") is not False
            or profile.get("io_clock_locked") is not True
            or profile.get("data_quality_flags") != 0
            or profile.get("blockette_1001_required") is not True
            or profile.get("blockette_1001_microsecond_correction") != 0
            or profile.get("blockette_1001_reserved") != 0
            or profile.get("timing_quality_minimum") != 0
            or profile.get("timing_quality_maximum") != 100
            or profile.get("blockette_1001_frame_count") != 0
            or profile.get("timing_precision_basis") != "mini_seed2_blockette1001"
            or profile.get("timing_quantum_nanos") != 1_000
            or profile.get("sample_count_minimum") != 1
            or profile.get("sample_count_maximum") != 200
            or profile.get("official_libmseed_public_case") != expected_encoding[2]
            or profile.get("secondary_decoder") != "ObsPy 1.5.0"
        ):
            raise NativePassbandError("EXP-0014 qualified profile changed")
        observed_profile_ids.append(profile_id)
    if observed_profile_ids != [EXP0014_STEIM2_PROFILE, EXP0014_INT16_PROFILE]:
        raise NativePassbandError("EXP-0014 qualified profile ordering changed")
    object_rows: list[list[object]] = []
    object_summaries = legacy._array(
        preflight.get("object_summaries"), "profile object summaries"
    )
    for value in object_summaries:
        summary = legacy._object(value, "profile object summary")
        legacy._require_exact_fields(
            summary,
            {
                "station_id",
                "interval_id",
                "fdsn",
                "object_sha256",
                "object_bytes",
                "records_inspected",
                "qualified_records",
                "profile_counts",
                "first_record_start_unix_nanos",
                "last_record_end_exclusive_unix_nanos",
                "profile_rows_sha256",
                "failures",
            },
            "profile object summary",
        )
        object_rows.append(
            [
                summary["station_id"],
                summary["interval_id"],
                summary["fdsn"],
                legacy._sha256(summary["object_sha256"], "object SHA-256"),
                legacy._integer(summary["object_bytes"], "object bytes"),
                legacy._integer(summary["records_inspected"], "records inspected"),
                legacy._integer(summary["qualified_records"], "qualified records"),
                legacy._object(summary["profile_counts"], "profile counts"),
                summary["first_record_start_unix_nanos"],
                summary["last_record_end_exclusive_unix_nanos"],
                legacy._sha256(summary["profile_rows_sha256"], "profile rows hash"),
                legacy._integer(summary["failures"], "profile failures"),
            ]
        )
    object_hash = record._domain_hash(EXP0014_PROFILE_OBJECTS_HASH_DOMAIN, object_rows)
    if preflight.get("object_summaries_sha256") != object_hash:
        raise NativePassbandError("EXP-0014 object-summary hash changed")
    records_inspected = legacy._integer(
        preflight.get("records_inspected"), "records inspected"
    )
    qualified_records = legacy._integer(
        preflight.get("qualified_records"), "qualified records"
    )
    if records_inspected <= 0 or records_inspected != qualified_records:
        raise NativePassbandError("EXP-0014 preflight did not qualify every record")
    observed_counts = legacy._object(
        preflight.get("observed_profile_counts"), "observed profile counts"
    )
    if (
        any(
            key not in {EXP0014_STEIM2_PROFILE, EXP0014_INT16_PROFILE}
            or legacy._integer(value, "observed profile count") <= 0
            for key, value in observed_counts.items()
        )
        or sum(int(value) for value in observed_counts.values()) != records_inspected
    ):
        raise NativePassbandError("EXP-0014 observed profile counts changed")
    claims = legacy._object(preflight.get("claim_limits"), "preflight claims")
    expected_claim_fields = {
        "waveform_amplitudes_accessed",
        "full_sample_decode_used",
        "profile_substitution_or_addition_authorized",
        "natural_waveform_suitability",
        "universal_miniseed_equivalence",
        "detector_or_picker_selection",
        "captured_or_modeled_latency",
        "warning_capability",
        "operational_qualification",
    }
    legacy._require_exact_fields(claims, expected_claim_fields, "preflight claims")
    if any(value is not False for value in claims.values()):
        raise NativePassbandError("EXP-0014 preflight claim boundary expanded")
    failures: list[list[object]] = []
    summary_values = [
        preflight["schema_version"],
        preflight["inspector_identity"],
        preflight["header_inspection_identity"],
        preflight["exp0014_registration_sha256"],
        preflight["configuration_sha256"],
        preflight["receipt_sha256"],
        preflight["object_summaries_sha256"],
        observed_counts,
        records_inspected,
        qualified_records,
        legacy._sha256(preflight.get("profile_rows_sha256"), "profile rows hash"),
        failures,
        0,
        "pass",
        [False] * 9,
    ]
    expected_summary = record._domain_hash(
        EXP0014_PROFILE_PREFLIGHT_HASH_DOMAIN, summary_values
    )
    if preflight.get("deterministic_summary_sha256") != expected_summary:
        raise NativePassbandError("EXP-0014 preflight summary hash changed")
    legacy._sha256(preflight_sha256, "profile preflight SHA-256")


def _exp0014_profile_id(raw: bytes) -> tuple[str, int]:
    if len(raw) != 512 or raw[6:8] != b"D ":
        raise NativePassbandError("EXP-0014 record framing or quality is unqualified")
    sample_count = int.from_bytes(raw[30:32], "big")
    if (
        not 1 <= sample_count <= 200
        or int.from_bytes(raw[32:34], "big", signed=True) != 100
        or int.from_bytes(raw[34:36], "big", signed=True) != 1
        or raw[36] & 0x02 != 0
        or raw[37] & 0x20 == 0
        or raw[38] != 0
        or raw[39] != 2
        or int.from_bytes(raw[40:44], "big", signed=True) != 0
        or int.from_bytes(raw[44:46], "big") != 64
        or int.from_bytes(raw[46:48], "big") != 48
        or int.from_bytes(raw[48:50], "big") != 1000
        or int.from_bytes(raw[50:52], "big") != 56
        or raw[53] != 1
        or raw[54] != 9
        or raw[55] != 0
        or int.from_bytes(raw[56:58], "big") != 1001
        or int.from_bytes(raw[58:60], "big") != 0
        or raw[60] > 100
        or int.from_bytes(raw[61:62], "big", signed=True) != 0
        or raw[62] != 0
        or raw[63] != 0
    ):
        raise NativePassbandError("EXP-0014 exact profile fields are unqualified")
    encoding = raw[52]
    if encoding == 11:
        return EXP0014_STEIM2_PROFILE, raw[60]
    if encoding == 1:
        return EXP0014_INT16_PROFILE, raw[60]
    raise NativePassbandError("EXP-0014 miniSEED encoding is unqualified")


def _exp0014_profile_rows_for_object(
    data: bytes,
    *,
    station_id: str,
    interval_id: str,
    fdsn: str,
    object_sha256: str,
) -> tuple[list[list[object]], dict[int, tuple[str, int]], list[object]]:
    rows: list[list[object]] = []
    profile_by_ordinal: dict[int, tuple[str, int]] = {}
    profile_counts: Counter[str] = Counter()
    offset = 0
    ordinal = 0
    first_start: int | None = None
    last_end: int | None = None
    while offset < len(data):
        if ordinal >= 1_000_000:
            raise NativePassbandError("EXP-0014 object exceeds the record-count bound")
        record_length, basis, quantum, _, _ = record._record_layout(data, offset)
        raw = data[offset : offset + record_length]
        _, start, count, warnings_seen = record._decode_record_header(
            raw, fdsn, basis, quantum, headonly=True
        )
        if warnings_seen:
            raise NativePassbandError("ObsPy warned during EXP-0014 header planning")
        profile_id, timing_quality = _exp0014_profile_id(raw)
        end = start + count * SAMPLE_PERIOD_NANOS
        rows.append(
            [
                station_id,
                interval_id,
                fdsn,
                object_sha256,
                ordinal,
                offset,
                record._sha256_bytes(raw),
                profile_id,
                record_length,
                start,
                end,
                count,
                timing_quality,
                raw[36],
                raw[37],
                raw[38],
            ]
        )
        profile_by_ordinal[ordinal] = (profile_id, offset)
        profile_counts[profile_id] += 1
        if first_start is None:
            first_start = start
        last_end = end
        offset += record_length
        ordinal += 1
    if offset != len(data) or not rows:
        raise NativePassbandError("EXP-0014 profile walk is incomplete")
    rows_hash = record._domain_hash(EXP0014_PROFILE_ROWS_HASH_DOMAIN, rows)
    summary: list[object] = [
        station_id,
        interval_id,
        fdsn,
        object_sha256,
        len(data),
        len(rows),
        len(rows),
        dict(sorted(profile_counts.items())),
        first_start,
        last_end,
        rows_hash,
        0,
    ]
    return rows, profile_by_ordinal, summary


def _hash_rows(rows: list[JsonObject], spec: NativePassbandSpec = EXP0012_SPEC) -> str:
    values: list[list[object]] = []
    for row in rows:
        value: list[object] = [
            row["station_id"],
            row["interval_id"],
            row["fdsn"],
            row["object_content_sha256"],
            row["archive_record_ordinal"],
            row["record_sha256"],
            row["record_start_unix_nanos"],
            row["sample_count"],
            row["timing_precision_basis"],
            row["timing_quantum_nanos"],
            row["segment_index"],
            row["segment_sample_offset"],
        ]
        if spec is EXP0014_SPEC:
            value.extend([row["record_offset_bytes"], row["profile_id"]])
        values.append(value)
    return record._domain_hash(spec.record_rows_hash_domain, values)


def _candidate_counts(
    rows: list[JsonObject], configuration: JsonObject
) -> dict[str, int]:
    bounds = {
        legacy._string(item.get("interval_id"), "interval id"): (
            legacy._integer(item.get("start_unix_nanos"), "interval start"),
            legacy._integer(item.get("end_exclusive_unix_nanos"), "interval end"),
        )
        for item in (
            legacy._object(value, "interval")
            for value in legacy._array(configuration.get("intervals"), "intervals")
        )
    }
    counts: Counter[str] = Counter()
    for row in rows:
        start, end = bounds[legacy._string(row["interval_id"], "row interval")]
        record_start = legacy._integer(row["record_start_unix_nanos"], "record start")
        sample_count = legacy._integer(row["sample_count"], "sample count")
        segment_offset = legacy._integer(
            row["segment_sample_offset"], "segment sample offset"
        )
        fdsn = legacy._string(row["fdsn"], "row FDSN")
        for source_index in range(sample_count):
            timestamp = record_start + source_index * SAMPLE_PERIOD_NANOS
            if (
                start <= timestamp < end
                and segment_offset + source_index >= WARMUP_SAMPLES
            ):
                counts[fdsn] += 1
    return dict(sorted(counts.items()))


def _build_plan(
    object_root: Path,
    receipt: JsonObject,
    configuration: JsonObject,
    configuration_sha256: str,
    registration: JsonObject,
    spec: NativePassbandSpec = EXP0012_SPEC,
    profile_preflight: JsonObject | None = None,
    profile_preflight_sha256: str | None = None,
) -> tuple[JsonObject, list[PlanBinding]]:
    _validate_configuration(configuration, registration)
    receipt_objects = legacy._receipt_objects(receipt)
    verified: set[str] = set()
    intervals = {
        legacy._string(interval.get("interval_id"), "interval id"): interval
        for interval in (
            legacy._object(value, "interval")
            for value in legacy._array(configuration.get("intervals"), "intervals")
        )
    }
    rows: list[JsonObject] = []
    bindings: list[PlanBinding] = []
    profile_rows: list[list[object]] = []
    profile_object_rows: list[list[object]] = []
    if spec is EXP0014_SPEC and (
        profile_preflight is None or profile_preflight_sha256 is None
    ):
        raise NativePassbandError("EXP-0014 plan requires its bound profile preflight")
    for station_value in legacy._array(configuration.get("stations"), "stations"):
        station = legacy._object(station_value, "station")
        station_id = legacy._string(station.get("station_id"), "station id")
        vertical = next(
            legacy._object(value, "vertical stream")
            for value in legacy._array(station.get("streams"), "streams")
            if legacy._object(value, "stream").get("role") == "vertical"
        )
        fdsn = legacy._string(vertical.get("fdsn"), "vertical FDSN")
        for object_value in legacy._array(vertical.get("objects"), "vertical objects"):
            configured_object = legacy._object(object_value, "vertical object")
            interval_id = legacy._string(
                configured_object.get("interval_id"), "object interval"
            )
            interval = intervals.get(interval_id)
            if interval is None:
                raise NativePassbandError("vertical object names an unknown interval")
            object_sha256 = legacy._sha256(
                configured_object.get("content_sha256"), "object SHA-256"
            )
            path = legacy._verified_object_path(
                object_root,
                receipt_objects,
                legacy._string(configured_object.get("key"), "object key"),
                object_sha256,
                verified,
            )
            data = record._read_bounded_bytes(
                path, f"{spec.experiment_id} waveform object"
            )
            profile_by_ordinal: dict[int, tuple[str, int]] = {}
            if spec is EXP0014_SPEC:
                object_profile_rows, profile_by_ordinal, object_profile_summary = (
                    _exp0014_profile_rows_for_object(
                        data,
                        station_id=station_id,
                        interval_id=interval_id,
                        fdsn=fdsn,
                        object_sha256=object_sha256,
                    )
                )
                profile_rows.extend(object_profile_rows)
                profile_object_rows.append(object_profile_summary)
            topology = record._build_record_topology(
                data,
                interval_id=interval_id,
                fdsn=fdsn,
                object_identity=object_sha256,
                selection_start_nanos=legacy._integer(
                    interval.get("start_unix_nanos"), "interval start"
                ),
                selection_end_nanos=legacy._integer(
                    interval.get("end_exclusive_unix_nanos"), "interval end"
                ),
            )
            segment_indices = {
                segment.segment_id: index
                for index, segment in enumerate(topology.segments)
            }
            for item in topology.records:
                row: JsonObject = {
                    "station_id": station_id,
                    "interval_id": interval_id,
                    "fdsn": fdsn,
                    "object_content_sha256": object_sha256,
                    "archive_record_ordinal": item.ordinal,
                    "record_sha256": item.record_sha256,
                    "record_start_unix_nanos": item.start_nanos,
                    "sample_count": item.sample_count,
                    "timing_precision_basis": item.timing_precision_basis,
                    "timing_quantum_nanos": item.timing_quantum_nanos,
                    "segment_index": segment_indices[item.segment_id],
                    "segment_sample_offset": item.segment_sample_offset,
                }
                if spec is EXP0014_SPEC:
                    profile = profile_by_ordinal.get(item.ordinal)
                    if profile is None:
                        raise NativePassbandError(
                            "EXP-0014 selected record has no qualified profile"
                        )
                    row["record_offset_bytes"] = profile[1]
                    row["profile_id"] = profile[0]
                rows.append(row)
            bindings.append(
                PlanBinding(
                    station_id=station_id,
                    interval_id=interval_id,
                    fdsn=fdsn,
                    object_sha256=object_sha256,
                    path=path,
                    topology=topology,
                )
            )
    rows.sort(
        key=lambda row: (
            str(row["station_id"]),
            str(row["interval_id"]),
            str(row["fdsn"]),
            int(row["archive_record_ordinal"]),
        )
    )
    record_rows_sha256 = _hash_rows(rows, spec)
    counts = _candidate_counts(rows, configuration)
    physical_unit_by_stream = (
        dict(sorted(spec.registered_units.items()))
        if spec in (EXP0013_SPEC, EXP0014_SPEC)
        else None
    )
    profile_rows_sha256: str | None = None
    if spec is EXP0014_SPEC:
        if profile_preflight is None:
            raise NativePassbandError("EXP-0014 profile preflight is unavailable")
        profile_rows.sort(
            key=lambda row: (
                str(row[0]),
                str(row[1]),
                str(row[2]),
                legacy._integer(row[4], "profile record ordinal"),
            )
        )
        profile_object_rows.sort(
            key=lambda row: (str(row[0]), str(row[1]), str(row[2]), str(row[3]))
        )
        profile_rows_sha256 = record._domain_hash(
            EXP0014_PROFILE_ROWS_HASH_DOMAIN, profile_rows
        )
        expected_object_rows = [
            [
                item["station_id"],
                item["interval_id"],
                item["fdsn"],
                item["object_sha256"],
                item["object_bytes"],
                item["records_inspected"],
                item["qualified_records"],
                item["profile_counts"],
                item["first_record_start_unix_nanos"],
                item["last_record_end_exclusive_unix_nanos"],
                item["profile_rows_sha256"],
                item["failures"],
            ]
            for item in (
                legacy._object(value, "profile object summary")
                for value in legacy._array(
                    profile_preflight.get("object_summaries"),
                    "profile object summaries",
                )
            )
        ]
        if (
            profile_rows_sha256 != profile_preflight.get("profile_rows_sha256")
            or profile_object_rows != expected_object_rows
        ):
            raise NativePassbandError(
                "EXP-0014 profile preflight disagrees with independent header planning"
            )
    receipt_sha256 = legacy._string(
        legacy._object(configuration.get("corpus"), "corpus").get(
            "acquisition_receipt_sha256"
        ),
        "receipt SHA-256",
    )
    summary_values: list[Any] = [
        spec.registration_sha256,
        configuration_sha256,
        receipt_sha256,
        record_rows_sha256,
        counts,
    ]
    if physical_unit_by_stream is not None:
        summary_values.append(physical_unit_by_stream)
    if spec is EXP0014_SPEC:
        summary_values.extend([profile_preflight_sha256, profile_rows_sha256])
    summary = record._domain_hash(spec.plan_summary_hash_domain, summary_values)
    plan: JsonObject = {
        "schema_version": spec.plan_schema,
        "planner_identity": spec.planner_identity,
        "evidence_class": EVIDENCE_CLASS,
        spec.registration_field: spec.registration_sha256,
        "configuration_sha256": configuration_sha256,
        "receipt_sha256": receipt_sha256,
        "record_rows": rows,
        "record_rows_sha256": record_rows_sha256,
        "candidate_valid_samples_by_stream": counts,
        "waveform_amplitudes_used": False,
        "coalesced_trace_identity_used": False,
        "interpolation_used": False,
        "fitted_shift_used": False,
        "timestamp_relabeling_used": False,
        "outcome_selected_exclusion_used": False,
        "deterministic_summary_sha256": summary,
    }
    if physical_unit_by_stream is not None:
        plan["physical_unit_by_stream"] = physical_unit_by_stream
    if spec is EXP0014_SPEC:
        plan["profile_preflight_sha256"] = profile_preflight_sha256
        plan["profile_rows_sha256"] = profile_rows_sha256
        plan["profile_classification_before_amplitudes"] = True
        plan["full_sample_decode_used"] = False
    return plan, bindings


def _encoded_json(value: JsonObject) -> bytes:
    return (json.dumps(value, indent=2, ensure_ascii=False) + "\n").encode("utf-8")


def _rust_ordered_domain_hash(domain: bytes, value: object) -> str:
    """Hash compact JSON in the declared Rust serde struct-field order."""
    encoded = json.dumps(
        value,
        ensure_ascii=False,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")
    return hashlib.sha256(domain + encoded).hexdigest()


def plan_run(
    args: argparse.Namespace, spec: NativePassbandSpec = EXP0012_SPEC
) -> JsonObject:
    """Build one exact value-free plan before the Rust exporter runs."""
    object_root = legacy._absolute_argument_path(args.object_root, "object root")
    receipt_path = legacy._absolute_argument_path(args.receipt, "receipt")
    configuration_path = legacy._absolute_argument_path(
        args.configuration, "configuration"
    )
    registration_path = legacy._absolute_argument_path(
        args.registration, f"{spec.experiment_id} registration"
    )
    output_path = legacy._absolute_argument_path(
        args.output, f"{spec.experiment_id} plan output"
    )
    legacy._require_private_path(object_root, "object root", existing=True)
    legacy._require_private_path(receipt_path, "receipt", existing=True)
    legacy._require_private_path(
        output_path, f"{spec.experiment_id} plan output", existing=False
    )
    if output_path.exists():
        raise NativePassbandError(
            f"{spec.experiment_id} plan output must be new and no-clobber"
        )
    if args.registration_sha256 != spec.registration_sha256:
        raise NativePassbandError(
            f"{spec.experiment_id} registration hash is not frozen"
        )
    _require_registered_corpus_hashes(args.receipt_sha256, args.configuration_sha256)
    receipt = legacy._read_bound_json(receipt_path, args.receipt_sha256, "receipt")
    configuration = legacy._read_bound_json(
        configuration_path, args.configuration_sha256, "configuration"
    )
    registration = legacy._read_bound_json(
        registration_path,
        args.registration_sha256,
        f"{spec.experiment_id} registration",
    )
    validate_registration(registration, spec)
    profile_preflight: JsonObject | None = None
    profile_preflight_path: Path | None = None
    profile_preflight_sha256: str | None = None
    if spec is EXP0014_SPEC:
        if not args.profile_preflight or not args.profile_preflight_sha256:
            raise NativePassbandError(
                "EXP-0014 plan requires a profile preflight and SHA-256"
            )
        profile_preflight_path = legacy._absolute_argument_path(
            args.profile_preflight, "EXP-0014 profile preflight"
        )
        legacy._require_private_path(
            profile_preflight_path, "EXP-0014 profile preflight", existing=True
        )
        profile_preflight_sha256 = legacy._sha256(
            args.profile_preflight_sha256, "profile preflight SHA-256"
        )
        if output_path.parent != profile_preflight_path.parent:
            raise NativePassbandError(
                "EXP-0014 preflight and plan must share one fresh parent"
            )
        if list(output_path.parent.iterdir()) != [profile_preflight_path]:
            raise NativePassbandError(
                "EXP-0014 plan parent must contain only its profile preflight"
            )
        profile_preflight = legacy._read_bound_json(
            profile_preflight_path,
            profile_preflight_sha256,
            "EXP-0014 profile preflight",
        )
        _validate_exp0014_profile_preflight(
            profile_preflight,
            preflight_sha256=profile_preflight_sha256,
            configuration_sha256=args.configuration_sha256,
            receipt_sha256=args.receipt_sha256,
        )
    plan, _ = _build_plan(
        object_root,
        receipt,
        configuration,
        args.configuration_sha256,
        registration,
        spec,
        profile_preflight,
        profile_preflight_sha256,
    )
    encoded = _encoded_json(plan)
    total_value_free_bytes = len(encoded) + (
        profile_preflight_path.stat().st_size
        if profile_preflight_path is not None
        else 0
    )
    if total_value_free_bytes > MAX_PLAN_BYTES:
        raise NativePassbandError(
            f"{spec.experiment_id} value-free preflight and plan exceed their bound"
        )
    legacy._atomic_write_new(output_path, encoded)
    return plan


def _obspy_id(fdsn: str) -> str:
    fields = fdsn.split(".")
    if len(fields) != 4:
        raise NativePassbandError("registered FDSN identity is malformed")
    if fields[2] == "--":
        fields[2] = ""
    return ".".join(fields)


def _sensitivity(
    inventory: Inventory,
    fdsn: str,
    at_nanos: int,
    spec: NativePassbandSpec = EXP0012_SPEC,
) -> tuple[float, float, str]:
    response = inventory.get_response(_obspy_id(fdsn), UTCDateTime(ns=at_nanos))
    return _response_sensitivity(response, fdsn, spec)


def _response_sensitivity(
    response: Response | None,
    fdsn: str,
    spec: NativePassbandSpec = EXP0012_SPEC,
) -> tuple[float, float, str]:
    """Validate sensitivity on one already-selected StationXML response."""
    if response is None:
        raise NativePassbandError(f"StationXML has no response for {fdsn}")
    sensitivity = response.instrument_sensitivity
    if sensitivity is None:
        raise NativePassbandError(f"StationXML has no sensitivity for {fdsn}")
    value = float(sensitivity.value)
    frequency = float(sensitivity.frequency)
    input_unit = str(sensitivity.input_units).upper()
    expected_unit = spec.registered_units.get(fdsn)
    if (
        not math.isfinite(value)
        or value <= 0
        or not math.isfinite(frequency)
        or frequency <= 0
        or expected_unit is None
        or input_unit != expected_unit
        or str(sensitivity.output_units).upper() != "COUNTS"
    ):
        raise NativePassbandError(f"StationXML sensitivity is unsupported for {fdsn}")
    return value, frequency, input_unit


def _sections() -> FloatArray:
    high = signal.butter(
        FILTER_ORDER, HIGH_PASS_HZ, btype="highpass", fs=SAMPLE_RATE_HZ, output="sos"
    )
    low = signal.butter(
        FILTER_ORDER, LOW_PASS_HZ, btype="lowpass", fs=SAMPLE_RATE_HZ, output="sos"
    )
    return np.asarray(np.concatenate((high, low), axis=0), dtype=np.float64)


def _decode_reference(
    binding: PlanBinding,
    inventory: Inventory,
    spec: NativePassbandSpec = EXP0012_SPEC,
) -> tuple[dict[tuple[str, int], ReferenceSample], tuple[str, ...]]:
    data = record._read_bounded_bytes(
        binding.path, f"{spec.experiment_id} waveform object"
    )
    grouped: dict[str, list[record.ReferenceRecord]] = defaultdict(list)
    for item in binding.topology.records:
        grouped[item.segment_id].append(item)
    result: dict[tuple[str, int], ReferenceSample] = {}
    observed_warnings: list[str] = []
    sections = _sections()
    segment_order = {
        segment.segment_id: index
        for index, segment in enumerate(binding.topology.segments)
    }
    for segment in binding.topology.segments:
        records = grouped[segment.segment_id]
        raw_arrays: list[FloatArray] = []
        sensitivities: list[tuple[float, float, str]] = []
        decoded: list[tuple[record.ReferenceRecord, FloatArray]] = []
        for item in records:
            raw = data[item.raw_offset : item.raw_offset + item.record_length]
            if record._sha256_bytes(raw) != item.record_sha256:
                raise NativePassbandError(
                    "full decode record hash changed after planning"
                )
            trace, start, count, warnings = record._decode_record_header(
                raw,
                binding.fdsn,
                item.timing_precision_basis,
                item.timing_quantum_nanos,
                headonly=False,
            )
            values = np.asarray(trace.data, dtype=np.float64)
            if (
                start != item.start_nanos
                or count != item.sample_count
                or values.size != count
            ):
                raise NativePassbandError(
                    "full decode topology disagrees with the value-free plan"
                )
            if not np.isfinite(values).all():
                raise NativePassbandError(
                    "independent raw decode contains non-finite values"
                )
            sensitivity = _sensitivity(inventory, binding.fdsn, item.start_nanos, spec)
            sensitivities.append(sensitivity)
            raw_arrays.append(values)
            decoded.append((item, values))
            observed_warnings.extend(warnings)
        if len(set(sensitivities)) != 1:
            raise NativePassbandError(
                "sensitivity changed inside one registered segment"
            )
        sensitivity_value, sensitivity_frequency, physical_unit = sensitivities[0]
        scalar = np.concatenate(raw_arrays) / sensitivity_value
        filtered = np.asarray(signal.sosfilt(sections, scalar), dtype=np.float64)
        if scalar.size != segment.sample_count or not np.isfinite(filtered).all():
            raise NativePassbandError("independent segment processing is incomplete")
        for item, values in decoded:
            for source_index in range(item.sample_count):
                segment_offset = item.segment_sample_offset + source_index
                key = (item.record_sha256, source_index)
                if key in result:
                    raise NativePassbandError(
                        "reference repeats a record/source-sample owner"
                    )
                result[key] = ReferenceSample(
                    raw_value=float(values[source_index]),
                    scalar_value=float(scalar[segment_offset]),
                    filtered_value=float(filtered[segment_offset]),
                    source_timestamp=item.start_nanos
                    + source_index * SAMPLE_PERIOD_NANOS,
                    archive_record_ordinal=item.ordinal,
                    timing_precision_basis=item.timing_precision_basis,
                    timing_quantum_nanos=item.timing_quantum_nanos,
                    segment_index=segment_order[item.segment_id],
                    segment_sample_offset=segment_offset,
                    valid=segment_offset >= WARMUP_SAMPLES,
                    sensitivity_value=sensitivity_value,
                    sensitivity_frequency_hz=sensitivity_frequency,
                    physical_unit=physical_unit,
                )
    return result, tuple(observed_warnings)


def _number_array(value: object, label: str) -> FloatArray:
    result = np.asarray(
        [legacy._number(item, label) for item in legacy._array(value, label)],
        dtype=np.float64,
    )
    if result.ndim != 1 or not np.isfinite(result).all():
        raise NativePassbandError(f"{label} must be one-dimensional and finite")
    return result


def _component_quality_reason_tag(value: object) -> str:
    reason = legacy._object(value, "component quality reason")
    tag = legacy._string(reason.get("reason"), "component quality reason tag")
    fields = _COMPONENT_QUALITY_REASON_FIELDS.get(tag)
    if fields is None:
        raise NativePassbandError("component quality reason tag is unsupported")
    legacy._require_exact_fields(
        reason, {"reason", *fields}, "component quality reason"
    )
    for field, field_type in fields.items():
        field_value = reason.get(field)
        label = f"component quality reason {field}"
        if field_type == "string":
            legacy._string(field_value, label)
        elif field_type == "integer":
            if legacy._integer(field_value, label) < 0:
                raise NativePassbandError(f"{label} must be nonnegative")
        elif field_type == "number":
            legacy._number(field_value, label)
        elif field_type == "physical_unit":
            if legacy._string(field_value, label) not in _PHYSICAL_UNIT_TAGS:
                raise NativePassbandError(f"{label} is unsupported")
        elif field_type == "reason_object":
            detail = legacy._object(field_value, label)
            legacy._string(detail.get("reason"), f"{label} tag")
        else:
            raise AssertionError(f"unsupported quality-reason field type: {field_type}")
    return tag


def _expand_owner_runs(frame: JsonObject, sample_count: int) -> list[JsonObject]:
    owners: list[JsonObject] = []
    allowed_bases = {
        "mini_seed2_fixed_header",
        "mini_seed2_blockette1001",
        "mini_seed3_nanosecond",
    }
    for value in legacy._array(frame.get("owner_runs"), "owner runs"):
        run = legacy._object(value, "owner run")
        legacy._require_exact_fields(
            run,
            {
                "frame_first_index",
                "count",
                "record_sha256",
                "archive_record_ordinal",
                "source_first_sample_index",
                "source_first_timestamp_utc",
                "component_grid_first_timestamp_utc",
                "signed_component_grid_residual_nanos",
                "timing_precision_basis",
                "timing_quantum_nanos",
            },
            "owner run",
        )
        first = legacy._integer(run.get("frame_first_index"), "owner first index")
        count = legacy._integer(run.get("count"), "owner count")
        if first != len(owners) or count <= 0 or first + count > sample_count:
            raise NativePassbandError("owner runs do not exactly cover the frame")
        record_sha256 = legacy._sha256(run.get("record_sha256"), "owner record SHA-256")
        ordinal = legacy._integer(run.get("archive_record_ordinal"), "owner ordinal")
        source_first = legacy._integer(
            run.get("source_first_sample_index"), "owner source first index"
        )
        source_time = legacy._utc_nanos(
            run.get("source_first_timestamp_utc"), "owner source first timestamp"
        )
        component_time = legacy._utc_nanos(
            run.get("component_grid_first_timestamp_utc"),
            "owner component first timestamp",
        )
        residual = legacy._integer(
            run.get("signed_component_grid_residual_nanos"), "owner grid residual"
        )
        basis = legacy._string(run.get("timing_precision_basis"), "timing basis")
        quantum = legacy._integer(run.get("timing_quantum_nanos"), "timing quantum")
        if (
            basis not in allowed_bases
            or quantum <= 0
            or source_time - component_time != residual
        ):
            raise NativePassbandError("owner run timing basis is inconsistent")
        for offset in range(count):
            owners.append(
                {
                    "record_sha256": record_sha256,
                    "archive_record_ordinal": ordinal,
                    "source_sample_index": source_first + offset,
                    "source_timestamp_utc": source_time + offset * SAMPLE_PERIOD_NANOS,
                    "component_grid_timestamp_utc": component_time
                    + offset * SAMPLE_PERIOD_NANOS,
                    "signed_component_grid_residual_nanos": residual,
                    "timing_precision_basis": basis,
                    "timing_quantum_nanos": quantum,
                }
            )
    if len(owners) != sample_count:
        raise NativePassbandError("owner runs omit one or more frame samples")
    return owners


def _expand_exp0014_owner_runs(
    frame: JsonObject,
    sample_count: int,
    spec: NativePassbandSpec = EXP0014_SPEC,
) -> list[JsonObject]:
    """Expand the exact qualified owner provenance without accepting legacy rows."""
    owners: list[JsonObject] = []
    allowed_bases = {
        "mini_seed2_fixed_header",
        "mini_seed2_blockette1001",
        "mini_seed3_nanosecond",
    }
    expected_fields = {
        "frame_first_index",
        "count",
        "record_sha256",
        "archive_record_ordinal",
        "source_first_sample_index",
        "source_first_timestamp_utc",
        "component_grid_first_timestamp_utc",
        "signed_component_grid_residual_nanos",
        "timing_precision_basis",
        "timing_quantum_nanos",
        "record_offset_bytes",
        "profile_id",
        "segment_index",
        "segment_first_sample_offset",
        "metadata_epoch_sha256",
    }
    if spec is EXP0017_SPEC:
        expected_fields.add("object_content_sha256")
    allowed_profiles = (
        EXP0017_PROFILE_IDS
        if spec is EXP0017_SPEC
        else {EXP0014_STEIM2_PROFILE, EXP0014_INT16_PROFILE}
    )
    for value in legacy._array(
        frame.get("owner_runs"), f"{spec.experiment_id} owner runs"
    ):
        run = legacy._object(value, f"{spec.experiment_id} owner run")
        legacy._require_exact_fields(
            run, expected_fields, f"{spec.experiment_id} owner run"
        )
        first = legacy._integer(run.get("frame_first_index"), "owner first index")
        count = legacy._integer(run.get("count"), "owner count")
        if first != len(owners) or count <= 0 or first + count > sample_count:
            raise NativePassbandError(
                "EXP-0014 owner runs do not exactly cover the frame"
            )
        record_sha256 = legacy._sha256(run.get("record_sha256"), "owner record SHA-256")
        ordinal = legacy._integer(run.get("archive_record_ordinal"), "owner ordinal")
        source_first = legacy._integer(
            run.get("source_first_sample_index"), "owner source first index"
        )
        source_time = legacy._utc_nanos(
            run.get("source_first_timestamp_utc"), "owner source first timestamp"
        )
        component_time = legacy._utc_nanos(
            run.get("component_grid_first_timestamp_utc"),
            "owner component first timestamp",
        )
        residual = legacy._integer(
            run.get("signed_component_grid_residual_nanos"), "owner grid residual"
        )
        basis = legacy._string(run.get("timing_precision_basis"), "timing basis")
        quantum = legacy._integer(run.get("timing_quantum_nanos"), "timing quantum")
        record_offset = legacy._integer(
            run.get("record_offset_bytes"), "owner record offset"
        )
        profile_id = legacy._string(run.get("profile_id"), "owner profile id")
        segment_index = legacy._integer(run.get("segment_index"), "owner segment index")
        segment_first = legacy._integer(
            run.get("segment_first_sample_offset"), "owner segment first offset"
        )
        metadata_epoch_sha256 = legacy._sha256(
            run.get("metadata_epoch_sha256"), "owner metadata epoch SHA-256"
        )
        object_content_sha256 = (
            legacy._sha256(
                run.get("object_content_sha256"), "owner object content SHA-256"
            )
            if spec is EXP0017_SPEC
            else None
        )
        if (
            ordinal < 0
            or source_first < 0
            or record_offset < 0
            or segment_index < 0
            or segment_first < 0
            or basis not in allowed_bases
            or quantum <= 0
            or source_time - component_time != residual
            or profile_id not in allowed_profiles
        ):
            raise NativePassbandError("EXP-0014 owner provenance is inconsistent")
        for offset in range(count):
            owner: JsonObject = {
                "record_sha256": record_sha256,
                "archive_record_ordinal": ordinal,
                "source_sample_index": source_first + offset,
                "source_timestamp_utc": source_time + offset * SAMPLE_PERIOD_NANOS,
                "component_grid_timestamp_utc": component_time
                + offset * SAMPLE_PERIOD_NANOS,
                "signed_component_grid_residual_nanos": residual,
                "timing_precision_basis": basis,
                "timing_quantum_nanos": quantum,
                "record_offset_bytes": record_offset,
                "profile_id": profile_id,
                "segment_index": segment_index,
                "segment_sample_offset": segment_first + offset,
                "metadata_epoch_sha256": metadata_epoch_sha256,
            }
            if object_content_sha256 is not None:
                owner["object_content_sha256"] = object_content_sha256
            owners.append(owner)
    if len(owners) != sample_count:
        raise NativePassbandError("EXP-0014 owner runs omit one or more frame samples")
    return owners


def _expand_comparison_ranges(frame: JsonObject, sample_count: int) -> list[int]:
    indices: list[int] = []
    for value in legacy._array(frame.get("comparison_ranges"), "comparison ranges"):
        item = legacy._object(value, "comparison range")
        legacy._require_exact_fields(item, {"first_index", "count"}, "comparison range")
        first = legacy._integer(item.get("first_index"), "comparison first index")
        count = legacy._integer(item.get("count"), "comparison count")
        if count <= 0 or first < 0 or first + count > sample_count:
            raise NativePassbandError("comparison range lies outside its frame")
        if indices and first <= indices[-1]:
            raise NativePassbandError("comparison ranges repeat or are unsorted")
        indices.extend(range(first, first + count))
    return indices


def _validate_basis(value: object, expected_sensitivity: tuple[float, float]) -> float:
    basis = legacy._object(value, "passband basis")
    legacy._require_exact_fields(
        basis,
        {
            "config",
            "design",
            "input_basis",
            "response_removed",
            "causal",
            "lookahead_samples",
            "constant_group_delay_samples",
        },
        "passband basis",
    )
    config = legacy._object(basis.get("config"), "passband config")
    design = legacy._object(basis.get("design"), "passband design")
    input_basis = legacy._object(basis.get("input_basis"), "sensitivity basis")
    if (
        config.get("high_pass_hz") != HIGH_PASS_HZ
        or config.get("low_pass_hz") != LOW_PASS_HZ
        or config.get("warmup_duration_nanos") != 1_500_000_000
        or design.get("sample_rate_hz") != SAMPLE_RATE_HZ
        or basis.get("response_removed") is not False
        or basis.get("causal") is not True
        or basis.get("lookahead_samples") != 0
        or basis.get("constant_group_delay_samples") is not None
        or input_basis.get("response_removed") is not False
        or input_basis.get("sensitivity_counts_per_unit") != expected_sensitivity[0]
        or input_basis.get("sensitivity_frequency_hz") != expected_sensitivity[1]
    ):
        raise NativePassbandError("production passband basis changed")
    observed = np.asarray(
        [
            [
                legacy._number(section.get(name), f"{label} {name}")
                for name in ("b0", "b1", "b2", "a0", "a1", "a2")
            ]
            for label, section in (
                ("high-pass", legacy._object(design.get("high_pass"), "high-pass")),
                ("low-pass", legacy._object(design.get("low_pass"), "low-pass")),
            )
        ],
        dtype=np.float64,
    )
    error = float(np.max(np.abs(observed - _sections())))
    if error > COEFFICIENT_ABSOLUTE_TOLERANCE:
        raise NativePassbandError("production/SciPy filter coefficients disagree")
    return error


def _metric(production: FloatArray, reference_values: FloatArray) -> JsonObject:
    if production.shape != reference_values.shape or production.size == 0:
        raise NativePassbandError("natural comparison arrays are empty or misaligned")
    reference_rms = float(np.sqrt(np.mean(reference_values * reference_values)))
    production_rms = float(np.sqrt(np.mean(production * production)))
    reference_peak = float(np.max(np.abs(reference_values)))
    production_peak = float(np.max(np.abs(production)))
    failures: list[str] = []
    if production.size < SAMPLE_FLOOR:
        failures.append("candidate_sample_floor")
    if reference_rms <= REFERENCE_RMS_FLOOR:
        return {
            "compared_samples": int(production.size),
            "reference_rms": reference_rms,
            "production_rms": production_rms,
            "normalized_rmse": None,
            "rms_ratio": None,
            "reference_absolute_peak": reference_peak,
            "production_absolute_peak": production_peak,
            "absolute_peak_ratio": None,
            "zero_lag_pearson": None,
            "normalized_cross_correlation_by_lag": {},
            "best_lag": None,
            "failures": [*failures, "reference_rms_floor"],
            "verdict": "insufficient_evidence",
        }
    normalized_rmse = float(
        np.sqrt(np.mean((production - reference_values) ** 2)) / reference_rms
    )
    rms_ratio = production_rms / reference_rms
    peak_ratio = production_peak / reference_peak if reference_peak > 0 else math.inf
    centered_production = production - float(np.mean(production))
    centered_reference = reference_values - float(np.mean(reference_values))

    def correlation(left: FloatArray, right: FloatArray) -> float | None:
        denominator = float(np.linalg.norm(left) * np.linalg.norm(right))
        return None if denominator <= 0 else float(np.dot(left, right) / denominator)

    correlations: dict[str, float] = {}
    for lag in range(-2, 3):
        if lag < 0:
            left, right = centered_production[-lag:], centered_reference[:lag]
        elif lag > 0:
            left, right = centered_production[:-lag], centered_reference[lag:]
        else:
            left, right = centered_production, centered_reference
        observed = correlation(left, right)
        if observed is None:
            failures.append("correlation_variance_floor")
            break
        correlations[str(lag)] = observed
    zero_lag = correlations.get("0")
    best_lag = (
        max(range(-2, 3), key=lambda lag: (correlations[str(lag)], -abs(lag), -lag))
        if len(correlations) == 5
        else None
    )
    if normalized_rmse > NRMSE_MAXIMUM:
        failures.append("normalized_rmse")
    if not RATIO_MINIMUM <= rms_ratio <= RATIO_MAXIMUM:
        failures.append("rms_ratio")
    if not RATIO_MINIMUM <= peak_ratio <= RATIO_MAXIMUM:
        failures.append("absolute_peak_ratio")
    if zero_lag is None or zero_lag < PEARSON_MINIMUM:
        failures.append("zero_lag_pearson")
    if best_lag != 0:
        failures.append("best_lag")
    verdict = (
        "insufficient_evidence"
        if "candidate_sample_floor" in failures
        or "correlation_variance_floor" in failures
        else "fail"
        if failures
        else "pass"
    )
    return {
        "compared_samples": int(production.size),
        "reference_rms": reference_rms,
        "production_rms": production_rms,
        "normalized_rmse": normalized_rmse,
        "rms_ratio": rms_ratio,
        "reference_absolute_peak": reference_peak,
        "production_absolute_peak": production_peak,
        "absolute_peak_ratio": peak_ratio,
        "zero_lag_pearson": zero_lag,
        "normalized_cross_correlation_by_lag": correlations,
        "best_lag": best_lag,
        "failures": failures,
        "verdict": verdict,
    }


def _adr0077_relative_path(root: Path, value: object, label: str) -> Path:
    text = legacy._string(value, label)
    relative = Path(text)
    if (
        relative.is_absolute()
        or relative.as_posix() != text
        or not relative.parts
        or any(part in {"", ".", ".."} for part in relative.parts)
    ):
        raise NativePassbandError(f"{label} is not a canonical relative path")
    resolved = (root / relative).resolve()
    if not resolved.is_relative_to(root) or not resolved.is_file():
        raise NativePassbandError(f"{label} escapes or is not a regular file")
    return resolved


def _adr0077_bundle(
    fixture_root: Path,
) -> tuple[str, JsonObject, dict[str, tuple[Path, bytes, JsonObject]]]:
    root = fixture_root.resolve()
    if not root.is_dir():
        raise NativePassbandError("ADR-0077 fixture root is not a directory")
    manifest_path = root / "manifest.json"
    if (
        not manifest_path.is_file()
        or not manifest_path.resolve().is_relative_to(root)
        or manifest_path.stat().st_size > ADR0077_MAX_BUNDLE_BYTES
    ):
        raise NativePassbandError("ADR-0077 fixture manifest is missing")
    manifest_bytes = manifest_path.read_bytes()
    manifest_sha256 = legacy._sha256_bytes(manifest_bytes)
    manifest = legacy._read_bound_json(
        manifest_path, manifest_sha256, "ADR-0077 fixture manifest"
    )
    legacy._require_exact_fields(
        manifest,
        {
            "schema_version",
            "generator_identity",
            "evidence_class",
            "object_root",
            "configuration_file",
            "receipt_file",
            "plan_file",
            "production_file",
            "admitted_samples_file",
            "file_count",
            "files",
            "required_profiles",
            "claim_limits",
        },
        "ADR-0077 fixture manifest",
    )
    if (
        manifest.get("schema_version") != ADR0077_PUBLIC_MANIFEST_SCHEMA
        or manifest.get("generator_identity") != ADR0077_GENERATOR_IDENTITY
        or manifest.get("evidence_class")
        != "registered_project_authored_synthetic_fault_injection"
        or manifest.get("object_root") != "inputs"
        or legacy._array(manifest.get("required_profiles"), "required profiles")
        != ["v2_steim2_big", "v2_int16_big"]
    ):
        raise NativePassbandError("ADR-0077 fixture identity or profile set changed")
    claims = legacy._object(manifest.get("claim_limits"), "fixture claim limits")
    legacy._require_exact_fields(
        claims,
        {
            "provider_data",
            "private_data",
            "natural_waveform_suitability",
            "universal_miniseed_equivalence",
            "response_removal",
            "detector_or_picker_selection",
            "captured_or_modeled_latency",
            "warning_capability",
            "operational_qualification",
        },
        "fixture claim limits",
    )
    if not claims or any(value is not False for value in claims.values()):
        raise NativePassbandError("ADR-0077 fixture enables a prohibited claim")

    files: dict[str, tuple[Path, bytes, JsonObject]] = {}
    casefolded_paths: set[str] = set()
    total_bytes = len(manifest_bytes)
    previous = ""
    for value in legacy._array(manifest.get("files"), "fixture files"):
        item = legacy._object(value, "fixture file")
        legacy._require_exact_fields(
            item, {"relative_path", "kind", "bytes", "sha256"}, "fixture file"
        )
        relative = legacy._string(item.get("relative_path"), "fixture file path")
        if (
            relative <= previous
            or relative == "manifest.json"
            or relative.casefold() in casefolded_paths
        ):
            raise NativePassbandError("ADR-0077 fixture files are not strictly ordered")
        previous = relative
        casefolded_paths.add(relative.casefold())
        if relative in files:
            raise NativePassbandError("ADR-0077 fixture repeats a file")
        if ADR0077_EXPECTED_FILE_KINDS.get(relative) != item.get("kind"):
            raise NativePassbandError("ADR-0077 fixture path or kind changed")
        path = _adr0077_relative_path(root, relative, "fixture file path")
        expected_bytes = legacy._integer(item.get("bytes"), "fixture file bytes")
        expected_sha256 = legacy._sha256(item.get("sha256"), "fixture file SHA-256")
        if expected_bytes <= 0 or path.stat().st_size != expected_bytes:
            raise NativePassbandError("ADR-0077 fixture file length changed")
        encoded = legacy._read_bound_file(
            path, expected_sha256, "ADR-0077 fixture file"
        )
        total_bytes += len(encoded)
        if total_bytes > ADR0077_MAX_BUNDLE_BYTES:
            raise NativePassbandError("ADR-0077 fixture exceeds its byte budget")
        files[relative] = (path, encoded, item)
    if manifest.get("file_count") != len(files) or set(files) != set(
        ADR0077_EXPECTED_FILE_KINDS
    ):
        raise NativePassbandError("ADR-0077 fixture file count changed")
    actual = sorted(
        path.relative_to(root).as_posix()
        for path in root.rglob("*")
        if path.is_file() and path.name != "manifest.json"
    )
    if actual != list(files):
        raise NativePassbandError("ADR-0077 fixture contains an unbound file")
    for field in (
        "configuration_file",
        "receipt_file",
        "plan_file",
        "production_file",
        "admitted_samples_file",
    ):
        if legacy._string(manifest.get(field), field) not in files:
            raise NativePassbandError(f"ADR-0077 manifest {field} is unbound")
    return manifest_sha256, manifest, files


def _adr0077_json(
    files: dict[str, tuple[Path, bytes, JsonObject]], relative: str, label: str
) -> JsonObject:
    path, _, item = files[relative]
    return legacy._read_bound_json(
        path, legacy._sha256(item.get("sha256"), f"{label} hash"), label
    )


def _adr0077_admitted_summary(core: JsonObject) -> str:
    encoded = json.dumps(
        core, separators=(",", ":"), ensure_ascii=False, allow_nan=False
    ).encode()
    return hashlib.sha256(ADR0077_ADMITTED_HASH_DOMAIN + encoded).hexdigest()


def _adr0077_validate_admitted(
    admitted: JsonObject,
    files: dict[str, tuple[Path, bytes, JsonObject]],
) -> tuple[dict[str, JsonObject], dict[str, JsonObject], JsonObject]:
    legacy._require_exact_fields(
        admitted,
        {
            "schema_version",
            "generator_identity",
            "decoder_identity",
            "native_sample_rate_hz",
            "qualified_profiles",
            "stationxml",
            "records",
            "provider_data",
            "private_data",
            "deterministic_summary_sha256",
        },
        "ADR-0077 admitted artifact",
    )
    if (
        admitted.get("schema_version") != ADR0077_ADMITTED_SCHEMA
        or admitted.get("generator_identity") != ADR0077_GENERATOR_IDENTITY
        or admitted.get("decoder_identity") != "eew-ingest/strict-miniseed-admission/1"
        or admitted.get("native_sample_rate_hz") != 100
        or admitted.get("provider_data") is not False
        or admitted.get("private_data") is not False
    ):
        raise NativePassbandError("ADR-0077 admitted artifact identity changed")
    core = {
        key: value
        for key, value in admitted.items()
        if key != "deterministic_summary_sha256"
    }
    if admitted.get("deterministic_summary_sha256") != _adr0077_admitted_summary(core):
        raise NativePassbandError("ADR-0077 admitted artifact summary changed")

    profiles: dict[str, JsonObject] = {}
    for value in legacy._array(admitted.get("qualified_profiles"), "profiles"):
        profile = legacy._object(value, "profile")
        legacy._require_exact_fields(
            profile,
            {
                "profile_id",
                "format_version",
                "encoding",
                "byte_order",
                "record_length_bytes",
                "record_count",
                "maximum_samples_in_one_record",
                "multi_frame_record_present",
                "official_libmseed_public_case",
                "secondary_decoder_required",
            },
            "profile",
        )
        profile_id = legacy._string(profile.get("profile_id"), "profile id")
        if profile_id in profiles:
            raise NativePassbandError("ADR-0077 profile identity is duplicated")
        profiles[profile_id] = profile
    if set(profiles) != {"v2_steim2_big", "v2_int16_big"}:
        raise NativePassbandError("ADR-0077 qualified profile set changed")
    if (
        profiles["v2_steim2_big"].get("format_version") != "v2"
        or profiles["v2_steim2_big"].get("encoding") != "steim2"
        or profiles["v2_steim2_big"].get("byte_order") != "big"
        or profiles["v2_steim2_big"].get("record_length_bytes") != 512
        or profiles["v2_steim2_big"].get("multi_frame_record_present") is not True
        or profiles["v2_steim2_big"].get("official_libmseed_public_case")
        != "v2-steim2-big-multiframe"
        or profiles["v2_steim2_big"].get("secondary_decoder_required") != "ObsPy 1.5.0"
        or profiles["v2_int16_big"].get("format_version") != "v2"
        or profiles["v2_int16_big"].get("encoding") != "int16"
        or profiles["v2_int16_big"].get("byte_order") != "big"
        or profiles["v2_int16_big"].get("record_length_bytes") != 512
        or profiles["v2_int16_big"].get("official_libmseed_public_case")
        != "v2-int16-big"
        or profiles["v2_int16_big"].get("secondary_decoder_required") != "ObsPy 1.5.0"
        or obspy.__version__ != "1.5.0"
    ):
        raise NativePassbandError("ADR-0077 profile contract changed")

    stationxml: dict[str, JsonObject] = {}
    for value in legacy._array(admitted.get("stationxml"), "StationXML bindings"):
        binding = legacy._object(value, "StationXML binding")
        legacy._require_exact_fields(
            binding,
            {
                "station_id",
                "fdsn",
                "relative_path",
                "sha256",
                "expected_input_unit",
                "expected_output_unit",
                "expected_sensitivity_value",
                "expected_sensitivity_frequency_hz",
            },
            "StationXML binding",
        )
        fdsn = legacy._string(binding.get("fdsn"), "StationXML FDSN")
        if fdsn in stationxml or ADR0077_PUBLIC_UNITS.get(fdsn) != binding.get(
            "expected_input_unit"
        ):
            raise NativePassbandError("ADR-0077 StationXML unit binding changed")
        relative = legacy._string(
            binding.get("relative_path"), "StationXML relative path"
        )
        if relative not in files or legacy._sha256(
            binding.get("sha256"), "StationXML SHA-256"
        ) != legacy._sha256(files[relative][2].get("sha256"), "manifest SHA-256"):
            raise NativePassbandError("ADR-0077 StationXML file binding changed")
        if (
            binding.get("expected_output_unit") != "COUNTS"
            or binding.get("expected_sensitivity_value") != 2000.0
            or binding.get("expected_sensitivity_frequency_hz") != 10.0
        ):
            raise NativePassbandError("ADR-0077 StationXML sensitivity binding changed")
        stationxml[fdsn] = binding
    if set(stationxml) != set(ADR0077_PUBLIC_UNITS):
        raise NativePassbandError("ADR-0077 StationXML stream set changed")

    records: dict[str, JsonObject] = {}
    counts: Counter[str] = Counter()
    maxima: dict[str, int] = defaultdict(int)
    multi_frame: dict[str, bool] = defaultdict(bool)
    object_slices: dict[str, list[tuple[int, int, int]]] = defaultdict(list)
    previous_record_order: tuple[str, str, str, int] | None = None
    for value in legacy._array(admitted.get("records"), "admitted records"):
        record_value = legacy._object(value, "admitted record")
        legacy._require_exact_fields(
            record_value,
            {
                "station_id",
                "interval_id",
                "fdsn",
                "object_relative_path",
                "object_sha256",
                "archive_record_ordinal",
                "record_offset_bytes",
                "record_bytes",
                "record_sha256",
                "profile_id",
                "format_version",
                "encoding",
                "byte_order",
                "start_time_unix_nanos",
                "expected_next_sample_time_unix_nanos",
                "effective_sample_rate_hz",
                "timing_precision_basis",
                "timing_quantum_nanos",
                "samples",
            },
            "admitted record",
        )
        record_sha256 = legacy._sha256(
            record_value.get("record_sha256"), "admitted record SHA-256"
        )
        if record_sha256 in records:
            raise NativePassbandError("ADR-0077 record identity is duplicated")
        relative = legacy._string(
            record_value.get("object_relative_path"), "record object path"
        )
        if relative not in files or legacy._sha256(
            record_value.get("object_sha256"), "record object SHA-256"
        ) != legacy._sha256(files[relative][2].get("sha256"), "manifest object hash"):
            raise NativePassbandError("ADR-0077 record object binding changed")
        offset = legacy._integer(
            record_value.get("record_offset_bytes"), "record offset"
        )
        record_bytes_count = legacy._integer(
            record_value.get("record_bytes"), "record byte count"
        )
        ordinal = legacy._integer(
            record_value.get("archive_record_ordinal"), "record ordinal"
        )
        profile_id = legacy._string(record_value.get("profile_id"), "record profile")
        expected_owner = ADR0077_VERTICAL_OBJECTS.get(relative)
        if (
            expected_owner is None
            or (
                legacy._string(record_value.get("station_id"), "record station"),
                legacy._string(record_value.get("interval_id"), "record interval"),
                legacy._string(record_value.get("fdsn"), "record FDSN"),
                profile_id,
            )
            != expected_owner
        ):
            raise NativePassbandError("ADR-0077 record ownership changed")
        record_order = (expected_owner[2], expected_owner[1], relative, ordinal)
        if previous_record_order is not None and record_order <= previous_record_order:
            raise NativePassbandError("ADR-0077 record order changed")
        previous_record_order = record_order
        object_bytes = files[relative][1]
        if (
            offset < 0
            or record_bytes_count <= 0
            or offset + record_bytes_count > len(object_bytes)
        ):
            raise NativePassbandError("ADR-0077 record slice is out of bounds")
        record_bytes = object_bytes[offset : offset + record_bytes_count]
        if legacy._sha256_bytes(record_bytes) != record_sha256:
            raise NativePassbandError("ADR-0077 record bytes changed")
        object_slices[relative].append((ordinal, offset, record_bytes_count))
        samples = legacy._array(record_value.get("samples"), "record samples")
        integers = np.asarray(
            [legacy._integer(sample, "record sample") for sample in samples],
            dtype=np.int64,
        )
        if (
            integers.size == 0
            or np.any(integers < -(2**31))
            or np.any(integers > 2**31 - 1)
        ):
            raise NativePassbandError("ADR-0077 record samples are outside int32")
        try:
            with warnings.catch_warnings(record=True) as decoder_warnings:
                warnings.simplefilter("always")
                decoded = obspy.read(BytesIO(record_bytes), format="MSEED")
        except Exception as error:
            raise NativePassbandError("ObsPy refused an ADR-0077 record") from error
        if decoder_warnings:
            raise NativePassbandError("ObsPy warned while decoding an ADR-0077 record")
        if len(decoded) != 1:
            raise NativePassbandError("ObsPy did not return one ADR-0077 record trace")
        trace = decoded[0]
        if not np.array_equal(np.asarray(trace.data, dtype=np.int64), integers):
            raise NativePassbandError("ObsPy and production admitted samples disagree")
        fdsn = legacy._string(record_value.get("fdsn"), "record FDSN")
        if trace.id not in {fdsn, _obspy_id(fdsn)}:
            raise NativePassbandError("ObsPy and production record identities disagree")
        start = legacy._integer(
            record_value.get("start_time_unix_nanos"), "record start"
        )
        end = legacy._integer(
            record_value.get("expected_next_sample_time_unix_nanos"), "record end"
        )
        if (
            trace.stats.starttime.ns != start
            or record_value.get("effective_sample_rate_hz") != 100.0
            or end != start + len(samples) * SAMPLE_PERIOD_NANOS
        ):
            raise NativePassbandError("ObsPy and production record timing disagree")
        if profile_id not in profiles:
            raise NativePassbandError("ADR-0077 record uses an unqualified profile")
        if record_bytes_count != profiles[profile_id].get("record_length_bytes"):
            raise NativePassbandError("ADR-0077 record framing disagrees with profile")
        expected_profile = (
            ("v2", "steim2", "big", "mini_seed2_blockette1001", 1_000)
            if profile_id == "v2_steim2_big"
            else ("v2", "int16", "big", "mini_seed2_blockette1001", 1_000)
        )
        if (
            record_value.get("format_version"),
            record_value.get("encoding"),
            record_value.get("byte_order"),
            record_value.get("timing_precision_basis"),
            record_value.get("timing_quantum_nanos"),
        ) != expected_profile:
            raise NativePassbandError("ADR-0077 record profile fields disagree")
        counts[profile_id] += 1
        maxima[profile_id] = max(maxima[profile_id], len(samples))
        multi_frame[profile_id] |= profile_id == "v2_steim2_big" and len(samples) >= 150
        record_value["_samples_array"] = integers
        records[record_sha256] = record_value
    if set(object_slices) != set(ADR0077_VERTICAL_OBJECTS):
        raise NativePassbandError("ADR-0077 vertical object coverage changed")
    for relative, slices in object_slices.items():
        next_offset = 0
        for expected_ordinal, (ordinal, offset, byte_count) in enumerate(slices):
            if ordinal != expected_ordinal or offset != next_offset:
                raise NativePassbandError("ADR-0077 record slices are not contiguous")
            next_offset += byte_count
        if next_offset != len(files[relative][1]):
            raise NativePassbandError(
                "ADR-0077 record slices do not cover their object"
            )
    for profile_id, profile in profiles.items():
        if (
            profile.get("record_count") != counts[profile_id]
            or profile.get("maximum_samples_in_one_record") != maxima[profile_id]
            or profile.get("multi_frame_record_present") is not multi_frame[profile_id]
        ):
            raise NativePassbandError("ADR-0077 profile summary disagrees with records")
    return records, stationxml, {"profiles": profiles}


def _adr0077_validate_production(
    production: JsonObject,
    plan: JsonObject,
    configuration: JsonObject,
    receipt: JsonObject,
    files: dict[str, tuple[Path, bytes, JsonObject]],
    manifest: JsonObject,
    records: dict[str, JsonObject],
    stationxml: dict[str, JsonObject],
) -> JsonObject:
    legacy._require_exact_fields(
        production,
        {
            "schema_version",
            "exporter_identity",
            "evidence_class",
            "qualification",
            "exp0013_registration_sha256",
            "configuration_sha256",
            "plan_sha256",
            "plan_record_rows_sha256",
            "corpus",
            "native_sample_rate_hz",
            "high_pass_hz",
            "low_pass_hz",
            "order_per_section",
            "warmup_samples",
            "lookahead_samples",
            "response_removed",
            "resampled",
            "orientation_applied",
            "streams",
            "claim_limits",
            "deterministic_summary_sha256",
        },
        "ADR-0077 Rust production artifact",
    )
    configuration_name = legacy._string(
        manifest.get("configuration_file"), "configuration file"
    )
    receipt_name = legacy._string(manifest.get("receipt_file"), "receipt file")
    plan_name = legacy._string(manifest.get("plan_file"), "plan file")
    if (
        production.get("schema_version") != EXP0013_PRODUCTION_SCHEMA
        or production.get("exporter_identity") != EXP0013_PRODUCTION_IDENTITY
        or production.get("evidence_class") != EVIDENCE_CLASS
        or production.get("exp0013_registration_sha256") != EXP0013_REGISTRATION_SHA256
        or production.get("configuration_sha256")
        != legacy._sha256(
            files[configuration_name][2].get("sha256"), "configuration hash"
        )
        or production.get("plan_sha256")
        != legacy._sha256(files[plan_name][2].get("sha256"), "plan hash")
        or production.get("plan_record_rows_sha256") != plan.get("record_rows_sha256")
        or production.get("native_sample_rate_hz") != 100
        or production.get("high_pass_hz") != HIGH_PASS_HZ
        or production.get("low_pass_hz") != LOW_PASS_HZ
        or production.get("order_per_section") != FILTER_ORDER
        or production.get("warmup_samples") != WARMUP_SAMPLES
        or production.get("lookahead_samples") != 0
        or production.get("response_removed") is not False
        or production.get("resampled") is not False
        or production.get("orientation_applied") is not False
    ):
        raise NativePassbandError("ADR-0077 production representation changed")
    claims = legacy._object(production.get("claim_limits"), "production claims")
    if claims.get("derived_scalar_and_passband_values_retained") is not True or any(
        value is not False
        for key, value in claims.items()
        if key != "derived_scalar_and_passband_values_retained"
    ):
        raise NativePassbandError("ADR-0077 production claim boundary expanded")
    corpus = legacy._object(production.get("corpus"), "production corpus")
    config_corpus = legacy._object(configuration.get("corpus"), "configuration corpus")
    if (
        corpus.get("acquisition_receipt_sha256")
        != legacy._sha256(files[receipt_name][2].get("sha256"), "receipt hash")
        or corpus.get("acquisition_receipt_sha256")
        != config_corpus.get("acquisition_receipt_sha256")
        or corpus.get("manifest_sha256") != config_corpus.get("manifest_sha256")
        or corpus.get("plan_id") != config_corpus.get("plan_id")
        or receipt.get("object_payloads_retained") is not True
        or receipt.get("payloads_public_redistribution_authorized") is not False
    ):
        raise NativePassbandError("ADR-0077 production corpus binding changed")
    legacy._sha256(
        production.get("deterministic_summary_sha256"), "production summary SHA-256"
    )

    inventories: dict[str, Inventory] = {}
    for fdsn, binding in stationxml.items():
        relative = legacy._string(binding.get("relative_path"), "StationXML path")
        try:
            inventories[fdsn] = read_inventory(files[relative][0], format="STATIONXML")
        except Exception as error:
            raise NativePassbandError("ObsPy refused ADR-0077 StationXML") from error

    sections = _sections()
    stream_results: dict[str, JsonObject] = {}
    observed_streams: set[str] = set()
    for value in legacy._array(production.get("streams"), "production streams"):
        stream = legacy._object(value, "production stream")
        legacy._require_exact_fields(
            stream,
            {"station_id", "fdsn", "physical_unit", "frames", "valid_samples"},
            "production stream",
        )
        fdsn = legacy._string(stream.get("fdsn"), "production FDSN")
        expected_station = "AAA" if fdsn == "CI.AAA.--.HNZ" else "BBB"
        if (
            fdsn in observed_streams
            or stream.get("physical_unit") != ADR0077_PUBLIC_UNITS.get(fdsn)
            or stream.get("station_id") != expected_station
        ):
            raise NativePassbandError("ADR-0077 production stream unit changed")
        observed_streams.add(fdsn)
        stream_binding = stationxml.get(fdsn)
        inventory = inventories.get(fdsn)
        if stream_binding is None or inventory is None:
            raise NativePassbandError("ADR-0077 production stream lacks StationXML")
        state = np.zeros((2, 2), dtype=np.float64)
        resets = 0
        comparison_production: list[float] = []
        comparison_reference: list[float] = []
        maximum_scalar_error = 0.0
        maximum_filtered_error = 0.0
        maximum_coefficient_error = 0.0
        frames = legacy._array(stream.get("frames"), "production frames")
        for frame_value in frames:
            frame = legacy._object(frame_value, "production frame")
            legacy._require_exact_fields(
                frame,
                {
                    "interval_id",
                    "window_index",
                    "window_start_utc",
                    "window_end_exclusive_utc",
                    "emission_reason",
                    "component_eligibility",
                    "component_quality_reasons",
                    "health",
                    "passband",
                    "passband_basis",
                    "owner_runs",
                    "comparison_ranges",
                    "scalar_values",
                    "filtered_values",
                },
                "production frame",
            )
            scalar = _number_array(frame.get("scalar_values"), "frame scalar values")
            filtered = _number_array(
                frame.get("filtered_values"), "frame filtered values"
            )
            if scalar.shape != filtered.shape or scalar.size == 0:
                raise NativePassbandError(
                    "ADR-0077 frame arrays are empty or misaligned"
                )
            owners = _expand_owner_runs(frame, int(scalar.size))
            raw_counts: list[int] = []
            for owner in owners:
                record_sha256 = legacy._sha256(
                    owner.get("record_sha256"), "owner record SHA-256"
                )
                record_value = records.get(record_sha256)
                if record_value is None:
                    raise NativePassbandError("ADR-0077 owner uses an unbound record")
                if (
                    record_value.get("station_id") != stream.get("station_id")
                    or record_value.get("interval_id") != frame.get("interval_id")
                    or record_value.get("fdsn") != fdsn
                    or record_value.get("archive_record_ordinal")
                    != owner.get("archive_record_ordinal")
                ):
                    raise NativePassbandError("ADR-0077 owner identity disagrees")
                source_index = legacy._integer(
                    owner.get("source_sample_index"), "owner source index"
                )
                samples = record_value["_samples_array"]
                if (
                    not isinstance(samples, np.ndarray)
                    or not 0 <= source_index < samples.size
                ):
                    raise NativePassbandError("ADR-0077 owner sample index is invalid")
                expected_timestamp = (
                    legacy._integer(
                        record_value.get("start_time_unix_nanos"), "record start"
                    )
                    + source_index * SAMPLE_PERIOD_NANOS
                )
                if owner.get("source_timestamp_utc") != expected_timestamp:
                    raise NativePassbandError("ADR-0077 owner timestamp disagrees")
                raw_counts.append(int(samples[source_index]))
            at_nanos = legacy._integer(frame.get("window_start_utc"), "frame start")
            try:
                response = inventory.get_response(
                    _obspy_id(fdsn), UTCDateTime(ns=at_nanos)
                )
            except Exception as error:
                raise NativePassbandError(
                    "ADR-0077 StationXML response lookup failed"
                ) from error
            sensitivity = response.instrument_sensitivity
            if sensitivity is None:
                raise NativePassbandError("ADR-0077 StationXML has no sensitivity")
            sensitivity_value = float(sensitivity.value)
            sensitivity_frequency = float(sensitivity.frequency)
            if (
                not math.isfinite(sensitivity_value)
                or sensitivity_value <= 0
                or sensitivity_value != stream_binding.get("expected_sensitivity_value")
                or sensitivity_frequency
                != stream_binding.get("expected_sensitivity_frequency_hz")
                or str(sensitivity.input_units).upper() != ADR0077_PUBLIC_UNITS[fdsn]
                or str(sensitivity.output_units).upper() != "COUNTS"
            ):
                raise NativePassbandError("ADR-0077 StationXML sensitivity changed")
            maximum_coefficient_error = max(
                maximum_coefficient_error,
                _validate_basis(
                    frame.get("passband_basis"),
                    (sensitivity_value, sensitivity_frequency),
                ),
            )
            passband = legacy._object(frame.get("passband"), "passband summary")
            legacy._require_exact_fields(
                passband,
                {"response_removed", "continuity", "validity"},
                "passband summary",
            )
            continuity = legacy._object(
                passband.get("continuity"), "passband continuity"
            )
            continuity_state = legacy._string(
                continuity.get("state"), "passband continuity state"
            )
            if continuity_state == "reset":
                legacy._require_exact_fields(
                    continuity, {"state", "reasons"}, "passband reset"
                )
                if not legacy._array(continuity.get("reasons"), "reset reasons"):
                    raise NativePassbandError("ADR-0077 reset has no reason")
            elif continuity_state in {"first_observed", "continuous"}:
                legacy._require_exact_fields(
                    continuity, {"state"}, "passband continuity"
                )
            else:
                raise NativePassbandError("ADR-0077 continuity state is unsupported")
            if continuity_state != "continuous":
                state = np.zeros((2, 2), dtype=np.float64)
                resets += 1
            scalar_reference = (
                np.asarray(raw_counts, dtype=np.float64) / sensitivity_value
            )
            filtered_reference, state = signal.sosfilt(
                sections, scalar_reference, zi=state
            )
            scalar_error = float(np.max(np.abs(scalar - scalar_reference)))
            filtered_error = float(np.max(np.abs(filtered - filtered_reference)))
            maximum_scalar_error = max(maximum_scalar_error, scalar_error)
            maximum_filtered_error = max(maximum_filtered_error, filtered_error)
            if not np.array_equal(scalar, scalar_reference):
                raise NativePassbandError("ADR-0077 scalar normalization disagrees")
            tolerance = OUTPUT_ABSOLUTE_TOLERANCE + OUTPUT_RELATIVE_TOLERANCE * np.abs(
                filtered_reference
            )
            if np.any(np.abs(filtered - filtered_reference) > tolerance):
                raise NativePassbandError("ADR-0077 causal filter output disagrees")
            indices = _expand_comparison_ranges(frame, int(filtered.size))
            comparison_production.extend(float(filtered[index]) for index in indices)
            comparison_reference.extend(
                float(filtered_reference[index]) for index in indices
            )
        if stream.get("valid_samples") != len(comparison_production):
            raise NativePassbandError("ADR-0077 valid sample count changed")
        if not comparison_reference:
            raise NativePassbandError("ADR-0077 stream has no comparison samples")
        production_array = np.asarray(comparison_production, dtype=np.float64)
        reference_array = np.asarray(comparison_reference, dtype=np.float64)
        repeats = math.ceil(SAMPLE_FLOOR / reference_array.size)
        metric_production = np.tile(production_array, repeats)[:SAMPLE_FLOOR]
        metric_reference = np.tile(reference_array, repeats)[:SAMPLE_FLOOR]
        identity_metric = _metric(metric_production, metric_reference)
        changed = metric_production.copy()
        changed[100] += 1.0e-5
        mutation_metric = _metric(changed, metric_reference)
        if (
            identity_metric.get("verdict") != "pass"
            or mutation_metric.get("verdict") != "fail"
        ):
            raise NativePassbandError("ADR-0077 metric boundary changed")
        final_state = json.dumps(
            state.tolist(), separators=(",", ":"), allow_nan=False
        ).encode()
        stream_results[fdsn] = {
            "physical_unit": ADR0077_PUBLIC_UNITS[fdsn],
            "frames": len(frames),
            "comparison_samples": len(comparison_reference),
            "state_initializations_or_resets": resets,
            "maximum_scalar_absolute_error": maximum_scalar_error,
            "maximum_filtered_absolute_error": maximum_filtered_error,
            "maximum_coefficient_absolute_error": maximum_coefficient_error,
            "final_reference_state_sha256": legacy._sha256_bytes(final_state),
            "identity_metric_verdict": identity_metric["verdict"],
            "perturbed_metric_verdict": mutation_metric["verdict"],
            "verdict": "pass",
        }
    if observed_streams != set(ADR0077_PUBLIC_UNITS):
        raise NativePassbandError("ADR-0077 production stream set changed")
    return {
        "streams": stream_results,
        "all_streams_pass": all(
            stream.get("verdict") == "pass" for stream in stream_results.values()
        ),
    }


def evaluate_adr0077_public_fixture(fixture_root: Path) -> JsonObject:
    """Evaluate the composed Rust-to-Python ADR-0077 public fixture."""
    manifest_sha256, manifest, files = _adr0077_bundle(fixture_root)
    configuration_name = legacy._string(
        manifest.get("configuration_file"), "configuration file"
    )
    receipt_name = legacy._string(manifest.get("receipt_file"), "receipt file")
    plan_name = legacy._string(manifest.get("plan_file"), "plan file")
    production_name = legacy._string(manifest.get("production_file"), "production file")
    admitted_name = legacy._string(
        manifest.get("admitted_samples_file"), "admitted samples file"
    )
    configuration = _adr0077_json(files, configuration_name, "configuration")
    receipt = _adr0077_json(files, receipt_name, "receipt")
    plan = _adr0077_json(files, plan_name, "plan")
    production = _adr0077_json(files, production_name, "production")
    admitted = _adr0077_json(files, admitted_name, "admitted samples")
    records, stationxml, profile_summary = _adr0077_validate_admitted(admitted, files)
    production_result = _adr0077_validate_production(
        production,
        plan,
        configuration,
        receipt,
        files,
        manifest,
        records,
        stationxml,
    )
    result: JsonObject = {
        "schema_version": ADR0077_EVALUATION_SCHEMA,
        "reference_identity": ADR0077_REFERENCE_IDENTITY,
        "generator_identity": ADR0077_GENERATOR_IDENTITY,
        "manifest_sha256": manifest_sha256,
        "runtime": {
            "python": platform.python_version(),
            "numpy": np.__version__,
            "scipy": scipy.__version__,
            "obspy": obspy.__version__,
        },
        "profiles": {
            profile_id: {
                "record_length_bytes": profile.get("record_length_bytes"),
                "record_count": profile.get("record_count"),
                "maximum_samples_in_one_record": profile.get(
                    "maximum_samples_in_one_record"
                ),
                "multi_frame_record_present": profile.get("multi_frame_record_present"),
                "official_libmseed_public_case": profile.get(
                    "official_libmseed_public_case"
                ),
                "secondary_decoder_exact_samples": True,
            }
            for profile_id, profile in profile_summary["profiles"].items()
        },
        "streams": production_result["streams"],
        "invariants": {
            "manifest_and_every_file_hash": "pass",
            "production_decoder_and_ObsPy_exact_samples": "pass",
            "independent_StationXML_unit_and_sensitivity": "pass",
            "typed_scalar_exact": "pass",
            "causal_filter_and_reset_tolerance": "pass",
            "metric_identity_and_perturbation": "pass",
            "actual_Rust_production_artifact_consumed": True,
            "private_or_provider_data": False,
        },
        "claim_limits": {
            "natural_waveform_suitability": False,
            "universal_miniseed_equivalence": False,
            "response_removal": False,
            "detector_or_picker_selection": False,
            "captured_or_modeled_latency": False,
            "warning_capability": False,
            "operational_qualification": False,
        },
        "all_registered_public_invariants_pass": production_result["all_streams_pass"],
    }
    canonical = json.dumps(
        result, sort_keys=True, separators=(",", ":"), allow_nan=False
    ).encode()
    result["deterministic_summary_sha256"] = hashlib.sha256(
        ADR0077_RESULT_HASH_DOMAIN + canonical
    ).hexdigest()
    return result


def _compare_stream(
    production_stream: JsonObject,
    references: dict[tuple[str, str], dict[tuple[str, int], ReferenceSample]],
    interval_bounds: dict[str, tuple[int, int]],
    spec: NativePassbandSpec = EXP0012_SPEC,
) -> tuple[JsonObject, StreamComparison]:
    stream_fields = {"station_id", "fdsn", "frames", "valid_samples"}
    if spec in (EXP0013_SPEC, EXP0014_SPEC, EXP0017_SPEC):
        stream_fields.add("physical_unit")
    legacy._require_exact_fields(
        production_stream,
        stream_fields,
        "production stream",
    )
    fdsn = legacy._string(production_stream.get("fdsn"), "production stream FDSN")
    station_id = legacy._string(
        production_stream.get("station_id"), "production station id"
    )
    if REGISTERED_STREAMS.get(station_id) != fdsn:
        raise NativePassbandError("production stream is outside the registration")
    expected_unit = spec.registered_units.get(fdsn)
    if expected_unit is None or (
        spec in (EXP0013_SPEC, EXP0014_SPEC, EXP0017_SPEC)
        and production_stream.get("physical_unit") != expected_unit
    ):
        raise NativePassbandError("production stream unit is outside the registration")
    production_values: list[float] = []
    reference_values: list[float] = []
    scalar_production: list[float] = []
    scalar_reference: list[float] = []
    timestamps: list[int] = []
    raw_values: list[float] = []
    used_owners: set[tuple[str, str, int]] = set()
    observed_records: set[tuple[str, str]] = set()
    all_production_values: list[float] = []
    all_reference_values: list[float] = []
    all_scalar_production: list[float] = []
    all_scalar_reference: list[float] = []
    all_timestamps: list[int] = []
    all_raw_values: list[float] = []
    all_valid: list[bool] = []
    all_sensitivity_values: list[float] = []
    all_sensitivity_frequencies: list[float] = []
    all_interval_ids: list[str] = []
    review_frames: list[JsonObject] = []
    coefficient_errors: list[float] = []
    samplewise_failures = 0
    scalar_failures = 0
    maximum_output_error = 0.0
    maximum_scalar_error = 0.0
    for frame_value in legacy._array(production_stream.get("frames"), "frames"):
        frame = legacy._object(frame_value, "production frame")
        legacy._require_exact_fields(
            frame,
            {
                "interval_id",
                "window_index",
                "window_start_utc",
                "window_end_exclusive_utc",
                "emission_reason",
                "component_eligibility",
                "component_quality_reasons",
                "health",
                "passband",
                "passband_basis",
                "owner_runs",
                "comparison_ranges",
                "scalar_values",
                "filtered_values",
            },
            "production frame",
        )
        interval_id = legacy._string(frame.get("interval_id"), "frame interval")
        if interval_id not in interval_bounds:
            raise NativePassbandError("production frame names an unknown interval")
        scalar = _number_array(frame.get("scalar_values"), "scalar values")
        filtered = _number_array(frame.get("filtered_values"), "filtered values")
        if scalar.size == 0 or scalar.size != filtered.size:
            raise NativePassbandError("production owner/scalar/filter lengths disagree")
        owners = (
            _expand_exp0014_owner_runs(frame, int(scalar.size), spec)
            if spec in (EXP0014_SPEC, EXP0017_SPEC)
            else _expand_owner_runs(frame, int(scalar.size))
        )
        comparison_indices = _expand_comparison_ranges(frame, int(scalar.size))
        reference = references.get((interval_id, fdsn))
        if reference is None:
            raise NativePassbandError("reference omits one production interval/stream")
        first_owner = legacy._object(owners[0], "first owner")
        first_sample = reference.get(
            (
                legacy._sha256(first_owner.get("record_sha256"), "record SHA-256"),
                legacy._integer(first_owner.get("source_sample_index"), "source index"),
            )
        )
        if first_sample is None:
            raise NativePassbandError("first production owner has no reference sample")
        coefficient_errors.append(
            _validate_basis(
                frame.get("passband_basis"),
                (first_sample.sensitivity_value, first_sample.sensitivity_frequency_hz),
            )
        )
        passband = legacy._object(frame.get("passband"), "passband summary")
        legacy._require_exact_fields(
            passband,
            {"response_removed", "continuity", "validity"},
            "passband summary",
        )
        if passband.get("response_removed") is not False:
            raise NativePassbandError(
                "production passband summary claims response removal"
            )
        continuity = legacy._object(passband.get("continuity"), "passband continuity")
        window_start = legacy._utc_nanos(
            frame.get("window_start_utc"), "frame window start"
        )
        window_end = legacy._utc_nanos(
            frame.get("window_end_exclusive_utc"), "frame window end"
        )
        if window_end - window_start != 1_000_000_000:
            raise NativePassbandError("production frame is not one native second")
        health = legacy._object(frame.get("health"), "frame health")
        legacy._require_exact_fields(
            health, {"station_health", "channel"}, "frame health"
        )
        station_health = legacy._object(health.get("station_health"), "station health")
        legacy._require_exact_fields(
            station_health,
            {
                "level",
                "detection_recommendation",
                "amplitude_recommendation",
                "healthy_channels",
                "unknown_channels",
                "degraded_channels",
                "ineligible_channels",
            },
            "station health",
        )
        channel_health = legacy._object(health.get("channel"), "channel health")
        legacy._require_exact_fields(
            channel_health,
            {
                "continuity",
                "availability",
                "level",
                "detection_recommendation",
                "amplitude_recommendation",
                "reasons",
            },
            "channel health",
        )
        quality_reasons = [
            _component_quality_reason_tag(reason)
            for reason in legacy._array(
                frame.get("component_quality_reasons"), "component quality reasons"
            )
        ]
        review_frames.append(
            {
                "interval_id": interval_id,
                "window_start_unix_nanos": window_start,
                "window_end_exclusive_unix_nanos": window_end,
                "emission_reason": legacy._string(
                    frame.get("emission_reason"), "emission reason"
                ),
                "component_eligibility": legacy._string(
                    frame.get("component_eligibility"), "component eligibility"
                ),
                "component_quality_reasons": quality_reasons,
                "health": health,
                "continuity": continuity,
                "validity": legacy._object(passband.get("validity"), "validity"),
            }
        )
        comparison_index_set = set(comparison_indices)
        for index, owner_value in enumerate(owners):
            owner = legacy._object(owner_value, "sample owner")
            record_sha256 = legacy._sha256(
                owner.get("record_sha256"), "owner record SHA-256"
            )
            source_index = legacy._integer(
                owner.get("source_sample_index"), "owner source index"
            )
            source_timestamp = legacy._utc_nanos(
                owner.get("source_timestamp_utc"), "owner source timestamp"
            )
            archive_record_ordinal = legacy._integer(
                owner.get("archive_record_ordinal"), "owner record ordinal"
            )
            timing_precision_basis = legacy._string(
                owner.get("timing_precision_basis"), "owner timing basis"
            )
            timing_quantum_nanos = legacy._integer(
                owner.get("timing_quantum_nanos"), "owner timing quantum"
            )
            expected = reference.get((record_sha256, source_index))
            if (
                expected is None
                or expected.source_timestamp != source_timestamp
                or expected.archive_record_ordinal != archive_record_ordinal
                or expected.timing_precision_basis != timing_precision_basis
                or expected.timing_quantum_nanos != timing_quantum_nanos
                or expected.physical_unit != expected_unit
            ):
                raise NativePassbandError(
                    "production owner disagrees with raw reference"
                )
            scalar_error = abs(float(scalar[index]) - expected.scalar_value)
            output_error = abs(float(filtered[index]) - expected.filtered_value)
            maximum_scalar_error = max(maximum_scalar_error, scalar_error)
            maximum_output_error = max(maximum_output_error, output_error)
            if scalar_error > max(
                SCALAR_ABSOLUTE_TOLERANCE,
                SCALAR_RELATIVE_TOLERANCE * abs(expected.scalar_value),
            ):
                scalar_failures += 1
            if (
                output_error
                > OUTPUT_ABSOLUTE_TOLERANCE
                + OUTPUT_RELATIVE_TOLERANCE * abs(expected.filtered_value)
            ):
                samplewise_failures += 1
            start, end = interval_bounds[interval_id]
            should_compare = expected.valid and start <= source_timestamp < end
            if (index in comparison_index_set) != should_compare:
                raise NativePassbandError(
                    "comparison ranges disagree with frozen validity"
                )
            identity = (interval_id, record_sha256, source_index)
            observed_records.add((interval_id, record_sha256))
            all_production_values.append(float(filtered[index]))
            all_reference_values.append(expected.filtered_value)
            all_scalar_production.append(float(scalar[index]))
            all_scalar_reference.append(expected.scalar_value)
            all_timestamps.append(source_timestamp)
            all_raw_values.append(expected.raw_value)
            all_valid.append(should_compare)
            all_sensitivity_values.append(expected.sensitivity_value)
            all_sensitivity_frequencies.append(expected.sensitivity_frequency_hz)
            all_interval_ids.append(interval_id)
            if should_compare:
                if identity in used_owners:
                    raise NativePassbandError("comparison reuses a raw source sample")
                used_owners.add(identity)
                production_values.append(float(filtered[index]))
                reference_values.append(expected.filtered_value)
                scalar_production.append(float(scalar[index]))
                scalar_reference.append(expected.scalar_value)
                timestamps.append(source_timestamp)
                raw_values.append(expected.raw_value)
    expected_records = {
        (interval_id, record_sha256)
        for (interval_id, reference_fdsn), samples in references.items()
        if reference_fdsn == fdsn
        for record_sha256, _ in samples
    }
    if observed_records != expected_records:
        raise NativePassbandError(
            "production omits or adds an admitted vertical record"
        )
    observed_count = len(production_values)
    if production_stream.get("valid_samples") != observed_count:
        raise NativePassbandError("production valid-sample count disagrees with owners")
    production_array = np.asarray(production_values, dtype=np.float64)
    reference_array = np.asarray(reference_values, dtype=np.float64)
    metric = _metric(production_array, reference_array)
    failures = list(legacy._array(metric.get("failures"), "metric failures"))
    if scalar_failures:
        failures.append("scalar_samplewise_tolerance")
    if samplewise_failures:
        failures.append("filtered_samplewise_tolerance")
    metric["scalar_samplewise_failures"] = scalar_failures
    metric["filtered_samplewise_failures"] = samplewise_failures
    metric["maximum_scalar_absolute_error"] = maximum_scalar_error
    metric["maximum_filtered_absolute_error"] = maximum_output_error
    metric["coefficient_maximum_absolute_error"] = max(coefficient_errors, default=0.0)
    if spec in (EXP0013_SPEC, EXP0014_SPEC, EXP0017_SPEC):
        metric["physical_unit"] = expected_unit
        metric["cross_unit_numerical_comparison"] = False
    metric["failures"] = failures
    if scalar_failures or samplewise_failures:
        metric["verdict"] = "fail"
    stream_comparison = StreamComparison(
        station_id=station_id,
        fdsn=fdsn,
        physical_unit=expected_unit,
        production=production_array,
        reference=reference_array,
        scalar_production=np.asarray(scalar_production, dtype=np.float64),
        scalar_reference=np.asarray(scalar_reference, dtype=np.float64),
        timestamps=np.asarray(timestamps, dtype=np.int64),
        raw_values=np.asarray(raw_values, dtype=np.float64),
        all_production=np.asarray(all_production_values, dtype=np.float64),
        all_reference=np.asarray(all_reference_values, dtype=np.float64),
        all_scalar_production=np.asarray(all_scalar_production, dtype=np.float64),
        all_scalar_reference=np.asarray(all_scalar_reference, dtype=np.float64),
        all_timestamps=np.asarray(all_timestamps, dtype=np.int64),
        all_raw_values=np.asarray(all_raw_values, dtype=np.float64),
        all_valid=np.asarray(all_valid, dtype=np.bool_),
        all_sensitivity_values=np.asarray(all_sensitivity_values, dtype=np.float64),
        all_sensitivity_frequencies_hz=np.asarray(
            all_sensitivity_frequencies, dtype=np.float64
        ),
        all_interval_ids=tuple(all_interval_ids),
        review_frames=tuple(review_frames),
    )
    return metric, stream_comparison


def _read_inventories(
    object_root: Path,
    receipt: JsonObject,
    configuration: JsonObject,
) -> dict[str, Inventory]:
    receipt_objects = legacy._receipt_objects(receipt)
    verified: set[str] = set()
    inventories: dict[str, Inventory] = {}
    for station_value in legacy._array(configuration.get("stations"), "stations"):
        station = legacy._object(station_value, "station")
        station_id = legacy._string(station.get("station_id"), "station id")
        path = legacy._verified_object_path(
            object_root,
            receipt_objects,
            legacy._string(station.get("stationxml_key"), "StationXML key"),
            legacy._sha256(station.get("stationxml_sha256"), "StationXML SHA-256"),
            verified,
        )
        inventories[station_id] = read_inventory(path, format="STATIONXML")
    return inventories


def _validate_exp0014_plan_document(
    plan: JsonObject,
    configuration: JsonObject,
    configuration_sha256: str,
    receipt_sha256: str,
    profile_preflight: JsonObject,
    profile_preflight_sha256: str,
) -> list[JsonObject]:
    """Validate a bound EXP-0014 plan without reopening waveform payloads."""
    legacy._require_exact_fields(
        plan,
        {
            "schema_version",
            "planner_identity",
            "evidence_class",
            "exp0014_registration_sha256",
            "configuration_sha256",
            "receipt_sha256",
            "record_rows",
            "record_rows_sha256",
            "candidate_valid_samples_by_stream",
            "physical_unit_by_stream",
            "profile_preflight_sha256",
            "profile_rows_sha256",
            "profile_classification_before_amplitudes",
            "full_sample_decode_used",
            "waveform_amplitudes_used",
            "coalesced_trace_identity_used",
            "interpolation_used",
            "fitted_shift_used",
            "timestamp_relabeling_used",
            "outcome_selected_exclusion_used",
            "deterministic_summary_sha256",
        },
        "EXP-0014 value-free plan",
    )
    if (
        plan.get("schema_version") != EXP0014_PLAN_SCHEMA
        or plan.get("planner_identity") != EXP0014_PLAN_IDENTITY
        or plan.get("evidence_class") != EVIDENCE_CLASS
        or plan.get("exp0014_registration_sha256") != EXP0014_REGISTRATION_SHA256
        or plan.get("configuration_sha256") != configuration_sha256
        or plan.get("receipt_sha256") != receipt_sha256
        or plan.get("profile_preflight_sha256") != profile_preflight_sha256
        or plan.get("profile_rows_sha256")
        != profile_preflight.get("profile_rows_sha256")
        or plan.get("profile_classification_before_amplitudes") is not True
        or plan.get("full_sample_decode_used") is not False
        or any(
            plan.get(field) is not False
            for field in (
                "waveform_amplitudes_used",
                "coalesced_trace_identity_used",
                "interpolation_used",
                "fitted_shift_used",
                "timestamp_relabeling_used",
                "outcome_selected_exclusion_used",
            )
        )
    ):
        raise NativePassbandError(
            "EXP-0014 plan lineage or value-free boundary changed"
        )
    units = legacy._object(plan.get("physical_unit_by_stream"), "plan units")
    if units != dict(sorted(EXP0014_SPEC.registered_units.items())):
        raise NativePassbandError("EXP-0014 plan unit contract changed")
    rows = [
        legacy._object(value, "EXP-0014 plan row")
        for value in legacy._array(plan.get("record_rows"), "EXP-0014 plan rows")
    ]
    if not rows:
        raise NativePassbandError("EXP-0014 plan has no record rows")
    expected_row_fields = {
        "station_id",
        "interval_id",
        "fdsn",
        "object_content_sha256",
        "archive_record_ordinal",
        "record_sha256",
        "record_start_unix_nanos",
        "sample_count",
        "timing_precision_basis",
        "timing_quantum_nanos",
        "segment_index",
        "segment_sample_offset",
        "record_offset_bytes",
        "profile_id",
    }
    identities: set[tuple[str, str, str, int]] = set()
    previous_sort_key: tuple[str, str, str, int] | None = None
    for row in rows:
        legacy._require_exact_fields(row, expected_row_fields, "EXP-0014 plan row")
        station_id = legacy._string(row.get("station_id"), "plan station")
        interval_id = legacy._string(row.get("interval_id"), "plan interval")
        fdsn = legacy._string(row.get("fdsn"), "plan FDSN")
        ordinal = legacy._integer(row.get("archive_record_ordinal"), "plan ordinal")
        sort_key = (station_id, interval_id, fdsn, ordinal)
        if (
            REGISTERED_STREAMS.get(station_id) != fdsn
            or ordinal < 0
            or sort_key in identities
            or (previous_sort_key is not None and sort_key <= previous_sort_key)
            or legacy._integer(row.get("sample_count"), "plan sample count") <= 0
            or legacy._integer(row.get("timing_quantum_nanos"), "plan quantum") <= 0
            or legacy._integer(row.get("segment_index"), "plan segment") < 0
            or legacy._integer(row.get("segment_sample_offset"), "plan segment offset")
            < 0
            or legacy._integer(row.get("record_offset_bytes"), "plan record offset") < 0
            or legacy._string(row.get("profile_id"), "plan profile")
            not in {EXP0014_STEIM2_PROFILE, EXP0014_INT16_PROFILE}
        ):
            raise NativePassbandError("EXP-0014 plan record identity is inconsistent")
        legacy._sha256(row.get("object_content_sha256"), "plan object SHA-256")
        legacy._sha256(row.get("record_sha256"), "plan record SHA-256")
        legacy._utc_nanos(row.get("record_start_unix_nanos"), "plan record start")
        legacy._string(row.get("timing_precision_basis"), "plan timing basis")
        identities.add(sort_key)
        previous_sort_key = sort_key
    record_rows_sha256 = legacy._sha256(
        plan.get("record_rows_sha256"), "plan record-row SHA-256"
    )
    if record_rows_sha256 != _hash_rows(rows, EXP0014_SPEC):
        raise NativePassbandError("EXP-0014 plan record-row hash disagrees")
    counts = legacy._object(
        plan.get("candidate_valid_samples_by_stream"), "plan candidate counts"
    )
    expected_counts = _candidate_counts(rows, configuration)
    if counts != expected_counts or set(counts) != set(REGISTERED_STREAMS.values()):
        raise NativePassbandError("EXP-0014 plan candidate counts changed")
    summary = record._domain_hash(
        EXP0014_SPEC.plan_summary_hash_domain,
        [
            EXP0014_REGISTRATION_SHA256,
            configuration_sha256,
            receipt_sha256,
            record_rows_sha256,
            counts,
            units,
            profile_preflight_sha256,
            plan["profile_rows_sha256"],
        ],
    )
    if plan.get("deterministic_summary_sha256") != summary:
        raise NativePassbandError("EXP-0014 plan summary hash disagrees")
    return rows


def _require_exp0014_evaluator_parent(
    profile_preflight_path: Path,
    plan_path: Path,
    manifest_path: Path,
    diagnostic_directory: Path,
    output_path: Path,
) -> None:
    if manifest_path.name != "manifest.json" or not manifest_path.is_file():
        raise NativePassbandError("EXP-0014 production manifest is not exact")
    production_directory = manifest_path.parent
    parent = production_directory.parent
    if (
        profile_preflight_path.parent != parent
        or plan_path.parent != parent
        or diagnostic_directory.parent != parent
        or output_path.parent != parent
    ):
        raise NativePassbandError("EXP-0014 artifacts must share one attempt parent")
    actual = {path.resolve() for path in parent.iterdir()}
    expected = {
        profile_preflight_path.resolve(),
        plan_path.resolve(),
        production_directory.resolve(),
    }
    if actual != expected:
        raise NativePassbandError(
            "EXP-0014 evaluator parent must contain only preflight, plan, "
            "and production"
        )
    if {path.name for path in production_directory.iterdir()} != {
        "manifest.json",
        "admitted-integers.json",
        "candidate-values.json",
    }:
        raise NativePassbandError("EXP-0014 production directory contents changed")


def _validate_exp0014_manifest(
    manifest: JsonObject,
    *,
    configuration: JsonObject,
    configuration_sha256: str,
    receipt_sha256: str,
    profile_preflight_sha256: str,
    plan_sha256: str,
    plan: JsonObject,
) -> dict[str, JsonObject]:
    manifest_fields = {
        "schema_version",
        "exporter_identity",
        "evidence_class",
        "qualification",
        "exp0014_registration_sha256",
        "configuration_sha256",
        "receipt_sha256",
        "profile_preflight_sha256",
        "plan_sha256",
        "plan_record_rows_sha256",
        "profile_rows_sha256",
        "corpus",
        "native_sample_rate_hz",
        "high_pass_hz",
        "low_pass_hz",
        "order_per_section",
        "warmup_samples",
        "lookahead_samples",
        "response_removed",
        "resampled",
        "orientation_applied",
        "files",
        "reference_order",
        "claim_limits",
        "deterministic_summary_sha256",
    }
    legacy._require_exact_fields(manifest, manifest_fields, "EXP-0014 manifest")
    corpus_configuration = legacy._object(configuration.get("corpus"), "corpus")
    configured_receipt = legacy._sha256(
        corpus_configuration.get("acquisition_receipt_sha256"),
        "configured receipt SHA-256",
    )
    if (
        manifest.get("schema_version") != EXP0014_PRODUCTION_SCHEMA
        or manifest.get("exporter_identity") != EXP0014_PRODUCTION_IDENTITY
        or manifest.get("evidence_class") != EVIDENCE_CLASS
        or manifest.get("qualification") != EXP0014_PRODUCTION_QUALIFICATION
        or manifest.get("exp0014_registration_sha256") != EXP0014_REGISTRATION_SHA256
        or manifest.get("configuration_sha256") != configuration_sha256
        or manifest.get("receipt_sha256") != receipt_sha256
        or configured_receipt != receipt_sha256
        or manifest.get("profile_preflight_sha256") != profile_preflight_sha256
        or manifest.get("plan_sha256") != plan_sha256
        or manifest.get("plan_record_rows_sha256") != plan.get("record_rows_sha256")
        or manifest.get("profile_rows_sha256") != plan.get("profile_rows_sha256")
        or manifest.get("native_sample_rate_hz") != 100
        or manifest.get("high_pass_hz") != HIGH_PASS_HZ
        or manifest.get("low_pass_hz") != LOW_PASS_HZ
        or manifest.get("order_per_section") != FILTER_ORDER
        or manifest.get("warmup_samples") != WARMUP_SAMPLES
        or manifest.get("lookahead_samples") != 0
        or manifest.get("response_removed") is not False
        or manifest.get("resampled") is not False
        or manifest.get("orientation_applied") is not False
    ):
        raise NativePassbandError("EXP-0014 manifest lineage or contract changed")
    corpus = legacy._object(manifest.get("corpus"), "EXP-0014 corpus")
    legacy._require_exact_fields(
        corpus,
        {
            "provider_id",
            "archive_endpoint_id",
            "source_terms_id",
            "acquisition_receipt_schema",
            "acquisition_receipt_sha256",
            "manifest_sha256",
            "plan_id",
            "object_payloads_retained",
            "payloads_public_redistribution_authorized",
        },
        "EXP-0014 corpus",
    )
    if (
        corpus.get("provider_id") != "scedc-pds"
        or corpus.get("archive_endpoint_id") != "scedc-pds"
        or corpus.get("source_terms_id") != "scedc-aws-direct-grant/2026-08-16"
        or corpus.get("acquisition_receipt_schema")
        != corpus_configuration.get("acquisition_receipt_schema")
        or corpus.get("acquisition_receipt_sha256") != receipt_sha256
        or corpus.get("manifest_sha256") != corpus_configuration.get("manifest_sha256")
        or corpus.get("plan_id") != corpus_configuration.get("plan_id")
        or corpus.get("object_payloads_retained") is not True
        or corpus.get("payloads_public_redistribution_authorized") is not False
    ):
        raise NativePassbandError("EXP-0014 corpus lineage changed")
    reference_order = legacy._object(
        manifest.get("reference_order"), "EXP-0014 reference order"
    )
    legacy._require_exact_fields(
        reference_order,
        {
            "admitted_integers_must_be_read_first",
            "stationxml_reference_must_be_frozen_before_candidate_open",
            "candidate_file_contains_no_reference_input",
            "independent_private_raw_decode_authorized",
        },
        "EXP-0014 reference order",
    )
    if reference_order != {
        "admitted_integers_must_be_read_first": True,
        "stationxml_reference_must_be_frozen_before_candidate_open": True,
        "candidate_file_contains_no_reference_input": True,
        "independent_private_raw_decode_authorized": False,
    }:
        raise NativePassbandError("EXP-0014 reference ordering contract changed")
    claims = legacy._object(manifest.get("claim_limits"), "EXP-0014 claims")
    claim_fields = {
        "admitted_integer_samples_retained",
        "original_transport_payloads_retained",
        "derived_scalar_and_passband_values_retained",
        "public_redistribution_authorized",
        "response_removed",
        "broadband_physical_accuracy",
        "acceleration_velocity_equivalence",
        "cross_unit_amplitude_comparison",
        "detector_or_picker_selection",
        "protected_comparison",
        "captured_or_modeled_latency",
        "warning_capability",
        "operational_qualification",
    }
    legacy._require_exact_fields(claims, claim_fields, "EXP-0014 claims")
    if (
        claims.get("admitted_integer_samples_retained") is not True
        or claims.get("derived_scalar_and_passband_values_retained") is not True
        or any(
            claims.get(field) is not False
            for field in claim_fields
            if field
            not in {
                "admitted_integer_samples_retained",
                "derived_scalar_and_passband_values_retained",
            }
        )
    ):
        raise NativePassbandError("EXP-0014 manifest claim boundary expanded")
    files: dict[str, JsonObject] = {}
    expected_files = (
        ("admitted-integers.json", EXP0014_ADMITTED_KIND),
        ("candidate-values.json", EXP0014_CANDIDATE_KIND),
    )
    file_values = legacy._array(manifest.get("files"), "EXP-0014 files")
    if len(file_values) != len(expected_files):
        raise NativePassbandError("EXP-0014 manifest file count changed")
    for value, (expected_path, expected_kind) in zip(
        file_values, expected_files, strict=True
    ):
        item = legacy._object(value, "EXP-0014 file")
        legacy._require_exact_fields(
            item, {"relative_path", "artifact_kind", "sha256", "bytes"}, "EXP-0014 file"
        )
        if (
            item.get("relative_path") != expected_path
            or item.get("artifact_kind") != expected_kind
            or legacy._integer(item.get("bytes"), "EXP-0014 file bytes") <= 0
        ):
            raise NativePassbandError("EXP-0014 manifest file identity changed")
        legacy._sha256(item.get("sha256"), "EXP-0014 file SHA-256")
        files[expected_path] = item
    manifest_core_order = (
        "schema_version",
        "exporter_identity",
        "evidence_class",
        "qualification",
        "exp0014_registration_sha256",
        "configuration_sha256",
        "receipt_sha256",
        "profile_preflight_sha256",
        "plan_sha256",
        "plan_record_rows_sha256",
        "profile_rows_sha256",
        "corpus",
        "native_sample_rate_hz",
        "high_pass_hz",
        "low_pass_hz",
        "order_per_section",
        "warmup_samples",
        "lookahead_samples",
        "response_removed",
        "resampled",
        "orientation_applied",
        "files",
        "reference_order",
        "claim_limits",
    )
    core = {key: manifest[key] for key in manifest_core_order}
    if manifest.get("deterministic_summary_sha256") != _rust_ordered_domain_hash(
        EXP0014_PRODUCTION_SUMMARY_HASH_DOMAIN, core
    ):
        raise NativePassbandError("EXP-0014 manifest summary hash disagrees")
    return files


def _read_exp0014_sidecar(
    path: Path, descriptor: JsonObject, label: str
) -> tuple[JsonObject, str, int]:
    expected_bytes = legacy._integer(descriptor.get("bytes"), f"{label} bytes")
    expected_sha256 = legacy._sha256(descriptor.get("sha256"), f"{label} SHA-256")
    if not path.is_file() or path.stat().st_size != expected_bytes:
        raise NativePassbandError(f"{label} size disagrees with its manifest")
    value = legacy._read_bound_json(path, expected_sha256, label)
    return value, expected_sha256, expected_bytes


def _validate_exp0014_sidecar_core(
    artifact: JsonObject,
    *,
    admitted: bool,
    configuration_sha256: str,
    profile_preflight_sha256: str,
    plan_sha256: str,
    plan: JsonObject,
) -> None:
    common = {
        "artifact_kind",
        "exp0014_registration_sha256",
        "configuration_sha256",
        "profile_preflight_sha256",
        "plan_sha256",
        "plan_record_rows_sha256",
        "profile_rows_sha256",
        "streams",
        "deterministic_summary_sha256",
    }
    fields = (
        common
        | {
            "reference_input_identity",
            "full_private_raw_decode_count",
            "production_scalar_or_filter_values_present",
        }
        if admitted
        else common | {"candidate_identity", "reference_input_present"}
    )
    label = "EXP-0014 admitted artifact" if admitted else "EXP-0014 candidate artifact"
    legacy._require_exact_fields(artifact, fields, label)
    expected_kind = EXP0014_ADMITTED_KIND if admitted else EXP0014_CANDIDATE_KIND
    identity_ok = (
        artifact.get("reference_input_identity")
        == "qualified-decoder-admitted-sample-typed-reference/1"
        and artifact.get("full_private_raw_decode_count") == 1
        and artifact.get("production_scalar_or_filter_values_present") is False
        if admitted
        else artifact.get("candidate_identity")
        == "eew-core/exp0014-qualified-admitted-sample-candidate-values/1"
        and artifact.get("reference_input_present") is False
    )
    if (
        artifact.get("artifact_kind") != expected_kind
        or not identity_ok
        or artifact.get("exp0014_registration_sha256") != EXP0014_REGISTRATION_SHA256
        or artifact.get("configuration_sha256") != configuration_sha256
        or artifact.get("profile_preflight_sha256") != profile_preflight_sha256
        or artifact.get("plan_sha256") != plan_sha256
        or artifact.get("plan_record_rows_sha256") != plan.get("record_rows_sha256")
        or artifact.get("profile_rows_sha256") != plan.get("profile_rows_sha256")
    ):
        raise NativePassbandError(f"{label} lineage or separation boundary changed")
    core_order = (
        (
            "artifact_kind",
            "reference_input_identity",
            "exp0014_registration_sha256",
            "configuration_sha256",
            "profile_preflight_sha256",
            "plan_sha256",
            "plan_record_rows_sha256",
            "profile_rows_sha256",
            "streams",
            "full_private_raw_decode_count",
            "production_scalar_or_filter_values_present",
        )
        if admitted
        else (
            "artifact_kind",
            "candidate_identity",
            "exp0014_registration_sha256",
            "configuration_sha256",
            "profile_preflight_sha256",
            "plan_sha256",
            "plan_record_rows_sha256",
            "profile_rows_sha256",
            "streams",
            "reference_input_present",
        )
    )
    core = {key: artifact[key] for key in core_order}
    domain = EXP0014_ADMITTED_HASH_DOMAIN if admitted else EXP0014_CANDIDATE_HASH_DOMAIN
    if artifact.get("deterministic_summary_sha256") != _rust_ordered_domain_hash(
        domain, core
    ):
        raise NativePassbandError(f"{label} summary hash disagrees")


def _exp0014_stationxml_epochs(
    inventory: Inventory,
    stationxml_sha256: str,
    fdsn: str,
    spec: NativePassbandSpec = EXP0014_SPEC,
) -> list[JsonObject]:
    """Reconstruct Rust's exact snapshot-bound channel epoch identities."""
    fields = fdsn.split(".")
    if len(fields) != 4:
        raise NativePassbandError("EXP-0014 FDSN identity is malformed")
    network_code, station_code, location_code, channel_code = fields
    if location_code == "--":
        location_code = ""
    matches: list[JsonObject] = []
    for network in inventory:
        if network.code != network_code:
            continue
        for station in network:
            if station.code != station_code:
                continue
            for channel in station:
                if (
                    channel.location_code != location_code
                    or channel.code != channel_code
                ):
                    continue
                if channel.start_date is None:
                    raise NativePassbandError("EXP-0014 StationXML epoch has no start")
                start = int(channel.start_date.ns)
                end = int(channel.end_date.ns) if channel.end_date is not None else None
                if end is not None and end <= start:
                    raise NativePassbandError("EXP-0014 StationXML epoch is empty")
                canonical_source = (
                    f"FDSN:{network_code}_{station_code}_{location_code}_"
                    f"{channel_code[0]}_{channel_code[1]}_{channel_code[2]}"
                )
                digest = hashlib.sha256()
                digest.update(b"stationxml-channel-epoch-v1\0")
                digest.update(bytes.fromhex(stationxml_sha256))
                digest.update(canonical_source.encode("ascii"))
                digest.update(b"\0")
                digest.update(start.to_bytes(8, byteorder="big", signed=True))
                if end is None:
                    digest.update(b"\0")
                else:
                    digest.update(b"\1")
                    digest.update(end.to_bytes(8, byteorder="big", signed=True))
                sensitivity_value, sensitivity_frequency, physical_unit = (
                    _response_sensitivity(channel.response, fdsn, spec)
                )
                matches.append(
                    {
                        "start_unix_nanos": start,
                        "end_exclusive_unix_nanos": end,
                        "metadata_epoch_sha256": digest.hexdigest(),
                        "sensitivity_value": sensitivity_value,
                        "sensitivity_frequency_hz": sensitivity_frequency,
                        "physical_unit": physical_unit,
                    }
                )
    matches.sort(key=lambda item: int(item["start_unix_nanos"]))
    if not matches:
        raise NativePassbandError(f"EXP-0014 StationXML omits {fdsn}")
    for previous, current in pairwise(matches):
        previous_end = previous["end_exclusive_unix_nanos"]
        if previous_end is None or int(previous_end) > int(current["start_unix_nanos"]):
            raise NativePassbandError("EXP-0014 StationXML epochs overlap")
    return matches


def _exp0014_epoch_at(epochs: list[JsonObject], at_nanos: int) -> JsonObject:
    matches = [
        epoch
        for epoch in epochs
        if int(epoch["start_unix_nanos"]) <= at_nanos
        and (
            epoch["end_exclusive_unix_nanos"] is None
            or at_nanos < int(epoch["end_exclusive_unix_nanos"])
        )
    ]
    if len(matches) != 1:
        raise NativePassbandError("EXP-0014 StationXML epoch resolution is ambiguous")
    return matches[0]


def _build_exp0014_references(
    admitted: JsonObject,
    admitted_sha256: str,
    plan: JsonObject,
    configuration: JsonObject,
    inventories: dict[str, Inventory],
    *,
    spec: NativePassbandSpec | None = None,
    plan_rows_override: list[JsonObject] | None = None,
) -> tuple[dict[tuple[str, str], dict[tuple[str, int], ReferenceSample]], JsonObject]:
    """Freeze independent scalar/filter references before candidate values open."""
    if spec is None:
        spec = EXP0014_SPEC
    plan_rows = (
        plan_rows_override
        if plan_rows_override is not None
        else [
            legacy._object(value, "EXP-0014 plan row")
            for value in legacy._array(plan.get("record_rows"), "EXP-0014 plan rows")
        ]
    )
    frame_topology_hash_domain = (
        EXP0017_FRAME_TOPOLOGY_HASH_DOMAIN
        if spec is EXP0017_SPEC
        else EXP0014_FRAME_TOPOLOGY_HASH_DOMAIN
    )
    reference_segment_hash_domain = (
        EXP0017_REFERENCE_SEGMENT_HASH_DOMAIN
        if spec is EXP0017_SPEC
        else EXP0014_REFERENCE_SEGMENT_HASH_DOMAIN
    )
    reference_freeze_hash_domain = (
        EXP0017_REFERENCE_FREEZE_HASH_DOMAIN
        if spec is EXP0017_SPEC
        else EXP0014_REFERENCE_FREEZE_HASH_DOMAIN
    )
    reference_freeze_identity = (
        "observed-profile-qualified-admitted-sample-typed-reference/1"
        if spec is EXP0017_SPEC
        else "eew-reference/exp0014-reference-freeze/1"
    )
    plan_by_owner: dict[tuple[str, str, str, int, str], JsonObject] = {}
    for row in plan_rows:
        key = (
            legacy._string(row.get("station_id"), "plan station"),
            legacy._string(row.get("interval_id"), "plan interval"),
            legacy._string(row.get("fdsn"), "plan FDSN"),
            legacy._integer(row.get("archive_record_ordinal"), "plan ordinal"),
            legacy._sha256(row.get("record_sha256"), "plan record SHA-256"),
        )
        if key in plan_by_owner:
            raise NativePassbandError("EXP-0014 plan repeats a record owner")
        plan_by_owner[key] = row
    interval_bounds = _configured_interval_bounds(configuration)
    stationxml_sha256: dict[str, str] = {}
    stationxml_epochs: dict[tuple[str, str], list[JsonObject]] = {}
    for station_value in legacy._array(configuration.get("stations"), "stations"):
        station = legacy._object(station_value, "station")
        station_id = legacy._string(station.get("station_id"), "station id")
        stationxml_sha256[station_id] = legacy._sha256(
            station.get("stationxml_sha256"), "StationXML SHA-256"
        )
    segment_samples: dict[
        tuple[str, str, str, int], dict[int, tuple[JsonObject, int]]
    ] = defaultdict(dict)
    frame_topology_rows: list[list[object]] = []
    observed_plan_records: set[tuple[str, str, str, int, str]] = set()
    observed_source_samples: set[tuple[str, str, str, int]] = set()
    observed_streams: set[str] = set()
    valid_samples_by_stream: Counter[str] = Counter()
    admitted_streams = legacy._array(admitted.get("streams"), "admitted streams")
    for stream_value in admitted_streams:
        stream = legacy._object(stream_value, "admitted stream")
        legacy._require_exact_fields(
            stream,
            {"station_id", "fdsn", "physical_unit", "frames", "valid_samples"},
            "admitted stream",
        )
        station_id = legacy._string(stream.get("station_id"), "admitted station")
        fdsn = legacy._string(stream.get("fdsn"), "admitted FDSN")
        physical_unit = legacy._string(stream.get("physical_unit"), "admitted unit")
        if (
            REGISTERED_STREAMS.get(station_id) != fdsn
            or spec.registered_units.get(fdsn) != physical_unit
            or fdsn in observed_streams
            or station_id not in inventories
            or station_id not in stationxml_sha256
        ):
            raise NativePassbandError("EXP-0014 admitted stream identity changed")
        observed_streams.add(fdsn)
        stationxml_epochs[(station_id, fdsn)] = _exp0014_stationxml_epochs(
            inventories[station_id], stationxml_sha256[station_id], fdsn, spec
        )
        frame_values = legacy._array(stream.get("frames"), "admitted frames")
        if not frame_values:
            raise NativePassbandError("EXP-0014 admitted stream has no frames")
        stream_valid_samples = 0
        for expected_ordinal, frame_value in enumerate(frame_values):
            frame = legacy._object(frame_value, "admitted frame")
            legacy._require_exact_fields(
                frame,
                {
                    "frame_ordinal",
                    "frame_topology_sha256",
                    "interval_id",
                    "window_index",
                    "window_start_utc",
                    "window_end_exclusive_utc",
                    "owner_runs",
                    "comparison_ranges",
                    "admitted_integer_values",
                },
                "admitted frame",
            )
            frame_ordinal = legacy._integer(
                frame.get("frame_ordinal"), "admitted frame ordinal"
            )
            interval_id = legacy._string(frame.get("interval_id"), "frame interval")
            if frame_ordinal != expected_ordinal or interval_id not in interval_bounds:
                raise NativePassbandError("EXP-0014 admitted frame ordering changed")
            legacy._integer(frame.get("window_index"), "frame window index")
            window_start = legacy._utc_nanos(
                frame.get("window_start_utc"), "frame start"
            )
            window_end = legacy._utc_nanos(
                frame.get("window_end_exclusive_utc"), "frame end"
            )
            if window_end - window_start != 1_000_000_000:
                raise NativePassbandError("EXP-0014 admitted frame is not one second")
            integers = [
                legacy._integer(value, "admitted integer")
                for value in legacy._array(
                    frame.get("admitted_integer_values"), "admitted integers"
                )
            ]
            if not integers or any(
                value < -(2**31) or value >= 2**31 for value in integers
            ):
                raise NativePassbandError("EXP-0014 admitted integer is outside i32")
            owners = _expand_exp0014_owner_runs(frame, len(integers), spec)
            comparison_indices = _expand_comparison_ranges(frame, len(integers))
            topology = [
                station_id,
                fdsn,
                physical_unit,
                frame_ordinal,
                interval_id,
                frame["window_index"],
                frame["window_start_utc"],
                frame["window_end_exclusive_utc"],
                frame["owner_runs"],
                frame["comparison_ranges"],
                len(integers),
            ]
            topology_sha256 = legacy._sha256(
                frame.get("frame_topology_sha256"), "frame topology SHA-256"
            )
            # Rust builds this tuple through `serde_json::json!`, whose nested
            # object maps are key-sorted before the domain hash is computed.
            if topology_sha256 != record._domain_hash(
                frame_topology_hash_domain, topology
            ):
                raise NativePassbandError("EXP-0014 frame topology hash disagrees")
            frame_topology_rows.append(
                [station_id, fdsn, frame_ordinal, topology_sha256]
            )
            comparison_set = set(comparison_indices)
            start_bound, end_bound = interval_bounds[interval_id]
            for index, (owner, integer_value) in enumerate(
                zip(owners, integers, strict=True)
            ):
                component_timestamp = legacy._utc_nanos(
                    owner.get("component_grid_timestamp_utc"),
                    "owner component-grid timestamp",
                )
                if not window_start <= component_timestamp < window_end:
                    raise NativePassbandError(
                        "EXP-0014 owner component-grid timestamp leaves its frame"
                    )
                owner_key = (
                    station_id,
                    interval_id,
                    fdsn,
                    legacy._integer(
                        owner.get("archive_record_ordinal"), "owner ordinal"
                    ),
                    legacy._sha256(owner.get("record_sha256"), "owner record SHA-256"),
                )
                matched_plan_row = plan_by_owner.get(owner_key)
                source_index = legacy._integer(
                    owner.get("source_sample_index"), "owner source index"
                )
                source_timestamp = legacy._utc_nanos(
                    owner.get("source_timestamp_utc"), "owner source timestamp"
                )
                segment_index = legacy._integer(
                    owner.get("segment_index"), "owner segment index"
                )
                segment_offset = legacy._integer(
                    owner.get("segment_sample_offset"), "owner segment offset"
                )
                if (
                    matched_plan_row is None
                    or source_index < 0
                    or source_index
                    >= legacy._integer(
                        matched_plan_row.get("sample_count"), "plan sample count"
                    )
                    or source_timestamp
                    != legacy._utc_nanos(
                        matched_plan_row.get("record_start_unix_nanos"),
                        "plan record start",
                    )
                    + source_index * SAMPLE_PERIOD_NANOS
                    or owner.get("timing_precision_basis")
                    != matched_plan_row.get("timing_precision_basis")
                    or owner.get("timing_quantum_nanos")
                    != matched_plan_row.get("timing_quantum_nanos")
                    or owner.get("record_offset_bytes")
                    != matched_plan_row.get("record_offset_bytes")
                    or owner.get("profile_id") != matched_plan_row.get("profile_id")
                    or (
                        spec is EXP0017_SPEC
                        and owner.get("object_content_sha256")
                        != matched_plan_row.get("object_content_sha256")
                    )
                    or segment_index != matched_plan_row.get("segment_index")
                    or segment_offset
                    != legacy._integer(
                        matched_plan_row.get("segment_sample_offset"),
                        "plan segment offset",
                    )
                    + source_index
                ):
                    raise NativePassbandError(
                        "EXP-0014 admitted owner disagrees with the value-free plan"
                    )
                source_identity = (
                    interval_id,
                    fdsn,
                    owner_key[4],
                    source_index,
                )
                if source_identity in observed_source_samples:
                    raise NativePassbandError("EXP-0014 admitted sample owner repeats")
                observed_source_samples.add(source_identity)
                observed_plan_records.add(owner_key)
                segment_key = (station_id, interval_id, fdsn, segment_index)
                if segment_offset in segment_samples[segment_key]:
                    raise NativePassbandError("EXP-0014 segment sample repeats")
                segment_samples[segment_key][segment_offset] = (owner, integer_value)
                should_compare = (
                    segment_offset >= WARMUP_SAMPLES
                    and start_bound <= source_timestamp < end_bound
                )
                if (index in comparison_set) != should_compare:
                    raise NativePassbandError(
                        "EXP-0014 comparison ranges disagree with frozen validity"
                    )
                if should_compare:
                    stream_valid_samples += 1
        declared_valid = legacy._integer(
            stream.get("valid_samples"), "admitted valid samples"
        )
        if declared_valid != stream_valid_samples:
            raise NativePassbandError("EXP-0014 admitted valid-sample count disagrees")
        valid_samples_by_stream[fdsn] = stream_valid_samples
    if observed_streams != set(REGISTERED_STREAMS.values()):
        raise NativePassbandError(
            "EXP-0014 admitted artifact omits a registered stream"
        )
    if observed_plan_records != set(plan_by_owner):
        raise NativePassbandError("EXP-0014 admitted artifact omits a planned record")
    if dict(sorted(valid_samples_by_stream.items())) != plan.get(
        "candidate_valid_samples_by_stream"
    ):
        raise NativePassbandError("EXP-0014 admitted counts disagree with the plan")

    references: dict[tuple[str, str], dict[tuple[str, int], ReferenceSample]] = (
        defaultdict(dict)
    )
    segment_summaries: list[JsonObject] = []
    sections = _sections()
    for segment_key in sorted(segment_samples):
        station_id, interval_id, fdsn, segment_index = segment_key
        samples = segment_samples[segment_key]
        offsets = sorted(samples)
        if offsets != list(range(len(offsets))):
            raise NativePassbandError(
                "EXP-0014 admitted segment is not complete from zero state"
            )
        ordered = [samples[offset] for offset in offsets]
        epochs = stationxml_epochs[(station_id, fdsn)]
        epoch_rows: list[JsonObject] = []
        raw_values: list[int] = []
        for owner, integer_value in ordered:
            timestamp = legacy._utc_nanos(
                owner.get("source_timestamp_utc"), "owner source timestamp"
            )
            epoch = _exp0014_epoch_at(epochs, timestamp)
            if owner.get("metadata_epoch_sha256") != epoch.get("metadata_epoch_sha256"):
                raise NativePassbandError(
                    "EXP-0014 owner metadata epoch disagrees with StationXML"
                )
            epoch_rows.append(epoch)
            raw_values.append(integer_value)
        epoch_identities = {
            (
                str(epoch["metadata_epoch_sha256"]),
                float(epoch["sensitivity_value"]),
                float(epoch["sensitivity_frequency_hz"]),
                str(epoch["physical_unit"]),
            )
            for epoch in epoch_rows
        }
        if len(epoch_identities) != 1:
            raise NativePassbandError(
                "EXP-0014 metadata changed inside one reset segment"
            )
        (
            metadata_epoch_sha256,
            sensitivity_value,
            sensitivity_frequency,
            physical_unit,
        ) = next(iter(epoch_identities))
        raw_array = np.asarray(raw_values, dtype=np.float64)
        scalar = raw_array / sensitivity_value
        filtered = np.asarray(signal.sosfilt(sections, scalar), dtype=np.float64)
        if not np.isfinite(scalar).all() or not np.isfinite(filtered).all():
            raise NativePassbandError("EXP-0014 independent reference is non-finite")
        owner_hash_rows: list[list[object]] = []
        for offset, ((owner, integer_value), scalar_value, filtered_value) in enumerate(
            zip(ordered, scalar, filtered, strict=True)
        ):
            record_sha256 = legacy._sha256(
                owner.get("record_sha256"), "owner record SHA-256"
            )
            source_index = legacy._integer(
                owner.get("source_sample_index"), "owner source index"
            )
            reference_key = (record_sha256, source_index)
            destination = references[(interval_id, fdsn)]
            if reference_key in destination:
                raise NativePassbandError("EXP-0014 reference sample repeats")
            source_timestamp = legacy._utc_nanos(
                owner.get("source_timestamp_utc"), "owner source timestamp"
            )
            destination[reference_key] = ReferenceSample(
                raw_value=float(integer_value),
                scalar_value=float(scalar_value),
                filtered_value=float(filtered_value),
                source_timestamp=source_timestamp,
                archive_record_ordinal=legacy._integer(
                    owner.get("archive_record_ordinal"), "owner ordinal"
                ),
                timing_precision_basis=legacy._string(
                    owner.get("timing_precision_basis"), "owner timing basis"
                ),
                timing_quantum_nanos=legacy._integer(
                    owner.get("timing_quantum_nanos"), "owner timing quantum"
                ),
                segment_index=segment_index,
                segment_sample_offset=offset,
                valid=(
                    offset >= WARMUP_SAMPLES
                    and interval_bounds[interval_id][0]
                    <= source_timestamp
                    < interval_bounds[interval_id][1]
                ),
                sensitivity_value=sensitivity_value,
                sensitivity_frequency_hz=sensitivity_frequency,
                physical_unit=physical_unit,
            )
            owner_hash_rows.append(
                [
                    record_sha256,
                    source_index,
                    source_timestamp,
                    offset,
                    integer_value,
                ]
            )
        segment_sha256 = record._domain_hash(
            reference_segment_hash_domain,
            [
                station_id,
                interval_id,
                fdsn,
                segment_index,
                metadata_epoch_sha256,
                sensitivity_value,
                sensitivity_frequency,
                physical_unit,
                owner_hash_rows,
                scalar.tolist(),
                filtered.tolist(),
            ],
        )
        segment_summaries.append(
            {
                "station_id": station_id,
                "interval_id": interval_id,
                "fdsn": fdsn,
                "segment_index": segment_index,
                "samples": len(ordered),
                "metadata_epoch_sha256": metadata_epoch_sha256,
                "sensitivity_value": sensitivity_value,
                "sensitivity_frequency_hz": sensitivity_frequency,
                "physical_unit": physical_unit,
                "reference_segment_sha256": segment_sha256,
            }
        )
    stationxml_rows = [
        [station_id, stationxml_sha256[station_id]]
        for station_id in sorted(stationxml_sha256)
    ]
    freeze_sha256 = record._domain_hash(
        reference_freeze_hash_domain,
        [
            admitted_sha256,
            plan["record_rows_sha256"],
            stationxml_rows,
            frame_topology_rows,
            segment_summaries,
        ],
    )
    freeze: JsonObject = {
        "identity": reference_freeze_identity,
        "sha256": freeze_sha256,
        "admitted_integer_artifact_sha256": admitted_sha256,
        "stationxml_snapshot_sha256_by_station": dict(
            sorted(stationxml_sha256.items())
        ),
        "frame_topology_count": len(frame_topology_rows),
        "reference_segments": segment_summaries,
        "reference_topology_scalar_and_filter_outputs_frozen": True,
        "frozen_before_candidate_open": True,
        "candidate_file_opened_before_freeze": False,
        "independent_private_raw_decode_performed": False,
    }
    return dict(references), freeze


def _combine_exp0014_streams(
    admitted: JsonObject, candidate: JsonObject
) -> list[JsonObject]:
    admitted_streams = legacy._array(admitted.get("streams"), "admitted streams")
    candidate_streams = legacy._array(candidate.get("streams"), "candidate streams")
    if len(admitted_streams) != len(candidate_streams):
        raise NativePassbandError("EXP-0014 admitted/candidate stream counts disagree")
    combined_streams: list[JsonObject] = []
    candidate_by_fdsn: dict[str, JsonObject] = {}
    for value in candidate_streams:
        stream = legacy._object(value, "candidate stream")
        legacy._require_exact_fields(
            stream,
            {"station_id", "fdsn", "physical_unit", "frames", "valid_samples"},
            "candidate stream",
        )
        fdsn = legacy._string(stream.get("fdsn"), "candidate FDSN")
        if fdsn in candidate_by_fdsn:
            raise NativePassbandError("EXP-0014 candidate repeats a stream")
        candidate_by_fdsn[fdsn] = stream
    for admitted_value in admitted_streams:
        admitted_stream = legacy._object(admitted_value, "admitted stream")
        fdsn = legacy._string(admitted_stream.get("fdsn"), "admitted FDSN")
        matched_candidate_stream = candidate_by_fdsn.pop(fdsn, None)
        if matched_candidate_stream is None or any(
            matched_candidate_stream.get(field) != admitted_stream.get(field)
            for field in ("station_id", "fdsn", "physical_unit", "valid_samples")
        ):
            raise NativePassbandError(
                "EXP-0014 admitted/candidate stream identity differs"
            )
        admitted_frames = legacy._array(
            admitted_stream.get("frames"), "admitted frames"
        )
        candidate_frames = legacy._array(
            matched_candidate_stream.get("frames"), "candidate frames"
        )
        if len(admitted_frames) != len(candidate_frames):
            raise NativePassbandError(
                "EXP-0014 admitted/candidate frame counts disagree"
            )
        frames: list[JsonObject] = []
        for admitted_frame_value, candidate_frame_value in zip(
            admitted_frames, candidate_frames, strict=True
        ):
            admitted_frame = legacy._object(admitted_frame_value, "admitted frame")
            candidate_frame = legacy._object(candidate_frame_value, "candidate frame")
            legacy._require_exact_fields(
                candidate_frame,
                {
                    "frame_ordinal",
                    "frame_topology_sha256",
                    "emission_reason",
                    "component_eligibility",
                    "component_quality_reasons",
                    "health",
                    "passband",
                    "passband_basis",
                    "scalar_values",
                    "filtered_values",
                },
                "candidate frame",
            )
            if any(
                candidate_frame.get(field) != admitted_frame.get(field)
                for field in ("frame_ordinal", "frame_topology_sha256")
            ):
                raise NativePassbandError("EXP-0014 candidate frame topology differs")
            scalar = _number_array(
                candidate_frame.get("scalar_values"), "scalar values"
            )
            filtered = _number_array(
                candidate_frame.get("filtered_values"), "filtered values"
            )
            admitted_count = len(
                legacy._array(
                    admitted_frame.get("admitted_integer_values"), "admitted integers"
                )
            )
            if scalar.size != admitted_count or filtered.size != admitted_count:
                raise NativePassbandError(
                    "EXP-0014 candidate frame values are misaligned"
                )
            frames.append(
                {
                    "interval_id": admitted_frame["interval_id"],
                    "window_index": admitted_frame["window_index"],
                    "window_start_utc": admitted_frame["window_start_utc"],
                    "window_end_exclusive_utc": admitted_frame[
                        "window_end_exclusive_utc"
                    ],
                    "emission_reason": candidate_frame["emission_reason"],
                    "component_eligibility": candidate_frame["component_eligibility"],
                    "component_quality_reasons": candidate_frame[
                        "component_quality_reasons"
                    ],
                    "health": candidate_frame["health"],
                    "passband": candidate_frame["passband"],
                    "passband_basis": candidate_frame["passband_basis"],
                    "owner_runs": admitted_frame["owner_runs"],
                    "comparison_ranges": admitted_frame["comparison_ranges"],
                    "scalar_values": candidate_frame["scalar_values"],
                    "filtered_values": candidate_frame["filtered_values"],
                }
            )
        combined_streams.append(
            {
                "station_id": admitted_stream["station_id"],
                "fdsn": fdsn,
                "physical_unit": admitted_stream["physical_unit"],
                "frames": frames,
                "valid_samples": admitted_stream["valid_samples"],
            }
        )
    if candidate_by_fdsn:
        raise NativePassbandError("EXP-0014 candidate adds an unregistered stream")
    return combined_streams


def _validate_production(
    production: JsonObject,
    configuration_sha256: str,
    plan_sha256: str,
    plan: JsonObject,
    spec: NativePassbandSpec = EXP0012_SPEC,
) -> None:
    production_fields = {
        "schema_version",
        "exporter_identity",
        "evidence_class",
        "qualification",
        spec.registration_field,
        "configuration_sha256",
        "plan_sha256",
        "plan_record_rows_sha256",
        "corpus",
        "native_sample_rate_hz",
        "high_pass_hz",
        "low_pass_hz",
        "order_per_section",
        "warmup_samples",
        "lookahead_samples",
        "response_removed",
        "resampled",
        "orientation_applied",
        "streams",
        "claim_limits",
        "deterministic_summary_sha256",
    }
    legacy._require_exact_fields(
        production,
        production_fields,
        f"{spec.experiment_id} production export",
    )
    if (
        production.get("schema_version") != spec.production_schema
        or production.get("exporter_identity") != spec.production_identity
        or production.get("evidence_class") != EVIDENCE_CLASS
        or production.get(spec.registration_field) != spec.registration_sha256
        or production.get("configuration_sha256") != configuration_sha256
        or production.get("plan_sha256") != plan_sha256
        or production.get("plan_record_rows_sha256") != plan.get("record_rows_sha256")
        or production.get("native_sample_rate_hz") != 100
        or production.get("high_pass_hz") != HIGH_PASS_HZ
        or production.get("low_pass_hz") != LOW_PASS_HZ
        or production.get("order_per_section") != FILTER_ORDER
        or production.get("warmup_samples") != WARMUP_SAMPLES
        or production.get("lookahead_samples") != 0
        or production.get("response_removed") is not False
        or production.get("resampled") is not False
        or production.get("orientation_applied") is not False
    ):
        raise NativePassbandError(
            f"{spec.experiment_id} production lineage or representation changed"
        )
    claims = legacy._object(production.get("claim_limits"), "production claims")
    claim_fields = {
        "raw_provider_values_retained",
        "derived_scalar_and_passband_values_retained",
        "public_redistribution_authorized",
        "response_removed",
        "broadband_physical_accuracy",
        "detector_threshold_tuning",
        "detector_or_picker_selection",
        "protected_comparison",
        "captured_or_modeled_latency",
        "warning_time",
        "warning_capability",
        "operational_qualification",
    }
    if spec is EXP0013_SPEC:
        claim_fields.update(
            {"acceleration_velocity_equivalence", "cross_unit_amplitude_comparison"}
        )
    legacy._require_exact_fields(claims, claim_fields, "production claims")
    if claims.get("derived_scalar_and_passband_values_retained") is not True or any(
        claims.get(name) is not False
        for name in claims
        if name != "derived_scalar_and_passband_values_retained"
    ):
        raise NativePassbandError(
            f"{spec.experiment_id} production claim boundary expanded"
        )
    corpus = legacy._object(production.get("corpus"), "production corpus")
    legacy._require_exact_fields(
        corpus,
        {
            "provider_id",
            "archive_endpoint_id",
            "source_terms_id",
            "acquisition_receipt_schema",
            "acquisition_receipt_sha256",
            "manifest_sha256",
            "plan_id",
            "object_payloads_retained",
            "payloads_public_redistribution_authorized",
        },
        "production corpus",
    )
    if (
        corpus.get("provider_id") != "scedc-pds"
        or corpus.get("archive_endpoint_id") != "scedc-pds"
        or corpus.get("source_terms_id") != "scedc-aws-direct-grant/2026-08-16"
        or corpus.get("acquisition_receipt_sha256") != RECEIPT_SHA256
        or corpus.get("object_payloads_retained") is not True
        or corpus.get("payloads_public_redistribution_authorized") is not False
    ):
        raise NativePassbandError(
            f"{spec.experiment_id} production corpus lineage changed"
        )
    legacy._sha256(corpus.get("manifest_sha256"), "production manifest SHA-256")
    legacy._string(corpus.get("plan_id"), "production corpus plan id")
    legacy._sha256(
        production.get("deterministic_summary_sha256"), "production summary SHA-256"
    )


def _numerical_verdict(metrics: dict[str, JsonObject]) -> str:
    verdicts = {
        legacy._string(metric.get("verdict"), "stream verdict")
        for metric in metrics.values()
    }
    if "fail" in verdicts:
        return "fail"
    if verdicts == {"pass"} and len(metrics) == 2:
        return "pass"
    return "insufficient_evidence"


def _require_evaluator_output_parent(
    production_path: Path, diagnostic_directory: Path, output_path: Path
) -> None:
    parent = production_path.parent
    if diagnostic_directory.parent != parent or output_path.parent != parent:
        raise NativePassbandError("EXP-0012 outputs must share one fresh parent")
    if not production_path.is_file():
        raise NativePassbandError("EXP-0012 production export is not a regular file")
    entries = list(parent.iterdir())
    if entries != [production_path]:
        raise NativePassbandError(
            "EXP-0012 evaluator parent must contain only the production export"
        )


def _evaluate_exp0014_run(args: argparse.Namespace) -> JsonObject:
    """Evaluate the admitted boundary while never reopening private waveforms."""
    object_root = legacy._absolute_argument_path(args.object_root, "object root")
    receipt_path = legacy._absolute_argument_path(args.receipt, "receipt")
    configuration_path = legacy._absolute_argument_path(
        args.configuration, "configuration"
    )
    registration_path = legacy._absolute_argument_path(
        args.registration, "EXP-0014 registration"
    )
    review_criteria_path = legacy._absolute_argument_path(
        args.review_criteria, "EXP-0014 review criteria"
    )
    if not args.profile_preflight or not args.profile_preflight_sha256:
        raise NativePassbandError(
            "EXP-0014 evaluation requires its profile preflight and SHA-256"
        )
    profile_preflight_path = legacy._absolute_argument_path(
        args.profile_preflight, "EXP-0014 profile preflight"
    )
    plan_path = legacy._absolute_argument_path(args.plan, "EXP-0014 plan")
    manifest_path = legacy._absolute_argument_path(
        args.production_export, "EXP-0014 production manifest"
    )
    diagnostic_directory = legacy._absolute_argument_path(
        args.diagnostic_directory, "EXP-0014 diagnostics"
    )
    output_path = legacy._absolute_argument_path(args.output, "EXP-0014 output")
    for path, label in (
        (object_root, "object root"),
        (receipt_path, "receipt"),
        (profile_preflight_path, "EXP-0014 profile preflight"),
        (plan_path, "EXP-0014 plan"),
        (manifest_path, "EXP-0014 production manifest"),
    ):
        legacy._require_private_path(path, label, existing=True)
    legacy._require_private_path(output_path, "EXP-0014 output", existing=False)
    legacy._require_private_path(
        diagnostic_directory, "EXP-0014 diagnostics", existing=False
    )
    if output_path.exists() or diagnostic_directory.exists():
        raise NativePassbandError("EXP-0014 outputs must be new and no-clobber")
    _require_exp0014_evaluator_parent(
        profile_preflight_path,
        plan_path,
        manifest_path,
        diagnostic_directory,
        output_path,
    )
    if args.registration_sha256 != EXP0014_REGISTRATION_SHA256:
        raise NativePassbandError("EXP-0014 registration hash is not frozen")
    _require_registered_corpus_hashes(args.receipt_sha256, args.configuration_sha256)
    if args.review_criteria_sha256 != REVIEW_CRITERIA_SHA256:
        raise NativePassbandError("EXP-0014 review-criteria hash is not frozen")
    profile_preflight_sha256 = legacy._sha256(
        args.profile_preflight_sha256, "profile preflight SHA-256"
    )

    # Identity and value-free documents may be opened before the admitted
    # reference input. Neither sidecar containing candidate values is touched.
    receipt = legacy._read_bound_json(receipt_path, args.receipt_sha256, "receipt")
    configuration = legacy._read_bound_json(
        configuration_path, args.configuration_sha256, "configuration"
    )
    registration = legacy._read_bound_json(
        registration_path, args.registration_sha256, "EXP-0014 registration"
    )
    review_criteria = legacy._read_bound_json(
        review_criteria_path, args.review_criteria_sha256, "EXP-0014 review criteria"
    )
    profile_preflight = legacy._read_bound_json(
        profile_preflight_path,
        profile_preflight_sha256,
        "EXP-0014 profile preflight",
    )
    plan = legacy._read_bound_json(plan_path, args.plan_sha256, "EXP-0014 plan")
    manifest = legacy._read_bound_json(
        manifest_path,
        args.production_export_sha256,
        "EXP-0014 production manifest",
    )
    validate_registration(registration, EXP0014_SPEC)
    review = _validate_review_criteria(review_criteria)
    _validate_exp0014_profile_preflight(
        profile_preflight,
        preflight_sha256=profile_preflight_sha256,
        configuration_sha256=args.configuration_sha256,
        receipt_sha256=args.receipt_sha256,
    )
    plan_rows = _validate_exp0014_plan_document(
        plan,
        configuration,
        args.configuration_sha256,
        args.receipt_sha256,
        profile_preflight,
        profile_preflight_sha256,
    )
    file_descriptors = _validate_exp0014_manifest(
        manifest,
        configuration=configuration,
        configuration_sha256=args.configuration_sha256,
        receipt_sha256=args.receipt_sha256,
        profile_preflight_sha256=profile_preflight_sha256,
        plan_sha256=args.plan_sha256,
        plan=plan,
    )

    production_directory = manifest_path.parent
    admitted_path = production_directory / "admitted-integers.json"
    candidate_path = production_directory / "candidate-values.json"
    admitted, admitted_sha256, admitted_bytes = _read_exp0014_sidecar(
        admitted_path,
        file_descriptors["admitted-integers.json"],
        "EXP-0014 admitted integers",
    )
    _validate_exp0014_sidecar_core(
        admitted,
        admitted=True,
        configuration_sha256=args.configuration_sha256,
        profile_preflight_sha256=profile_preflight_sha256,
        plan_sha256=args.plan_sha256,
        plan=plan,
    )

    # This is the independent reference phase. Only admitted integer values,
    # exact StationXML, and the value-free plan are in scope. The candidate
    # path has not been opened or hashed at this point.
    inventories = _read_inventories(object_root, receipt, configuration)
    references, reference_freeze = _build_exp0014_references(
        admitted, admitted_sha256, plan, configuration, inventories
    )

    # The reference topology, scalar values, and filter outputs are immutable
    # and hash-bound before this first candidate-value read.
    candidate, candidate_sha256, candidate_bytes = _read_exp0014_sidecar(
        candidate_path,
        file_descriptors["candidate-values.json"],
        "EXP-0014 candidate values",
    )
    _validate_exp0014_sidecar_core(
        candidate,
        admitted=False,
        configuration_sha256=args.configuration_sha256,
        profile_preflight_sha256=profile_preflight_sha256,
        plan_sha256=args.plan_sha256,
        plan=plan,
    )
    combined_streams = _combine_exp0014_streams(admitted, candidate)
    interval_bounds = _configured_interval_bounds(configuration)
    metrics: dict[str, JsonObject] = {}
    comparisons: dict[str, StreamComparison] = {}
    for stream in combined_streams:
        metric, comparison = _compare_stream(
            stream, references, interval_bounds, EXP0014_SPEC
        )
        if comparison.fdsn in metrics:
            raise NativePassbandError("EXP-0014 candidate repeats a stream")
        metrics[comparison.fdsn] = metric
        comparisons[comparison.fdsn] = comparison
    if set(metrics) != set(REGISTERED_STREAMS.values()):
        raise NativePassbandError("EXP-0014 candidate omits a registered stream")
    numerical_verdict = _numerical_verdict(metrics)

    preflight_bytes = profile_preflight_path.stat().st_size
    plan_bytes = plan_path.stat().st_size
    manifest_bytes = manifest_path.stat().st_size
    production_bytes = manifest_bytes + admitted_bytes + candidate_bytes
    committed_before_diagnostics = preflight_bytes + plan_bytes + production_bytes
    diagnostics = _write_review_aids(
        diagnostic_directory,
        comparisons,
        review,
        configuration,
        MAX_PRIVATE_ARTIFACT_BYTES - committed_before_diagnostics,
        EXP0014_SPEC,
    )
    required_review_selection = legacy._string(
        diagnostics.get("required_selection_status"), "review selection status"
    )
    physical_review_status = (
        "pending_human_review"
        if required_review_selection == "available"
        else "insufficient_evidence_missing_review_class"
    )
    scientific_gate_c1 = (
        "fail_stage_two_numerical_threshold"
        if numerical_verdict == "fail"
        else "insufficient_evidence_stage_two_numerical_or_sample_floor"
        if numerical_verdict == "insufficient_evidence"
        else "insufficient_evidence_missing_review_class"
        if required_review_selection != "available"
        else "insufficient_evidence_pending_physical_review"
    )
    claim_limits: JsonObject = {
        "universal_miniseed_equivalence": False,
        "response_removal": False,
        "broadband_physical_accuracy": False,
        "acceleration_velocity_equivalence": False,
        "cross_unit_amplitude_comparison": False,
        "detector_threshold_tuning": False,
        "detector_or_picker_selection": False,
        "protected_comparison": False,
        "captured_or_modeled_latency": False,
        "warning_time": False,
        "warning_capability": False,
        "operational_qualification": False,
        "official_alert_equivalence": False,
    }
    result: JsonObject = {
        "schema_version": EXP0014_RESULT_SCHEMA,
        "evaluator_identity": EXP0014_EVALUATOR_IDENTITY,
        "evidence_class": EVIDENCE_CLASS,
        "qualification": (
            "registered profile-qualified admitted-sample same-unit comparison; "
            "not universal decode equivalence, response removal, detector accuracy, "
            "latency, warning, protected, or operational qualification"
        ),
        "input_sha256": {
            "receipt": args.receipt_sha256,
            "configuration": args.configuration_sha256,
            "exp0014_registration": args.registration_sha256,
            "review_criteria": args.review_criteria_sha256,
            "profile_preflight": profile_preflight_sha256,
            "value_free_plan": args.plan_sha256,
            "production_manifest": args.production_export_sha256,
            "admitted_integer_reference_input": admitted_sha256,
            "candidate_values": candidate_sha256,
        },
        "runtime": {
            "python": platform.python_version(),
            "numpy": np.__version__,
            "scipy": scipy.__version__,
            "obspy": obspy.__version__,
            "platform": platform.platform(),
            "network_access_used": False,
        },
        "record_plan": {
            "record_rows": len(plan_rows),
            "record_rows_sha256": plan["record_rows_sha256"],
            "candidate_valid_samples_by_stream": plan[
                "candidate_valid_samples_by_stream"
            ],
            "profile_rows_sha256": plan["profile_rows_sha256"],
            "profile_classification_before_amplitudes": True,
            "qualified_header_preflight_and_full_decode_topology_equal": True,
            "waveform_amplitudes_used_to_build_plan": False,
            "evaluator_reopened_waveform_payloads": False,
        },
        "reference_freeze": reference_freeze,
        "reference_order": {
            "admitted_integers_opened_before_stationxml_reference": True,
            (
                "reference_topology_scalar_and_filter_outputs_hashed_before_"
                "candidate_open"
            ): True,
            "candidate_file_contains_no_reference_input": True,
            "independent_private_raw_decode_performed": False,
            "full_private_raw_decode_count": 1,
        },
        "filter_contract": {
            "identity": "scipy.signal.butter+sosfilt/1.18.0",
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "high_pass_order": FILTER_ORDER,
            "high_pass_hz": HIGH_PASS_HZ,
            "low_pass_order": FILTER_ORDER,
            "low_pass_hz": LOW_PASS_HZ,
            "warmup_samples": WARMUP_SAMPLES,
            "lookahead_samples": 0,
            "response_removed": False,
            "resampled": False,
            "orientation_applied": False,
        },
        "typed_unit_contract": dict(sorted(EXP0014_SPEC.registered_units.items())),
        "cross_unit_numerical_comparison": False,
        "profile_coverage": {
            "observed_profile_counts": profile_preflight["observed_profile_counts"],
            "all_observed_records_qualified": True,
            "unqualified_profile_count": 0,
        },
        "natural_record_comparisons": metrics,
        "reference_warning_counts": {},
        "review_selection": diagnostics,
        "stage_two_numerical_verdict": numerical_verdict,
        "physical_review_status": physical_review_status,
        "scientific_gate_c1": scientific_gate_c1,
        "detector_or_picker_selection_authorized": False,
        "claim_limits": claim_limits,
    }
    result["deterministic_summary_sha256"] = record._domain_hash(
        EXP0014_SPEC.result_hash_domain, result
    )
    encoded = _encoded_json(result)
    total = (
        committed_before_diagnostics
        + len(encoded)
        + legacy._integer(diagnostics.get("total_bytes"), "diagnostic bytes")
    )
    if total > MAX_PRIVATE_ARTIFACT_BYTES:
        shutil.rmtree(diagnostic_directory, ignore_errors=True)
        raise NativePassbandError("EXP-0014 private artifact cap exceeded")
    try:
        legacy._atomic_write_new(output_path, encoded)
    except BaseException:
        shutil.rmtree(diagnostic_directory, ignore_errors=True)
        raise
    return result


def evaluate_run(
    args: argparse.Namespace, spec: NativePassbandSpec = EXP0012_SPEC
) -> JsonObject:
    """Run one exact-bound fresh native-passband comparison."""
    if spec is EXP0014_SPEC:
        return _evaluate_exp0014_run(args)
    object_root = legacy._absolute_argument_path(args.object_root, "object root")
    receipt_path = legacy._absolute_argument_path(args.receipt, "receipt")
    configuration_path = legacy._absolute_argument_path(
        args.configuration, "configuration"
    )
    registration_path = legacy._absolute_argument_path(
        args.registration, f"{spec.experiment_id} registration"
    )
    review_criteria_path = legacy._absolute_argument_path(
        args.review_criteria, f"{spec.experiment_id} review criteria"
    )
    plan_path = legacy._absolute_argument_path(args.plan, f"{spec.experiment_id} plan")
    production_path = legacy._absolute_argument_path(
        args.production_export, f"{spec.experiment_id} production export"
    )
    output_path = legacy._absolute_argument_path(
        args.output, f"{spec.experiment_id} output"
    )
    diagnostic_directory = legacy._absolute_argument_path(
        args.diagnostic_directory, f"{spec.experiment_id} diagnostics"
    )
    for path, label in (
        (object_root, "object root"),
        (receipt_path, "receipt"),
        (plan_path, f"{spec.experiment_id} plan"),
        (production_path, f"{spec.experiment_id} production export"),
    ):
        legacy._require_private_path(path, label, existing=True)
    legacy._require_private_path(
        output_path, f"{spec.experiment_id} output", existing=False
    )
    legacy._require_private_path(
        diagnostic_directory, f"{spec.experiment_id} diagnostics", existing=False
    )
    if output_path.exists() or diagnostic_directory.exists():
        raise NativePassbandError("EXP-0012 outputs must be new and no-clobber")
    _require_evaluator_output_parent(production_path, diagnostic_directory, output_path)
    if args.registration_sha256 != spec.registration_sha256:
        raise NativePassbandError(
            f"{spec.experiment_id} registration hash is not frozen"
        )
    _require_registered_corpus_hashes(args.receipt_sha256, args.configuration_sha256)
    if args.review_criteria_sha256 != REVIEW_CRITERIA_SHA256:
        raise NativePassbandError("EXP-0012 review-criteria hash is not frozen")
    receipt = legacy._read_bound_json(receipt_path, args.receipt_sha256, "receipt")
    configuration = legacy._read_bound_json(
        configuration_path, args.configuration_sha256, "configuration"
    )
    registration = legacy._read_bound_json(
        registration_path,
        args.registration_sha256,
        f"{spec.experiment_id} registration",
    )
    review_criteria = legacy._read_bound_json(
        review_criteria_path,
        args.review_criteria_sha256,
        "EXP-0012 review criteria",
    )
    plan = legacy._read_bound_json(
        plan_path, args.plan_sha256, f"{spec.experiment_id} plan"
    )
    production = legacy._read_bound_json(
        production_path,
        args.production_export_sha256,
        f"{spec.experiment_id} production export",
    )
    validate_registration(registration, spec)
    review = _validate_review_criteria(review_criteria)
    rebuilt_plan, bindings = _build_plan(
        object_root,
        receipt,
        configuration,
        args.configuration_sha256,
        registration,
        spec,
    )
    if plan != rebuilt_plan:
        raise NativePassbandError(
            "EXP-0012 plan changed between planning and evaluation"
        )
    _validate_production(
        production, args.configuration_sha256, args.plan_sha256, plan, spec
    )
    inventories = _read_inventories(object_root, receipt, configuration)
    references: dict[tuple[str, str], dict[tuple[str, int], ReferenceSample]] = {}
    warning_counts: Counter[str] = Counter()
    for binding in bindings:
        reference, warnings = _decode_reference(
            binding, inventories[binding.station_id], spec
        )
        references[(binding.interval_id, binding.fdsn)] = reference
        warning_counts.update(warnings)
    interval_bounds = {
        legacy._string(interval.get("interval_id"), "interval id"): (
            legacy._integer(interval.get("start_unix_nanos"), "interval start"),
            legacy._integer(interval.get("end_exclusive_unix_nanos"), "interval end"),
        )
        for interval in (
            legacy._object(value, "interval")
            for value in legacy._array(configuration.get("intervals"), "intervals")
        )
    }
    metrics: dict[str, JsonObject] = {}
    comparisons: dict[str, StreamComparison] = {}
    for stream_value in legacy._array(production.get("streams"), "production streams"):
        stream = legacy._object(stream_value, "production stream")
        metric, comparison = _compare_stream(stream, references, interval_bounds, spec)
        if comparison.fdsn in metrics:
            raise NativePassbandError("production repeats an EXP-0012 stream")
        metrics[comparison.fdsn] = metric
        comparisons[comparison.fdsn] = comparison
    if set(metrics) != set(REGISTERED_STREAMS.values()):
        raise NativePassbandError("production omits one registered EXP-0012 stream")
    numerical_verdict = _numerical_verdict(metrics)
    # Review aids are generated in the same sole evaluator invocation. Their
    # human morphology/continuity disposition remains pending until inspected.
    plan_bytes = plan_path.stat().st_size
    production_bytes = production_path.stat().st_size
    diagnostics = _write_review_aids(
        diagnostic_directory,
        comparisons,
        review,
        configuration,
        MAX_PRIVATE_ARTIFACT_BYTES - plan_bytes - production_bytes,
        spec,
    )
    required_review_selection = legacy._string(
        diagnostics.get("required_selection_status"), "review selection status"
    )
    physical_review_status = (
        "pending_human_review"
        if required_review_selection == "available"
        else "insufficient_evidence_missing_review_class"
    )
    scientific_gate_c1 = (
        "fail_stage_two_numerical_threshold"
        if numerical_verdict == "fail"
        else "insufficient_evidence_stage_two_numerical_or_sample_floor"
        if numerical_verdict == "insufficient_evidence"
        else "insufficient_evidence_missing_review_class"
        if required_review_selection != "available"
        else "insufficient_evidence_pending_physical_review"
    )
    claim_limits: JsonObject = {
        "response_removal": False,
        "broadband_physical_accuracy": False,
        "detector_threshold_tuning": False,
        "detector_or_picker_selection": False,
        "protected_comparison": False,
        "captured_or_modeled_latency": False,
        "warning_time": False,
        "warning_capability": False,
        "operational_qualification": False,
        "official_alert_equivalence": False,
    }
    if spec is EXP0013_SPEC:
        claim_limits["acceleration_velocity_equivalence"] = False
        claim_limits["cross_unit_amplitude_comparison"] = False
    result: JsonObject = {
        "schema_version": spec.result_schema,
        "evaluator_identity": spec.evaluator_identity,
        "evidence_class": EVIDENCE_CLASS,
        "qualification": (
            "registered native-rate scalar-sensitivity/passband comparison; not "
            "response removal, detector accuracy, latency, warning, protected, "
            "or operational qualification"
        ),
        "input_sha256": {
            "receipt": args.receipt_sha256,
            "configuration": args.configuration_sha256,
            spec.registration_field.removesuffix("_sha256"): args.registration_sha256,
            "review_criteria": args.review_criteria_sha256,
            "value_free_plan": args.plan_sha256,
            "production_export": args.production_export_sha256,
        },
        "runtime": {
            "python": platform.python_version(),
            "numpy": np.__version__,
            "scipy": scipy.__version__,
            "obspy": obspy.__version__,
            "platform": platform.platform(),
            "network_access_used": False,
        },
        "record_plan": {
            "record_rows": len(legacy._array(plan.get("record_rows"), "record rows")),
            "record_rows_sha256": plan["record_rows_sha256"],
            "candidate_valid_samples_by_stream": plan[
                "candidate_valid_samples_by_stream"
            ],
            "header_only_and_full_decode_topology_equal": True,
            "waveform_amplitudes_used_to_build_plan": False,
        },
        "filter_contract": {
            "identity": "scipy.signal.butter+sosfilt/1.18.0",
            "sample_rate_hz": SAMPLE_RATE_HZ,
            "high_pass_order": FILTER_ORDER,
            "high_pass_hz": HIGH_PASS_HZ,
            "low_pass_order": FILTER_ORDER,
            "low_pass_hz": LOW_PASS_HZ,
            "warmup_samples": WARMUP_SAMPLES,
            "response_removed": False,
            "resampled": False,
            "orientation_applied": False,
        },
        "natural_record_comparisons": metrics,
        "reference_warning_counts": dict(sorted(warning_counts.items())),
        "review_selection": diagnostics,
        "stage_two_numerical_verdict": numerical_verdict,
        "physical_review_status": physical_review_status,
        "scientific_gate_c1": scientific_gate_c1,
        "detector_or_picker_selection_authorized": False,
        "claim_limits": claim_limits,
    }
    if spec is EXP0013_SPEC:
        result["typed_unit_contract"] = dict(sorted(spec.registered_units.items()))
        result["cross_unit_numerical_comparison"] = False
    result["deterministic_summary_sha256"] = record._domain_hash(
        spec.result_hash_domain, result
    )
    encoded = _encoded_json(result)
    total = (
        plan_bytes
        + production_bytes
        + len(encoded)
        + legacy._integer(diagnostics.get("total_bytes"), "diagnostic bytes")
    )
    if total > MAX_PRIVATE_ARTIFACT_BYTES:
        shutil.rmtree(diagnostic_directory, ignore_errors=True)
        raise NativePassbandError(f"{spec.experiment_id} private artifact cap exceeded")
    try:
        legacy._atomic_write_new(output_path, encoded)
    except BaseException:
        shutil.rmtree(diagnostic_directory, ignore_errors=True)
        raise
    return result


def _trimmed_reference_rms(values: FloatArray) -> float:
    if values.size != REVIEW_WINDOW_SAMPLES or not np.isfinite(values).all():
        raise NativePassbandError("robust-RMS input is not one complete minute")
    ordered = np.sort(np.square(values))
    trim = math.floor(ordered.size * 0.05)
    retained = ordered[trim : ordered.size - trim]
    if retained.size == 0:
        raise NativePassbandError("robust-RMS trim removed every value")
    return float(np.sqrt(np.mean(retained)))


def _configured_interval_bounds(
    configuration: JsonObject,
) -> dict[str, tuple[int, int]]:
    return {
        legacy._string(interval.get("interval_id"), "interval id"): (
            legacy._integer(interval.get("start_unix_nanos"), "interval start"),
            legacy._integer(interval.get("end_exclusive_unix_nanos"), "interval end"),
        )
        for interval in (
            legacy._object(value, "interval")
            for value in legacy._array(configuration.get("intervals"), "intervals")
        )
    }


def _slice_sample_indices(
    comparison: StreamComparison, interval_id: str, start: int, end: int
) -> npt.NDArray[np.int64]:
    return np.asarray(
        [
            index
            for index, (candidate_interval, timestamp) in enumerate(
                zip(
                    comparison.all_interval_ids,
                    comparison.all_timestamps,
                    strict=True,
                )
            )
            if candidate_interval == interval_id and start <= int(timestamp) < end
        ],
        dtype=np.int64,
    )


def _select_review_slices(
    review: JsonObject,
    configuration: JsonObject,
    comparisons: dict[str, StreamComparison],
    spec: NativePassbandSpec = EXP0012_SPEC,
) -> JsonObject:
    """Select every frozen review slice without using implementation disagreement."""
    bounds = _configured_interval_bounds(configuration)
    non_catalog = {
        legacy._string(value, "non-catalog interval")
        for value in legacy._array(
            review.get("non_catalog_interval_ids"), "non-catalog intervals"
        )
    }
    contexts = [
        legacy._object(value, "catalog context")
        for value in legacy._array(review.get("catalog_contexts"), "catalog contexts")
    ]
    by_station: JsonObject = {}
    all_station_requirements_available = True
    for comparison in sorted(comparisons.values(), key=lambda item: item.station_id):
        buckets: dict[tuple[str, int], list[int]] = defaultdict(list)
        for index, (interval_id, timestamp, valid) in enumerate(
            zip(
                comparison.all_interval_ids,
                comparison.all_timestamps,
                comparison.all_valid,
                strict=True,
            )
        ):
            if valid and interval_id in non_catalog:
                minute = int(timestamp) - int(timestamp) % REVIEW_WINDOW_NANOS
                buckets[(interval_id, minute)].append(index)
        eligible_windows: list[JsonObject] = []
        for (interval_id, start), indices in buckets.items():
            indices.sort(key=lambda index: int(comparison.all_timestamps[index]))
            timestamps = comparison.all_timestamps[indices]
            expected = (
                start
                + np.arange(REVIEW_WINDOW_SAMPLES, dtype=np.int64) * SAMPLE_PERIOD_NANOS
            )
            if timestamps.size == REVIEW_WINDOW_SAMPLES and np.array_equal(
                timestamps, expected
            ):
                eligible_windows.append(
                    {
                        "interval_id": interval_id,
                        "start_unix_nanos": start,
                        "end_exclusive_unix_nanos": start + REVIEW_WINDOW_NANOS,
                        "trimmed_reference_output_rms": _trimmed_reference_rms(
                            comparison.all_reference[indices]
                        ),
                        "eligible_samples": REVIEW_WINDOW_SAMPLES,
                        "availability": "available",
                    }
                )
        eligible_windows.sort(
            key=lambda item: (
                legacy._number(item["trimmed_reference_output_rms"], "trimmed RMS"),
                legacy._integer(item["start_unix_nanos"], "window start"),
            )
        )
        selections: list[JsonObject] = []
        quiet: JsonObject | None = None
        noisy: JsonObject | None = None
        if eligible_windows:
            quiet = {"kind": "quiet", **eligible_windows[0]}
            noisy = {"kind": "noisy", **eligible_windows[-1]}
            selections.extend((quiet, noisy))
        catalog_selections: list[JsonObject] = []
        for ordinal, context in enumerate(contexts, start=1):
            interval_id = legacy._string(
                context.get("interval_id"), "catalog interval id"
            )
            if interval_id not in bounds:
                raise NativePassbandError("catalog context names an unknown interval")
            start, end = bounds[interval_id]
            sample_count = int(
                _slice_sample_indices(comparison, interval_id, start, end).size
            )
            selection: JsonObject = {
                "kind": "catalog_context",
                "ordinal": ordinal,
                "interval_id": interval_id,
                "event_id": legacy._string(context.get("event_id"), "event id"),
                "origin_utc": legacy._string(
                    context.get("origin_utc"), "catalog origin"
                ),
                "magnitude": legacy._number(
                    context.get("magnitude"), "catalog magnitude"
                ),
                "distance_km": legacy._number(
                    legacy._object(
                        context.get("distance_km_by_station"), "catalog distances"
                    ).get(comparison.station_id),
                    "catalog distance",
                ),
                "start_unix_nanos": start,
                "end_exclusive_unix_nanos": end,
                "observed_samples": sample_count,
                "availability": "available" if sample_count else "unavailable",
                "catalog_supplies_phase_truth": False,
            }
            catalog_selections.append(selection)
            selections.append(selection)
        continuity_selections: list[JsonObject] = []
        reset_frames = [
            frame
            for frame in comparison.review_frames
            if legacy._object(frame.get("continuity"), "continuity").get("state")
            in {"first_observed", "reset"}
        ]
        reset_frames.sort(
            key=lambda frame: legacy._integer(
                frame.get("window_start_unix_nanos"), "reset start"
            )
        )
        for ordinal, frame in enumerate(reset_frames, start=1):
            interval_id = legacy._string(frame.get("interval_id"), "reset interval")
            start = legacy._integer(frame.get("window_start_unix_nanos"), "reset start")
            _, interval_end = bounds[interval_id]
            recovery = min(
                (
                    int(timestamp)
                    for candidate_interval, timestamp, valid in zip(
                        comparison.all_interval_ids,
                        comparison.all_timestamps,
                        comparison.all_valid,
                        strict=True,
                    )
                    if valid
                    and candidate_interval == interval_id
                    and timestamp >= start
                ),
                default=None,
            )
            review_end = min(
                interval_end,
                max(
                    start + REVIEW_WINDOW_NANOS,
                    recovery + REVIEW_WINDOW_NANOS if recovery is not None else start,
                ),
            )
            selection = {
                "kind": "continuity_reset",
                "ordinal": ordinal,
                "interval_id": interval_id,
                "continuity": frame["continuity"],
                "start_unix_nanos": start,
                "end_exclusive_unix_nanos": review_end,
                "first_post_warmup_recovery_unix_nanos": recovery,
                "availability": "available" if recovery is not None else "unavailable",
            }
            continuity_selections.append(selection)
            selections.append(selection)
        quiet_noisy_available = quiet is not None and noisy is not None
        catalog_available = len(catalog_selections) == 3 and all(
            item.get("availability") == "available" for item in catalog_selections
        )
        continuity_available = bool(continuity_selections) and all(
            item.get("availability") == "available" for item in continuity_selections
        )
        station_available = (
            quiet_noisy_available and catalog_available and continuity_available
        )
        all_station_requirements_available &= station_available
        station_selection: JsonObject = {
            "fdsn": comparison.fdsn,
            "quiet_noisy_selection_identity": (
                "lowest-highest-five-percent-trimmed-reference-output-rms/1"
            ),
            "eligible_quiet_noisy_windows": len(eligible_windows),
            "quiet": quiet,
            "noisy": noisy,
            "all_predeclared_catalog_contexts": catalog_selections,
            "continuity_resets": continuity_selections,
            "selections": selections,
            "quiet_noisy_status": (
                "available" if quiet_noisy_available else "insufficient_evidence"
            ),
            "catalog_context_status": (
                "available" if catalog_available else "insufficient_evidence"
            ),
            "continuity_status": (
                "available" if continuity_available else "insufficient_evidence"
            ),
        }
        if spec in (EXP0013_SPEC, EXP0014_SPEC, EXP0017_SPEC):
            station_selection["physical_unit"] = comparison.physical_unit
        by_station[comparison.station_id] = station_selection
    required_instruments = set(REGISTERED_STREAMS)
    instruments_available = set(by_station) == required_instruments
    required_status = (
        "available"
        if instruments_available and all_station_requirements_available
        else "insufficient_evidence"
    )
    return {
        "selection_identity": spec.review_selection_identity,
        "selection_uses_production_reference_disagreement": False,
        "by_station": by_station,
        "instrument_classes_status": (
            "available" if instruments_available else "insufficient_evidence"
        ),
        "required_selection_status": required_status,
        "required_morphologies": ["impulsive", "emergent"],
        "morphology_status": "pending_human_review",
        "catalog_supplies_phase_truth": False,
    }


def _frame_context_summary(
    comparison: StreamComparison,
    interval_id: str,
    start: int,
    end: int,
    spec: NativePassbandSpec = EXP0012_SPEC,
) -> JsonObject:
    frames = [
        frame
        for frame in comparison.review_frames
        if frame.get("interval_id") == interval_id
        and legacy._integer(frame.get("window_start_unix_nanos"), "frame start") < end
        and legacy._integer(frame.get("window_end_exclusive_unix_nanos"), "frame end")
        > start
    ]
    eligibility: Counter[str] = Counter()
    emission: Counter[str] = Counter()
    quality: Counter[str] = Counter()
    continuity: Counter[str] = Counter()
    station_health: Counter[str] = Counter()
    channel_health: Counter[str] = Counter()
    for frame in frames:
        eligibility[
            legacy._string(frame.get("component_eligibility"), "eligibility")
        ] += 1
        emission[legacy._string(frame.get("emission_reason"), "emission")] += 1
        quality.update(
            legacy._string(value, "quality reason")
            for value in legacy._array(
                frame.get("component_quality_reasons"), "quality reasons"
            )
        )
        continuity[
            legacy._string(
                legacy._object(frame.get("continuity"), "continuity").get("state"),
                "continuity state",
            )
        ] += 1
        health = legacy._object(frame.get("health"), "health")
        station_health[
            legacy._string(
                legacy._object(health.get("station_health"), "station health").get(
                    "level"
                ),
                "station health level",
            )
        ] += 1
        channel_health[
            legacy._string(
                legacy._object(health.get("channel"), "channel health").get("level"),
                "channel health level",
            )
        ] += 1
    return {
        "frames": len(frames),
        "component_eligibility_counts": dict(sorted(eligibility.items())),
        "emission_reason_counts": dict(sorted(emission.items())),
        "component_quality_reason_counts": dict(sorted(quality.items())),
        "continuity_state_counts": dict(sorted(continuity.items())),
        "station_health_level_counts": dict(sorted(station_health.items())),
        "channel_health_level_counts": dict(sorted(channel_health.items())),
        "frame_context_sha256": record._domain_hash(
            spec.review_context_hash_domain, frames
        ),
    }


def _write_review_plot(
    directory: Path,
    comparison: StreamComparison,
    selection: JsonObject,
    artifact_ordinal: int,
    spec: NativePassbandSpec = EXP0012_SPEC,
) -> JsonObject | None:
    import matplotlib.pyplot as plt

    interval_id = legacy._string(selection.get("interval_id"), "plot interval")
    start = legacy._integer(selection.get("start_unix_nanos"), "plot start")
    end = legacy._integer(selection.get("end_exclusive_unix_nanos"), "plot end")
    indices = _slice_sample_indices(comparison, interval_id, start, end)
    if indices.size == 0:
        return None
    selected = indices
    timestamps = comparison.all_timestamps[selected]
    seconds = (timestamps - start).astype(np.float64) / 1.0e9

    def broken(values: FloatArray) -> FloatArray:
        result = np.asarray(values[selected], dtype=np.float64).copy()
        if result.size > 1:
            result[1:][np.diff(timestamps) > SAMPLE_PERIOD_NANOS] = np.nan
        return result

    raw = broken(comparison.all_raw_values)
    scalar_a = broken(comparison.all_scalar_production)
    scalar_b = broken(comparison.all_scalar_reference)
    filtered_a = broken(comparison.all_production)
    filtered_b = broken(comparison.all_reference)
    residual = filtered_a - filtered_b
    validity = comparison.all_valid[selected].astype(np.float64)
    figure, axes = plt.subplots(5, 1, figsize=(12, 11), sharex=True)
    axes[0].plot(seconds, raw, linewidth=0.55, color="#4c566a")
    axes[0].set_ylabel("raw counts")
    axes[1].plot(seconds, scalar_a, linewidth=0.7, label="series A")
    axes[1].plot(seconds, scalar_b, linewidth=0.6, alpha=0.8, label="series B")
    axes[1].set_ylabel("sensitivity scalar")
    axes[1].legend(loc="upper right")
    axes[2].plot(seconds, filtered_a, linewidth=0.7, label="series A")
    axes[2].plot(seconds, filtered_b, linewidth=0.6, alpha=0.8, label="series B")
    axes[2].set_ylabel("causal passband")
    axes[2].legend(loc="upper right")
    axes[3].plot(seconds, residual, linewidth=0.65, color="#bf616a")
    axes[3].set_ylabel("A minus B")
    axes[4].step(seconds, validity, linewidth=0.65, where="post")
    axes[4].set_ylabel("eligible")
    axes[4].set_ylim(-0.05, 1.05)
    axes[4].set_xlabel("seconds from selected native timestamp")
    kind = legacy._string(selection.get("kind"), "plot kind")
    valid_samples = int(np.count_nonzero(comparison.all_valid[indices]))
    sensitivity_values = sorted(
        {float(value) for value in comparison.all_sensitivity_values[indices]}
    )
    sensitivity_frequencies = sorted(
        {float(value) for value in comparison.all_sensitivity_frequencies_hz[indices]}
    )
    context = _frame_context_summary(comparison, interval_id, start, end, spec)
    title = (
        "Typed native-passband blinded review"
        if spec in (EXP0013_SPEC, EXP0014_SPEC, EXP0017_SPEC)
        else "Native-passband blinded review"
    )
    figure.suptitle(f"{title} — {comparison.fdsn} — {kind}")
    figure.text(
        0.01,
        0.005,
        (
            f"response_removed=false; native timestamps; valid={valid_samples}/"
            f"{indices.size}; sensitivity={sensitivity_values}; "
            f"anchor_hz={sensitivity_frequencies}; health="
            f"{context['station_health_level_counts']}"
        ),
        fontsize=7,
    )
    figure.tight_layout(rect=(0.0, 0.025, 1.0, 0.97))
    safe_fdsn = comparison.fdsn.replace(".", "_").replace("--", "empty")
    name = f"{artifact_ordinal:03d}-{safe_fdsn}-{kind}.png"
    path = directory / name
    figure.savefig(path, dpi=120)
    plt.close(figure)
    payload = path.read_bytes()
    return {
        "kind": kind,
        "station_id": comparison.station_id,
        "fdsn": comparison.fdsn,
        "interval_id": interval_id,
        "start_unix_nanos": start,
        "end_exclusive_unix_nanos": end,
        "source_samples": int(indices.size),
        "valid_samples": valid_samples,
        "sensitivity_values": sensitivity_values,
        "sensitivity_frequencies_hz": sensitivity_frequencies,
        "input_unit": comparison.physical_unit,
        "output_unit": "COUNTS",
        "response_removed": False,
        "native_timestamps": True,
        "series_mapping_for_evidence_owner": {
            "A": "Rust production",
            "B": "independent ObsPy/SciPy reference",
        },
        "reviewer_plot_is_candidate_name_blinded": True,
        "health_and_eligibility": context,
        "relative_file": name,
        "bytes": len(payload),
        "sha256": record._sha256_bytes(payload),
        "contains_provider_derived_values": True,
        "public_redistribution_authorized": False,
    }


def _write_review_aids(
    directory: Path,
    comparisons: dict[str, StreamComparison],
    review: JsonObject,
    configuration: JsonObject,
    maximum_bytes: int,
    spec: NativePassbandSpec = EXP0012_SPEC,
) -> JsonObject:
    """Atomically write the complete frozen private diagnostic selection."""
    import matplotlib

    matplotlib.use("Agg")
    matplotlib.rcParams["path.simplify"] = False
    if directory.exists():
        raise NativePassbandError("diagnostic directory must be new and no-clobber")
    if maximum_bytes <= 0 or not directory.parent.is_dir():
        raise NativePassbandError("diagnostic artifact budget or parent is unavailable")
    selections = _select_review_slices(review, configuration, comparisons, spec)
    temporary = Path(
        tempfile.mkdtemp(prefix=f".{directory.name}-", dir=directory.parent)
    )
    artifacts: list[JsonObject] = []
    try:
        by_station = legacy._object(selections.get("by_station"), "review stations")
        artifact_ordinal = 0
        for station_id, station_value in sorted(by_station.items()):
            station = legacy._object(station_value, "review station")
            fdsn = legacy._string(station.get("fdsn"), "review FDSN")
            comparison = comparisons.get(fdsn)
            if comparison is None or comparison.station_id != station_id:
                raise NativePassbandError("review selection names an absent instrument")
            for selection_value in legacy._array(
                station.get("selections"), "station review selections"
            ):
                artifact_ordinal += 1
                artifact = _write_review_plot(
                    temporary,
                    comparison,
                    legacy._object(selection_value, "review selection"),
                    artifact_ordinal,
                    spec,
                )
                if artifact is not None:
                    artifacts.append(artifact)
                    if (
                        sum(
                            legacy._integer(item["bytes"], "artifact bytes")
                            for item in artifacts
                        )
                        > maximum_bytes
                    ):
                        raise NativePassbandError(
                            f"{spec.experiment_id} diagnostics exceed their "
                            "artifact budget"
                        )
        total = sum(
            legacy._integer(item["bytes"], "artifact bytes") for item in artifacts
        )
        temporary.rename(directory)
        result: JsonObject = {
            **selections,
            "artifact_schema_version": spec.review_aid_schema,
            "artifacts": artifacts,
            "artifact_count": len(artifacts),
            "total_bytes": total,
            "all_artifacts_private": True,
            "partial_output_inspected": False,
        }
        if spec is EXP0014_SPEC:
            result["diagnostic_schema_version"] = EXP0014_DIAGNOSTIC_SCHEMA
            result["diagnostic_identity"] = EXP0014_DIAGNOSTIC_IDENTITY
        elif spec is EXP0017_SPEC:
            result["diagnostic_schema_version"] = EXP0017_DIAGNOSTIC_SCHEMA
            result["diagnostic_identity"] = EXP0017_DIAGNOSTIC_IDENTITY
            result["review_aid_identity"] = EXP0017_REVIEW_AID_IDENTITY
        return result
    except BaseException:
        shutil.rmtree(temporary, ignore_errors=True)
        raise


def build_plan_parser() -> argparse.ArgumentParser:
    """Build the value-free planning command-line parser."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--object-root", required=True)
    parser.add_argument("--receipt", required=True)
    parser.add_argument("--receipt-sha256", required=True)
    parser.add_argument("--configuration", required=True)
    parser.add_argument("--configuration-sha256", required=True)
    parser.add_argument("--registration", required=True)
    parser.add_argument("--registration-sha256", required=True)
    parser.add_argument("--profile-preflight")
    parser.add_argument("--profile-preflight-sha256")
    parser.add_argument("--output", required=True)
    return parser


def build_parser(description: str | None = None) -> argparse.ArgumentParser:
    """Build the independent comparison command-line parser."""
    parser = argparse.ArgumentParser(description=description or __doc__)
    parser.add_argument("--object-root", required=True)
    parser.add_argument("--receipt", required=True)
    parser.add_argument("--receipt-sha256", required=True)
    parser.add_argument("--configuration", required=True)
    parser.add_argument("--configuration-sha256", required=True)
    parser.add_argument("--registration", required=True)
    parser.add_argument("--registration-sha256", required=True)
    parser.add_argument("--review-criteria", required=True)
    parser.add_argument("--review-criteria-sha256", required=True)
    parser.add_argument("--profile-preflight")
    parser.add_argument("--profile-preflight-sha256")
    parser.add_argument("--plan", required=True)
    parser.add_argument("--plan-sha256", required=True)
    parser.add_argument("--production-export", required=True)
    parser.add_argument("--production-export-sha256", required=True)
    parser.add_argument("--diagnostic-directory", required=True)
    parser.add_argument("--output", required=True)
    return parser


def build_adr0077_public_fixture_parser() -> argparse.ArgumentParser:
    """Build the no-clobber composed public-fixture command line."""
    parser = argparse.ArgumentParser(
        description="Evaluate the Rust-generated ADR-0077 typed reference fixture."
    )
    parser.add_argument("--fixture-root", required=True)
    parser.add_argument("--output", required=True)
    return parser


def adr0077_public_fixture_main() -> int:
    """Evaluate one public fixture and atomically retain its bounded result."""
    args = build_adr0077_public_fixture_parser().parse_args()
    try:
        fixture_root = Path(args.fixture_root)
        output = Path(args.output)
        if not fixture_root.is_absolute() or not output.is_absolute():
            raise NativePassbandError("ADR-0077 public fixture paths must be absolute")
        if output.exists():
            raise NativePassbandError("ADR-0077 public fixture result must be new")
        result = evaluate_adr0077_public_fixture(fixture_root)
        encoded = (
            json.dumps(result, indent=2, sort_keys=True, allow_nan=False).encode()
            + b"\n"
        )
        legacy._atomic_write_new(output, encoded)
    except (OSError, ValueError, NativePassbandError, legacy.StageTwoError) as error:
        print(f"ADR-0077 public fixture evaluation failed: {error}", file=sys.stderr)
        return 1
    return 0


def _plan_main(spec: NativePassbandSpec) -> int:
    try:
        result = plan_run(build_plan_parser().parse_args(), spec)
    except (OSError, NativePassbandError, ValueError, legacy.StageTwoError) as error:
        print(f"{spec.experiment_id} planning failed: {error}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "schema_version": result["schema_version"],
                "planner_identity": result["planner_identity"],
                "record_rows_sha256": result["record_rows_sha256"],
                "deterministic_summary_sha256": result["deterministic_summary_sha256"],
            },
            sort_keys=True,
        )
    )
    return 0


def plan_main() -> int:
    """Run the frozen EXP-0012 value-free planning command."""
    return _plan_main(EXP0012_SPEC)


def plan_exp0013_main() -> int:
    """Run the frozen EXP-0013 typed value-free planning command."""
    return _plan_main(EXP0013_SPEC)


def plan_exp0014_main() -> int:
    """Run the frozen EXP-0014 qualified-profile value-free planning command."""
    return _plan_main(EXP0014_SPEC)


def _evaluation_main(spec: NativePassbandSpec) -> int:
    try:
        result = evaluate_run(build_parser().parse_args(), spec)
    except (OSError, NativePassbandError, ValueError, legacy.StageTwoError) as error:
        print(f"{spec.experiment_id} comparison failed: {error}", file=sys.stderr)
        return 1
    print(
        json.dumps(
            {
                "schema_version": result["schema_version"],
                "evaluator_identity": result["evaluator_identity"],
                "stage_two_numerical_verdict": result["stage_two_numerical_verdict"],
                "scientific_gate_c1": result["scientific_gate_c1"],
                "deterministic_summary_sha256": result["deterministic_summary_sha256"],
            },
            sort_keys=True,
        )
    )
    return 0


def main() -> int:
    """Run the frozen EXP-0012 independent comparison command."""
    return _evaluation_main(EXP0012_SPEC)


def exp0013_main() -> int:
    """Run the frozen EXP-0013 independent typed comparison command."""
    return _evaluation_main(EXP0013_SPEC)


def exp0014_main() -> int:
    """Run the frozen EXP-0014 qualified admitted-sample comparison command."""
    return _evaluation_main(EXP0014_SPEC)
