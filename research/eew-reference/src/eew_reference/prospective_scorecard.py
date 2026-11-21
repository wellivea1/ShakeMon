"""Score the WT-6 sentinel on one independently pinned prospective run."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import tempfile
from collections import Counter
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import Any

from . import primary_development_join as artifacts

JsonObject = dict[str, Any]
WORKFLOW = "eew-prospective-wt6"
PROSPECTIVE = "prospective"
SLICES = ("all_evaluated_sites", "opportunity_conditioned_sites")
SECOND = 1_000_000_000
MINIMUM_OPPORTUNITY = 3 * SECOND
MAX_ROWS = 4096
MAX_SITE_IDS = 64
MAX_TIME = 4_102_444_800 * SECOND


class ScorecardError(ValueError):
    """An input failed the frozen prospective evaluation contract."""


def require(condition: bool, reason: str) -> None:
    """Refuse incompatible or unqualified inputs."""
    if not condition:
        raise ScorecardError(reason)


def _object(value: object, keys: str, role: str) -> JsonObject:
    require(isinstance(value, dict), f"{role} must be an object")
    assert isinstance(value, dict)
    require(value.keys() == set(keys.split()), f"{role} fields differ from contract")
    return value


def _text(value: object, role: str) -> str:
    require(
        isinstance(value, str) and 0 < len(value) <= 512 and value.strip() == value,
        f"invalid {role}",
    )
    assert isinstance(value, str)
    return value


def _pin(value: object, role: str, pattern: str = r"[0-9a-f]{64}") -> str:
    text = _text(value, role)
    require(re.fullmatch(pattern, text) is not None, f"invalid {role} identity")
    return text


def _rows(value: object, role: str, limit: int = MAX_ROWS) -> list[Any]:
    require(isinstance(value, list) and len(value) <= limit, f"{role} exceeds bound")
    assert isinstance(value, list)
    return value


def _integer(
    value: object, role: str, minimum: int = 0, maximum: int = MAX_TIME
) -> int:
    require(
        isinstance(value, int)
        and not isinstance(value, bool)
        and minimum <= value <= maximum,
        f"{role} is outside its integer bound",
    )
    assert isinstance(value, int)
    return value


def _utc(text: object) -> int:
    stamp = _text(text, "freeze time")
    match = re.fullmatch(r"(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(?:\.(\d{1,9}))?Z", stamp)
    if match is None:
        raise ScorecardError("freeze time requires explicit RFC 3339 UTC")
    delta = datetime.fromisoformat(match[1]).replace(tzinfo=UTC) - datetime(
        1970, 1, 1, tzinfo=UTC
    )
    result = (delta.days * 86_400 + delta.seconds) * SECOND + int(
        (match[2] or "").ljust(9, "0")
    )
    return _integer(result, "freeze time")


def _artifact_hashes(value: object) -> JsonObject:
    document = _object(
        value,
        "code_commit build_provenance_sha256 configuration_sha256 "
        "models coefficients preprocessing_sha256",
        "candidate artifacts",
    )
    _pin(document["code_commit"], "code commit", r"[0-9a-f]{40}")
    for key in (
        "build_provenance_sha256",
        "configuration_sha256",
        "preprocessing_sha256",
    ):
        _pin(document[key], key)
    for key in ("models", "coefficients"):
        items = [
            _object(row, "id sha256", key) for row in _rows(document[key], key, 64)
        ]
        ids = [_text(row["id"], key) for row in items]
        require(len(ids) == len(set(ids)), f"{key} identities repeat")
        for row in items:
            _pin(row["sha256"], key)
    return document


def _registration(document: JsonObject, scope_pin: str) -> int:
    _object(
        document,
        "schema_version lineage_id gate_id gate_class status source_registry_sha256 "
        "metric_definition threshold corpus registered_slices evidence_classes "
        "workflow hardware_profile artifact_hashes statistical_plan "
        "verdict_logic owner reviewers "
        "result_schema_version human_report_path protected_access frozen_at_utc",
        "gate registration",
    )
    require(
        document["schema_version"] == "eew.gate-registration/1"
        and document["gate_id"] == "WT-6"
        and document["gate_class"] == "S"
        and document["status"] == "frozen"
        and document["evidence_classes"] == [PROSPECTIVE]
        and document["result_schema_version"] == "eew.gate-result/1",
        "frozen prospective-only WT-6 sentinel registration required",
    )
    _pin(document["lineage_id"], "lineage", r"[a-z][a-z0-9_-]{0,63}")
    _pin(document["source_registry_sha256"], "source registry")
    _pin(
        document["human_report_path"],
        "human report",
        r"internal/evidence/reports/[a-zA-Z0-9._-]+\.md",
    )
    corpus = _object(
        document["corpus"], "id version manifest_sha256 access_state", "corpus"
    )
    require(
        corpus["manifest_sha256"] == scope_pin
        and corpus["access_state"] == PROSPECTIVE,
        "registration does not pin a prospective scope",
    )
    for key in ("id", "version"):
        _text(corpus[key], key)
    workflow = _object(document["workflow"], "id version invocation", "workflow")
    require(
        workflow["id"] == WORKFLOW and workflow["version"] == "1",
        "unsupported frozen workflow",
    )
    _text(workflow["invocation"], "invocation")
    rows = [
        _object(row, "id definition exclusion_rule", "slice")
        for row in _rows(document["registered_slices"], "slices", 2)
    ]
    require(
        tuple(row["id"] for row in rows) == SLICES,
        "every supported WT-6 slice must be registered",
    )
    for row in rows:
        _text(row["definition"], "slice definition")
        _text(row["exclusion_rule"], "slice exclusion rule")
    review = [
        _text(item, "reviewer")
        for item in _rows(document["reviewers"], "reviewers", 64)
    ]
    require(
        bool(review) and len(review) == len(set(review)),
        "registrant reviewers missing or repeated",
    )
    for key in ("metric_definition", "threshold", "owner"):
        _text(document[key], key)
    hardware = _object(
        document["hardware_profile"], "id version manifest_sha256", "hardware"
    )
    _pin(hardware["manifest_sha256"], "hardware")
    _text(hardware["id"], "hardware id")
    _text(hardware["version"], "hardware version")
    for role, required_keys in (
        (
            "statistical_plan",
            "independence_unit interval_method conservative_bound_rule "
            "multiple_comparison_policy",
        ),
        ("verdict_logic", "pass fail insufficient_evidence sentinel_only"),
    ):
        for key, value in _object(document[role], required_keys, role).items():
            _text(value, key)
    access = _object(
        document["protected_access"],
        "protected_splits access_log_path outcome_accessed_at_freeze",
        "access",
    )
    require(
        access["protected_splits"] == []
        and access["outcome_accessed_at_freeze"] is False,
        "protected or outcome-exposed input cannot use this workflow",
    )
    _text(access["access_log_path"], "access log")
    _artifact_hashes(document["artifact_hashes"])
    return _utc(document["frozen_at_utc"])


def _window(value: object, role: str) -> tuple[int, int]:
    values = _rows(value, role, 2)
    require(len(values) == 2, f"{role} needs two endpoints")
    start, end = (_integer(item, role) for item in values)
    require(start < end, f"{role} is empty or reversed")
    return start, end


@dataclass(frozen=True)
class Scope:
    """Pre-run bounds defining the roster, oracle and observed clock."""

    window: tuple[int, int]
    sites: frozenset[str]
    clock_assessment: str
    maximum_error: int
    match_before: int
    match_after: int
    run_custodian: str
    outcome_adjudicator: str
    activation: str
    provider_station_inventory: str


def _scope(document: JsonObject, frozen: int, exercise: bool) -> Scope:
    _object(
        document,
        "schema_version window_utc_nanos site_ids threshold_definition_sha256 "
        "oracle_rule_id oracle_registration_sha256 clock_assessment_sha256 "
        "maximum_utc_error_nanos site_monitor_profile_sha256 minimum_opportunity_nanos "
        "match_before_origin_nanos "
        "match_after_origin_nanos run_custodian_id outcome_adjudicator_id "
        "capture_activation_sha256 provider_station_inventory_sha256 "
        "controlled_fixture",
        "scope",
    )
    require(
        document["schema_version"] == "eew.prospective-wt6-scope/1"
        and _integer(document["minimum_opportunity_nanos"], "opportunity minimum")
        == MINIMUM_OPPORTUNITY
        and document["controlled_fixture"] is exercise,
        "unsupported frozen WT-6 scope",
    )
    window = _window(document["window_utc_nanos"], "exposure window")
    require(frozen < window[0], "candidate did not freeze before the run")
    ids = [
        _text(item, "site id")
        for item in _rows(document["site_ids"], "sites", MAX_SITE_IDS)
    ]
    require(bool(ids) and len(ids) == len(set(ids)), "site roster missing or repeated")
    for key in (
        "threshold_definition_sha256",
        "oracle_registration_sha256",
        "site_monitor_profile_sha256",
    ):
        _pin(document[key], key)
    _text(document["oracle_rule_id"], "oracle rule")
    run_custodian = _text(document["run_custodian_id"], "run custodian")
    adjudicator = _text(document["outcome_adjudicator_id"], "outcome adjudicator")
    require(run_custodian != adjudicator, "adjudication requires separate custody")
    return Scope(
        window,
        frozenset(ids),
        _pin(document["clock_assessment_sha256"], "clock assessment"),
        _integer(document["maximum_utc_error_nanos"], "clock error budget"),
        _integer(document["match_before_origin_nanos"], "pre-origin matching margin"),
        _integer(
            document["match_after_origin_nanos"],
            "post-origin matching margin",
            minimum=1,
        ),
        run_custodian,
        adjudicator,
        _pin(document["capture_activation_sha256"], "capture activation"),
        _pin(
            document["provider_station_inventory_sha256"], "provider/station inventory"
        ),
    )


@dataclass(frozen=True)
class Time:
    """Conservative UTC range after applying the recorded clock alignment."""

    lower: int
    upper: int


def _time(value: object, scope: Scope, role: str, basis: str) -> Time:
    data = _object(
        value,
        "basis evidence_class clock_assessment_sha256 clock_id original_nanos "
        "utc_minus_original_nanos total_uncertainty_nanos source_sha256",
        role,
    )
    require(
        data["basis"] == basis
        and data["evidence_class"] == PROSPECTIVE
        and data["clock_assessment_sha256"] == scope.clock_assessment,
        f"{role} requires matching qualified observed UTC and prospective provenance",
    )
    _text(data["clock_id"], "original clock id")
    _pin(data["source_sha256"], "timing source")
    stamp = _integer(data["original_nanos"], "original stamp")
    offset = _integer(
        data["utc_minus_original_nanos"], "clock offset", -MAX_TIME, MAX_TIME
    )
    error = _integer(
        data["total_uncertainty_nanos"], "timing error", maximum=scope.maximum_error
    )
    result = Time(stamp + offset - error, stamp + offset + error)
    require(
        scope.window[0] <= result.lower <= result.upper < scope.window[1],
        f"{role} falls outside the registered exposure",
    )
    return result


def _complete_monitors(value: object, scope: Scope) -> None:
    seen = set()
    for raw in _rows(value, "monitor intervals", MAX_SITE_IDS):
        data = _object(
            raw,
            "site_id evidence_class status window_utc_nanos clock_assessment_sha256 "
            "monitor_evidence_sha256",
            "monitor",
        )
        site = _text(data["site_id"], "monitor site")
        require(
            site in scope.sites
            and site not in seen
            and data["evidence_class"] == PROSPECTIVE
            and data["status"] == "complete"
            and tuple(_window(data["window_utc_nanos"], "monitor window"))
            == scope.window
            and data["clock_assessment_sha256"] == scope.clock_assessment,
            "monitor scope incomplete, repeated or ineligible",
        )
        _pin(data["monitor_evidence_sha256"], "sealed site monitor evidence")
        seen.add(site)
    require(seen == scope.sites, "monitor inventory differs from frozen roster")


@dataclass(frozen=True)
class Presentation:
    """One retained qualifying presentation in the sealed run."""

    identifier: str
    time: Time


def _run(
    document: JsonObject,
    scope: Scope,
    registry: JsonObject,
    registration_pin: str,
    scope_pin: str,
    exercise: bool,
) -> tuple[int, dict[str, list[Presentation]]]:
    _object(
        document,
        "schema_version evidence_class execution_mode controlled_fixture "
        "registration_sha256 "
        "scope_sha256 artifact_hashes exposure_sealed_at_utc_nanos monitored_sites "
        "presentations capture_activation_sha256 provider_station_inventory_sha256 "
        "run_custodian_id",
        "run",
    )
    require(
        document["schema_version"] == "eew.prospective-wt6-run/1"
        and document["evidence_class"] == PROSPECTIVE
        and document["execution_mode"] == "registered_live"
        and document["controlled_fixture"] is exercise
        and document["registration_sha256"] == registration_pin
        and document["scope_sha256"] == scope_pin
        and document["run_custodian_id"] == scope.run_custodian
        and document["capture_activation_sha256"] == scope.activation
        and document["provider_station_inventory_sha256"]
        == scope.provider_station_inventory
        and _artifact_hashes(document["artifact_hashes"])
        == registry["artifact_hashes"],
        "non-prospective, mixed, unfrozen or fixture-mode-mismatched run",
    )
    sealed = _integer(document["exposure_sealed_at_utc_nanos"], "run seal")
    require(sealed >= scope.window[1], "run sealed before exposure closed")
    _complete_monitors(document["monitored_sites"], scope)
    sites: dict[str, list[Presentation]] = {site: [] for site in scope.sites}
    seen = set()
    for raw in _rows(document["presentations"], "presentations"):
        data = _object(raw, "id site_id time", "presentation")
        site = _text(data["site_id"], "presentation site")
        identifier = _text(data["id"], "presentation id")
        require(
            site in sites and identifier not in seen,
            "foreign site or repeated presentation",
        )
        sites[site].append(
            Presentation(
                identifier,
                _time(
                    data["time"],
                    scope,
                    "presentation",
                    "observed_client_presentation",
                ),
            )
        )
        seen.add(identifier)
    return sealed, sites


@dataclass(frozen=True)
class Case:
    """Independently adjudicated event/site threshold and opportunity."""

    event: str
    site: str
    window: tuple[int, int]
    status: str
    threshold: Time | None
    oracle: Time | None


def _outcomes(
    document: JsonObject,
    scope: Scope,
    registration_pin: str,
    run_pin: str,
    sealed: int,
    exercise: bool,
) -> list[Case]:
    _object(
        document,
        "schema_version evidence_class controlled_fixture registration_sha256 "
        "run_sha256 first_outcome_access_utc_nanos adjudication_sha256 "
        "outcome_adjudicator_id site_census_complete cases",
        "outcomes",
    )
    require(
        document["schema_version"] == "eew.prospective-wt6-outcomes/1"
        and document["evidence_class"] == PROSPECTIVE
        and document["controlled_fixture"] is exercise
        and document["registration_sha256"] == registration_pin
        and document["outcome_adjudicator_id"] == scope.outcome_adjudicator
        and document["run_sha256"] == run_pin
        and document["site_census_complete"] is True,
        "outcome census incomplete, unrelated or ineligible",
    )
    require(
        _integer(document["first_outcome_access_utc_nanos"], "first outcome access")
        > sealed,
        "outcomes accessed before the run was sealed",
    )
    _pin(document["adjudication_sha256"], "independent outcome adjudication")
    result: list[Case] = []
    seen = set()
    origins: dict[str, Time] = {}
    for raw in _rows(document["cases"], "adjudicated cases"):
        data = _object(
            raw,
            "event_id site_id evidence_class event_origin threshold_status "
            "threshold_crossing oracle_availability",
            "case",
        )
        event = _text(data["event_id"], "event id")
        site = _text(data["site_id"], "case site")
        status = _text(data["threshold_status"], "threshold status")
        origin = _time(
            data["event_origin"], scope, "origin", "adjudicated_event_origin"
        )
        require(
            origins.setdefault(event, origin) == origin,
            "adjudicated event origin varies across sites",
        )
        window = (origin.lower - scope.match_before, origin.upper + scope.match_after)
        require(
            site in scope.sites
            and (event, site) not in seen
            and data["evidence_class"] == PROSPECTIVE
            and status in ("crossed", "not_crossed", "indeterminate")
            and scope.window[0] <= window[0] < window[1] <= scope.window[1],
            "unregistered, repeated or ineligible event/site case",
        )
        seen.add((event, site))
        threshold = None
        oracle = None
        if status == "crossed":
            threshold = _time(
                data["threshold_crossing"],
                scope,
                "threshold",
                "observed_site_threshold",
            )
            require(
                origin.lower <= threshold.lower and threshold.upper < window[1],
                "threshold is outside its event matching interval",
            )
            if data["oracle_availability"] is not None:
                oracle = _time(
                    data["oracle_availability"],
                    scope,
                    "oracle",
                    "recorded_packet_availability",
                )
                require(
                    origin.lower <= oracle.lower and oracle.upper < window[1],
                    "oracle availability is outside the event window",
                )
        else:
            require(
                data["threshold_crossing"] is None
                and data["oracle_availability"] is None,
                "non-crossing or indeterminate case carries a measured opportunity",
            )
        result.append(Case(event, site, window, status, threshold, oracle))
    require(
        len(seen) == len(origins) * len(scope.sites),
        "event/site outcome census differs from frozen roster",
    )
    return sorted(result, key=lambda case: (case.site, case.window))


def _match(
    cases: list[Case], presentations: dict[str, list[Presentation]]
) -> list[list[Presentation]]:
    previous: dict[str, int] = {}
    result = []
    for case in cases:
        start, end = case.window
        require(start >= previous.get(case.site, 0), "event matching windows overlap")
        previous[case.site] = end
        matches = [
            item
            for item in presentations[case.site]
            if start <= item.time.upper and item.time.lower < end
        ]
        require(
            all(start <= item.time.lower and item.time.upper < end for item in matches),
            "presentation uncertainty crosses an event matching boundary",
        )
        result.append(matches)
    return result


def _difference(threshold: Time, other: Time) -> Time:
    return Time(threshold.lower - other.upper, threshold.upper - other.lower)


def _score(cases: list[Case], matches: list[list[Presentation]]) -> JsonObject:
    all_sites: Counter[str] = Counter()
    opportunity_sites: Counter[str] = Counter()
    case_results = []
    for case, observed in zip(cases, matches, strict=True):
        lead = None
        opportunity = None
        timing = case.status
        conditioned = "threshold_unavailable"
        if case.threshold is not None:
            timing = "no_presentation"
            if observed:
                first = Time(
                    min(item.time.lower for item in observed),
                    min(item.time.upper for item in observed),
                )
                lead = _difference(case.threshold, first)
                timing = (
                    "nonpositive"
                    if lead.upper <= 0
                    else "positive"
                    if lead.lower > 0
                    else "uncertain"
                )
            conditioned = "oracle_unavailable"
            if case.oracle is not None:
                opportunity = _difference(case.threshold, case.oracle)
                conditioned = (
                    "eligible"
                    if opportunity.lower >= MINIMUM_OPPORTUNITY
                    else "ineligible"
                    if opportunity.upper < MINIMUM_OPPORTUNITY
                    else "uncertain"
                )
            all_sites[timing] += 1
            if conditioned == "eligible":
                opportunity_sites[timing] += 1
        case_results.append(
            {
                "event_id": case.event,
                "site_id": case.site,
                "outcome": timing,
                "lead_interval_nanos": None
                if lead is None
                else [lead.lower, lead.upper],
                "opportunity_interval_nanos": None
                if opportunity is None
                else [opportunity.lower, opportunity.upper],
                "opportunity_eligibility": conditioned,
                "matched_presentation_ids": sorted(
                    item.identifier for item in observed
                ),
                "match_window_utc_nanos": case.window,
            }
        )
    slices = {}
    for name, counts in zip(SLICES, (all_sites, opportunity_sites), strict=True):
        slices[name] = {
            "threshold_opportunities": counts.total(),
            "measured_nonpositive_lead": counts["nonpositive"],
            "measured_positive_lead": counts["positive"],
            "uncertainty_straddles_zero": counts["uncertain"],
            "no_observed_presentation": counts["no_presentation"],
            "definite_sign_denominator": counts["nonpositive"] + counts["positive"],
        }
    return {"slice_counts": slices, "cases": case_results}


def _read_registration(path: Path, pin: str) -> JsonObject:
    # The frozen registration may reside in the reviewed repository.
    _pin(pin, "registration")
    require(path.is_file(), "registration must be a regular file")
    maximum = 128 * 1024
    with path.open("rb") as stream:
        content = stream.read(maximum + 1)
    require(
        len(content) <= maximum and hashlib.sha256(content).hexdigest() == pin,
        "registration bound or content identity differs",
    )
    return artifacts._parse_artifact(content)


def _publish(path: Path, content: bytes) -> None:
    with tempfile.TemporaryDirectory(dir=path.parent) as scratch:
        staged = Path(scratch) / "scorecard.json"
        with staged.open("xb") as stream:
            stream.write(content)
            stream.flush()
            os.fsync(stream.fileno())
        os.link(staged, path)


def main() -> int:
    """Verify every input and its eligibility before creating a scorecard."""
    parser = argparse.ArgumentParser(description=__doc__)
    for role in ("registration", "scope", "run", "outcomes"):
        parser.add_argument(f"--{role}", type=Path, required=True)
        parser.add_argument(f"--{role}-sha256", required=True)
    parser.add_argument("--exercise", action="store_true")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    try:
        output = artifacts._private(args.output)
        require(
            output.parent.is_dir() and not output.exists(),
            "output must be fresh under an existing private directory",
        )
        limited = 128 * 1024
        registry = _read_registration(args.registration, args.registration_sha256)
        frozen = _registration(registry, args.scope_sha256)
        scope_document = artifacts._read_json(args.scope, args.scope_sha256, limited)
        scope = _scope(scope_document, frozen, args.exercise)
        run = artifacts._read_json(
            args.run, args.run_sha256, artifacts.MAX_RESULT_BYTES
        )
        sealed, presentations = _run(
            run,
            scope,
            registry,
            args.registration_sha256,
            args.scope_sha256,
            args.exercise,
        )
        outcomes = artifacts._read_json(
            args.outcomes, args.outcomes_sha256, artifacts.MAX_RESULT_BYTES
        )
        cases = _outcomes(
            outcomes,
            scope,
            args.registration_sha256,
            args.run_sha256,
            sealed,
            args.exercise,
        )
        matches = _match(cases, presentations)

        report = {
            "schema_version": "eew.prospective-wt6-scorecard/1",
            "gate_id": "WT-6",
            "verdict": "sentinel_only",
            "evidence_class": "synthetic_fault_injection"
            if args.exercise
            else PROSPECTIVE,
            "prospective_metrics_eligible": not args.exercise,
            "controlled_fixture": args.exercise,
            "warning_capability": False,
            "input_sha256": {
                role: getattr(args, f"{role}_sha256")
                for role in ("registration", "scope", "run", "outcomes")
            },
            "artifact_hashes": registry["artifact_hashes"],
            "workflow": registry["workflow"],
            "hardware_profile": registry["hardware_profile"],
            "corpus": registry["corpus"],
            "exposure_window_utc_nanos": scope.window,
            "monitored_exposure_nanos_per_registered_site": scope.window[1]
            - scope.window[0],
            "registered_sites": sorted(scope.sites),
            "threshold_definition_sha256": scope_document[
                "threshold_definition_sha256"
            ],
            "site_monitor_profile_sha256": scope_document[
                "site_monitor_profile_sha256"
            ],
            "clock_assessment_sha256": scope.clock_assessment,
            "maximum_utc_error_nanos": scope.maximum_error,
            "provider_station_inventory_sha256": scope.provider_station_inventory,
            "capture_activation_sha256": scope.activation,
            "adjudication_sha256": outcomes["adjudication_sha256"],
            "oracle_rule_id": scope_document["oracle_rule_id"],
            "oracle_registration_sha256": scope_document["oracle_registration_sha256"],
            "frozen_at_utc_nanos": frozen,
            "sealed_at_utc_nanos": sealed,
            "first_outcome_access_utc_nanos": outcomes[
                "first_outcome_access_utc_nanos"
            ],
            "human_report_path": registry["human_report_path"],
            "reference_artifacts_independently_verified": False,
            "presentations_outside_adjudicated_windows": sum(
                map(len, presentations.values())
            )
            - sum(map(len, matches)),
            "exercise_counts" if args.exercise else "prospective_counts": _score(
                cases, matches
            ),
        }
        encoded = (json.dumps(report, indent=2, allow_nan=False) + "\n").encode("utf-8")
        require(
            len(encoded) <= artifacts.MAX_RESULT_BYTES, "scorecard exceeds output limit"
        )
        _publish(output, encoded)
    except (ValueError, OSError, RecursionError) as error:
        parser.exit(1, f"prospective WT-6 scorecard refused: {error}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
