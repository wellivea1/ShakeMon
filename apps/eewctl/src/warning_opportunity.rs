//! Offline site timing interpretation of independently submitted observations.

use anyhow::{Context, Result, ensure};
use eew_backend::decision::BackendDecisionSnapshot;
use eew_core::{DecisionLifecycleLedgerHead, DecisionLifecycleRecord, DecisionLifecycleState};
use eew_domain::{ContentHash, EvidenceClass, UtcTimestamp};
use eew_protocol::{OpaqueId, Sha256Hex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

const CASE_SCHEMA: &str = "eew.warning-opportunity-case/1";
const COVERAGE_CASE_SCHEMA: &str = "eew.warning-opportunity-case/2";
const MAX_CASE_BYTES: u64 = 64 * 1024;
const REQUIRED_LEAD_NANOS: i64 = 3_000_000_000;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Case {
    schema_version: String,
    decision_registration_sha256: Sha256Hex,
    acknowledged_sequence: u64,
    acknowledged_commit_sha256: Sha256Hex,
    evidence_class: EvidenceClass,
    event_reference_sha256: Option<Sha256Hex>,
    event_window_utc_nanos: [UtcTimestamp; 2],
    target_identity_sha256: Sha256Hex,
    target_snapshot_sha256: Sha256Hex,
    threshold_definition_sha256: Sha256Hex,
    threshold_crossing: Option<Timing>,
    oracle: Option<Oracle>,
    first_action: Option<Action>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_no_action_observation: Option<NoActionObservation>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Action {
    decision_commit_sequence: u64,
    decision_commit_sha256: Sha256Hex,
    decision_evaluation_sha256: Sha256Hex,
    presentation: Timing,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Oracle {
    rule_id: OpaqueId,
    registration_sha256: Sha256Hex,
    availability: Option<Timing>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct NoActionObservation {
    basis: Basis,
    client_identity_sha256: Sha256Hex,
    source_sha256: Sha256Hex,
    clock_identity_sha256: Sha256Hex,
    original_interval_nanos: [i64; 2],
    utc_alignment: Option<UtcAlignment>,
    continuity: ObservationContinuity,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ObservationContinuity {
    Continuous,
    Incomplete,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Basis {
    ObservedSiteThreshold,
    RecordedPacketAvailability,
    CaptureFittedPacketAvailability,
    ObservedClientPresentation,
    ObservedClientNoAction,
    NominalSArrival,
    AuthoredReplay,
    UnqualifiedUtc,
    ProcessMonotonic,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Timing {
    basis: Basis,
    source_sha256: Sha256Hex,
    clock_identity_sha256: Sha256Hex,
    original_nanos: i64,
    utc_alignment: Option<UtcAlignment>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UtcAlignment {
    reference_sha256: Sha256Hex,
    utc_minus_original_nanos: i64,
    total_uncertainty_nanos: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct Interval {
    lower_nanos: i64,
    upper_nanos: i64,
}

impl Timing {
    fn utc_interval(&self, expected: Basis, window: [UtcTimestamp; 2]) -> Option<Interval> {
        if self.basis != expected {
            return None;
        }
        let aligned = self.utc_alignment.as_ref()?.align(self.original_nanos)?;
        (aligned.lower_nanos >= window[0].unix_nanos()
            && aligned.upper_nanos <= window[1].unix_nanos())
        .then_some(aligned)
    }
}

impl UtcAlignment {
    fn align(&self, original_nanos: i64) -> Option<Interval> {
        let nominal = original_nanos.checked_add(self.utc_minus_original_nanos)?;
        let radius = i64::try_from(self.total_uncertainty_nanos).ok()?;
        let lower_nanos = nominal.checked_sub(radius)?;
        let upper_nanos = nominal.checked_add(radius)?;
        UtcTimestamp::from_unix_nanos(lower_nanos).ok()?;
        UtcTimestamp::from_unix_nanos(upper_nanos).ok()?;
        Some(Interval {
            lower_nanos,
            upper_nanos,
        })
    }
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum NoActionCoverage {
    DecisionScopeUnqualified,
    SiteThresholdUnqualified,
    ObservationIncomplete,
    ObservationBasisUnqualified,
    ObservationClockUnqualified,
    ObservationDoesNotCoverWindow {
        start_utc: Interval,
        end_utc: Interval,
    },
    CompleteThroughThreshold {
        start_utc: Interval,
        end_utc: Interval,
    },
}

impl NoActionObservation {
    fn assess(
        &self,
        client_scope_qualified: bool,
        event_start: UtcTimestamp,
        threshold: Option<Interval>,
    ) -> NoActionCoverage {
        if !client_scope_qualified {
            return NoActionCoverage::DecisionScopeUnqualified;
        }
        let Some(threshold) = threshold else {
            return NoActionCoverage::SiteThresholdUnqualified;
        };
        if self.continuity != ObservationContinuity::Continuous {
            return NoActionCoverage::ObservationIncomplete;
        }
        if self.basis != Basis::ObservedClientNoAction {
            return NoActionCoverage::ObservationBasisUnqualified;
        }
        let [start, end] = self.original_interval_nanos;
        if start >= end {
            return NoActionCoverage::ObservationClockUnqualified;
        }
        let Some((start_utc, end_utc)) = self
            .utc_alignment
            .as_ref()
            .and_then(|alignment| alignment.align(start).zip(alignment.align(end)))
        else {
            return NoActionCoverage::ObservationClockUnqualified;
        };
        if start_utc.upper_nanos <= event_start.unix_nanos()
            && end_utc.lower_nanos >= threshold.upper_nanos
        {
            NoActionCoverage::CompleteThroughThreshold { start_utc, end_utc }
        } else {
            NoActionCoverage::ObservationDoesNotCoverWindow { start_utc, end_utc }
        }
    }
}

fn lead(threshold: Interval, boundary: Interval) -> Interval {
    // Both intervals are inside the validated UTC timestamp range.
    Interval {
        lower_nanos: threshold.lower_nanos - boundary.upper_nanos,
        upper_nanos: threshold.upper_nanos - boundary.lower_nanos,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    NoAdvanceWarningUnderOracle,
    OpportunityBelowRequiredLead,
    AvoidableProcessingOrDeliveryDelay,
    NoClientActionDespiteOracleOpportunity,
    TimelyAction,
    InsufficientEvidence,
}

impl Verdict {
    const fn text(self) -> &'static str {
        match self {
            Self::NoAdvanceWarningUnderOracle => "no advance warning under the declared oracle",
            Self::OpportunityBelowRequiredLead => "oracle opportunity below the required lead",
            Self::AvoidableProcessingOrDeliveryDelay => {
                "avoidable processing or delivery delay under the declared oracle"
            }
            Self::NoClientActionDespiteOracleOpportunity => {
                "the declared client observation covers the threshold with no action despite oracle opportunity"
            }
            Self::TimelyAction => "observed client action met the required lead",
            Self::InsufficientEvidence => "insufficient timing evidence",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Inconclusive {
    EventReferenceUnavailable,
    SiteThresholdUnavailableOrUnqualified,
    OracleAvailabilityUnavailableOrUnqualified,
    ClientPresentationUnavailableOrUnqualified,
    ClientNoActionCoverageUnavailableOrUnqualified,
    TimingUncertaintyOverlapsBoundary,
}

#[derive(Serialize)]
struct Assessment {
    verdict: Verdict,
    insufficient_reason: Option<Inconclusive>,
    oracle_opportunity: Option<Interval>,
    actual_lead: Option<Interval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    client_no_action_coverage: Option<NoActionCoverage>,
}

fn assess(case: &Case, action_bound_to_run: bool, client_scope_qualified: bool) -> Assessment {
    if case.event_reference_sha256.is_none() {
        return Assessment {
            verdict: Verdict::InsufficientEvidence,
            insufficient_reason: Some(Inconclusive::EventReferenceUnavailable),
            oracle_opportunity: None,
            actual_lead: None,
            client_no_action_coverage: None,
        };
    }
    let window = case.event_window_utc_nanos;
    let threshold = case
        .threshold_crossing
        .as_ref()
        .and_then(|value| value.utc_interval(Basis::ObservedSiteThreshold, window));
    let oracle_basis = match case.evidence_class {
        EvidenceClass::Prospective | EvidenceClass::CapturedLatencyReplay => {
            Some(Basis::RecordedPacketAvailability)
        }
        EvidenceClass::ModeledLatencyReplay => Some(Basis::CaptureFittedPacketAvailability),
        _ => None,
    };
    let oracle_time = case
        .oracle
        .as_ref()
        .and_then(|oracle| oracle.availability.as_ref())
        .zip(oracle_basis)
        .and_then(|(value, basis)| value.utc_interval(basis, window));
    let oracle_opportunity = threshold.zip(oracle_time).map(|(t, o)| lead(t, o));
    let actual_time = case
        .first_action
        .as_ref()
        .filter(|_| action_bound_to_run)
        .and_then(|action| {
            action
                .presentation
                .utc_interval(Basis::ObservedClientPresentation, window)
        });
    let actual_lead = threshold.zip(actual_time).map(|(t, a)| lead(t, a));
    let client_no_action_coverage = case
        .client_no_action_observation
        .as_ref()
        .map(|observation| observation.assess(client_scope_qualified, window[0], threshold));

    let (verdict, insufficient_reason) = match (oracle_opportunity, actual_lead) {
        // Preserve an observed success even if the reference rule was slower.
        (_, Some(actual)) if actual.lower_nanos >= REQUIRED_LEAD_NANOS => {
            (Verdict::TimelyAction, None)
        }
        (Some(oracle), _) if oracle.upper_nanos <= 0 => {
            (Verdict::NoAdvanceWarningUnderOracle, None)
        }
        (Some(oracle), _) if oracle.lower_nanos > 0 && oracle.upper_nanos < REQUIRED_LEAD_NANOS => {
            (Verdict::OpportunityBelowRequiredLead, None)
        }
        (Some(oracle), Some(actual))
            if oracle.lower_nanos >= REQUIRED_LEAD_NANOS
                && actual.upper_nanos < REQUIRED_LEAD_NANOS =>
        {
            (Verdict::AvoidableProcessingOrDeliveryDelay, None)
        }
        (Some(oracle), None)
            if oracle.lower_nanos >= REQUIRED_LEAD_NANOS
                && matches!(
                    client_no_action_coverage,
                    Some(NoActionCoverage::CompleteThroughThreshold { .. })
                ) =>
        {
            (Verdict::NoClientActionDespiteOracleOpportunity, None)
        }
        _ => {
            let reason = if threshold.is_none() {
                Inconclusive::SiteThresholdUnavailableOrUnqualified
            } else if oracle_opportunity.is_none() {
                Inconclusive::OracleAvailabilityUnavailableOrUnqualified
            } else if oracle_opportunity.is_some_and(|o| o.lower_nanos >= REQUIRED_LEAD_NANOS)
                && actual_lead.is_none()
            {
                if client_no_action_coverage.is_some() {
                    Inconclusive::ClientNoActionCoverageUnavailableOrUnqualified
                } else {
                    Inconclusive::ClientPresentationUnavailableOrUnqualified
                }
            } else {
                Inconclusive::TimingUncertaintyOverlapsBoundary
            };
            (Verdict::InsufficientEvidence, Some(reason))
        }
    };
    Assessment {
        verdict,
        insufficient_reason,
        oracle_opportunity,
        actual_lead,
        client_no_action_coverage,
    }
}

fn binds_action(case: &Case, record: &DecisionLifecycleRecord) -> bool {
    case.first_action.as_ref().is_some_and(|action| {
        record.state == DecisionLifecycleState::Active
            && record.evidence_class == case.evidence_class
            && record.basis.policy_sha256 == case.threshold_definition_sha256.content_hash()
            && record.basis.evaluation_sha256 == action.decision_evaluation_sha256.content_hash()
            && record.basis.targets.iter().any(|target| {
                target.identity_sha256 == case.target_identity_sha256.content_hash()
                    && target.snapshot_sha256 == case.target_snapshot_sha256.content_hash()
            })
    })
}

pub(super) fn inspect(
    path: &Path,
    expected_sha256: &str,
    snapshot: &BackendDecisionSnapshot,
) -> Result<(serde_json::Value, &'static str)> {
    let pin = ContentHash::from_hex(expected_sha256)?;
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_CASE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        u64::try_from(bytes.len())? <= MAX_CASE_BYTES,
        "warning opportunity case exceeds byte limit"
    );
    ensure!(
        ContentHash::from_bytes(Sha256::digest(&bytes).into()) == pin,
        "warning opportunity case SHA-256 differs"
    );
    let case: Case = serde_json::from_slice(&bytes).context("decode warning opportunity case")?;
    ensure!(
        matches!(
            case.schema_version.as_str(),
            CASE_SCHEMA | COVERAGE_CASE_SCHEMA
        ),
        "unsupported warning opportunity case schema"
    );
    ensure!(
        case.client_no_action_observation.is_none() || case.schema_version == COVERAGE_CASE_SCHEMA,
        "a client no-action observation requires warning opportunity case schema /2"
    );
    ensure!(
        !(case.first_action.is_some() && case.client_no_action_observation.is_some()),
        "a warning opportunity case must choose an action or a no-action observation"
    );
    let head = snapshot.acknowledged_head();
    ensure!(
        case.decision_registration_sha256.content_hash() == snapshot.registration_sha256()
            && case.acknowledged_sequence == head.sequence
            && case.acknowledged_commit_sha256.content_hash() == head.commit_sha256,
        "warning opportunity case names a different acknowledged decision scope"
    );
    ensure!(
        case.event_window_utc_nanos[0] < case.event_window_utc_nanos[1],
        "warning opportunity event window is empty or reversed"
    );

    let client_scope_qualified = case.evidence_class == snapshot.ledger().owner().evidence_class()
        && matches!(
            case.evidence_class,
            EvidenceClass::Prospective | EvidenceClass::CapturedLatencyReplay
        )
        && !snapshot.has_retained_unacknowledged_tail();
    let action_bound_to_run = if let Some(action) = &case.first_action
        && case.event_reference_sha256.is_some()
        && action.decision_commit_sequence <= head.sequence
        && client_scope_qualified
    {
        let commit = DecisionLifecycleLedgerHead {
            sequence: action.decision_commit_sequence,
            commit_sha256: action.decision_commit_sha256.content_hash(),
        };
        snapshot
            .ledger()
            .retained_revisions_at(commit)?
            .is_some_and(|records| records.iter().any(|record| binds_action(&case, record)))
    } else {
        false
    };
    let assessment = assess(&case, action_bound_to_run, client_scope_qualified);
    let text = assessment.verdict.text();
    Ok((
        serde_json::json!({
            "case_sha256": Sha256Hex::from_content_hash(pin),
            "inputs_as_submitted": case,
            "required_lead_nanos": REQUIRED_LEAD_NANOS,
            "acknowledged_site_evaluation_matches": action_bound_to_run,
            "assessment": assessment,
            "reference_artifacts_independently_verified": false,
            "prospective_metrics_eligible": false,
            "warning_capability": false,
        }),
        text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: i64 = 1_000_000_000;

    fn pin(id: u8) -> Sha256Hex {
        Sha256Hex::from_content_hash(ContentHash::from_bytes([id; 32]))
    }

    fn time(seconds: i64, basis: Basis) -> Timing {
        Timing {
            original_nanos: seconds * SECOND,
            basis,
            source_sha256: pin(1),
            clock_identity_sha256: pin(2),
            utc_alignment: Some(UtcAlignment {
                reference_sha256: pin(3),
                utc_minus_original_nanos: 0,
                total_uncertainty_nanos: 0,
            }),
        }
    }

    fn case(oracle_seconds: i64, action_seconds: i64) -> Result<Case> {
        // Authored arithmetic control for the typed captured-latency case.
        Ok(Case {
            schema_version: CASE_SCHEMA.to_owned(),
            decision_registration_sha256: pin(4),
            acknowledged_sequence: 2,
            acknowledged_commit_sha256: pin(5),
            evidence_class: EvidenceClass::CapturedLatencyReplay,
            event_reference_sha256: Some(pin(6)),
            event_window_utc_nanos: [
                UtcTimestamp::from_unix_nanos(SECOND)?,
                UtcTimestamp::from_unix_nanos(60 * SECOND)?,
            ],
            target_identity_sha256: pin(7),
            target_snapshot_sha256: pin(8),
            threshold_definition_sha256: pin(9),
            threshold_crossing: Some(time(20, Basis::ObservedSiteThreshold)),
            oracle: Some(Oracle {
                rule_id: OpaqueId::new("oracle_rule_id", "four-independent-p-arrivals/1")?,
                registration_sha256: pin(10),
                availability: Some(time(oracle_seconds, Basis::RecordedPacketAvailability)),
            }),
            first_action: Some(Action {
                decision_commit_sequence: 2,
                decision_commit_sha256: pin(5),
                decision_evaluation_sha256: pin(11),
                presentation: time(action_seconds, Basis::ObservedClientPresentation),
            }),
            client_no_action_observation: None,
        })
    }

    #[test]
    fn zero_positive_subminimum_exact_minimum_and_late_lead_remain_distinct() -> Result<()> {
        for (oracle, action, bound, verdict) in [
            (20, 21, false, Verdict::NoAdvanceWarningUnderOracle),
            (22, 23, true, Verdict::NoAdvanceWarningUnderOracle),
            (18, 19, true, Verdict::OpportunityBelowRequiredLead),
            (17, 18, true, Verdict::AvoidableProcessingOrDeliveryDelay),
            (16, 20, true, Verdict::AvoidableProcessingOrDeliveryDelay),
            (16, 21, true, Verdict::AvoidableProcessingOrDeliveryDelay),
            (16, 17, true, Verdict::TimelyAction),
            (20, 16, true, Verdict::TimelyAction),
            (14, 19, false, Verdict::InsufficientEvidence),
        ] {
            let observed = assess(&case(oracle, action)?, bound, true);
            assert_eq!(observed.verdict, verdict);
            assert_eq!(
                observed.oracle_opportunity.map(|lead| lead.lower_nanos),
                Some((20 - oracle) * SECOND)
            );
            assert_eq!(
                observed.actual_lead.map(|lead| lead.lower_nanos),
                bound.then_some((20 - action) * SECOND)
            );
        }
        Ok(())
    }

    #[test]
    fn original_clock_offsets_and_uncertainty_are_kept_through_interval_subtraction() -> Result<()>
    {
        let mut case = case(18, 18)?;
        let threshold = case.threshold_crossing.as_mut().context("threshold")?;
        let alignment = threshold.utc_alignment.as_mut().context("alignment")?;
        alignment.utc_minus_original_nanos = SECOND;
        alignment.total_uncertainty_nanos = 20;
        let oracle = case
            .oracle
            .as_mut()
            .and_then(|oracle| oracle.availability.as_mut())
            .context("oracle availability")?;
        oracle.clock_identity_sha256 = pin(99);
        oracle
            .utc_alignment
            .as_mut()
            .context("oracle alignment")?
            .total_uncertainty_nanos = 40;

        let outcome = assess(&case, true, true);
        assert_eq!(
            outcome.oracle_opportunity,
            Some(Interval {
                lower_nanos: 3 * SECOND - 60,
                upper_nanos: 3 * SECOND + 60,
            })
        );
        assert_eq!(
            outcome.actual_lead,
            Some(Interval {
                lower_nanos: 3 * SECOND - 20,
                upper_nanos: 3 * SECOND + 20,
            })
        );
        assert_eq!(outcome.verdict, Verdict::InsufficientEvidence);
        assert_eq!(
            outcome.insufficient_reason,
            Some(Inconclusive::TimingUncertaintyOverlapsBoundary)
        );
        assert_eq!(
            case.threshold_crossing.context("threshold")?.original_nanos,
            20 * SECOND
        );
        let mut near_boundary = self::case(20, 21)?;
        near_boundary
            .oracle
            .as_mut()
            .and_then(|oracle| oracle.availability.as_mut())
            .and_then(|availability| availability.utc_alignment.as_mut())
            .context("oracle clock alignment")?
            .total_uncertainty_nanos = 1;
        let assessment = assess(&near_boundary, false, true);
        assert_eq!(
            assessment.oracle_opportunity,
            Some(Interval {
                lower_nanos: -1,
                upper_nanos: 1,
            })
        );
        assert_eq!(
            assessment.insufficient_reason,
            Some(Inconclusive::TimingUncertaintyOverlapsBoundary)
        );
        Ok(())
    }

    #[test]
    fn missing_nominal_authored_and_out_of_window_boundaries_cannot_imply_failure() -> Result<()> {
        let mut case = case(14, 21)?;
        case.threshold_crossing = None;
        let observed = assess(&case, true, true);
        assert_eq!(observed.verdict, Verdict::InsufficientEvidence);
        assert_eq!(
            observed.insufficient_reason,
            Some(Inconclusive::SiteThresholdUnavailableOrUnqualified)
        );
        case.threshold_crossing = Some(time(20, Basis::NominalSArrival));
        assert_eq!(assess(&case, true, true).oracle_opportunity, None);
        case.threshold_crossing = Some(time(20, Basis::ObservedSiteThreshold));
        for basis in [
            Basis::AuthoredReplay,
            Basis::ProcessMonotonic,
            Basis::UnqualifiedUtc,
        ] {
            case.first_action.as_mut().context("action")?.presentation = time(21, basis);
            let observed = assess(&case, true, true);
            assert_eq!(observed.verdict, Verdict::InsufficientEvidence);
            assert_eq!(observed.actual_lead, None);
        }
        case.first_action.as_mut().context("action")?.presentation =
            time(25, Basis::ObservedClientPresentation);
        let oracle = case.oracle.as_mut().context("oracle")?;
        oracle.availability = Some(time(61, Basis::RecordedPacketAvailability));
        assert_eq!(assess(&case, true, true).oracle_opportunity, None);
        case.oracle.as_mut().context("oracle")?.availability =
            Some(time(14, Basis::AuthoredReplay));
        assert_eq!(
            assess(&case, true, true).verdict,
            Verdict::InsufficientEvidence
        );
        case.oracle.as_mut().context("oracle")?.availability =
            Some(time(14, Basis::RecordedPacketAvailability));
        case.evidence_class = EvidenceClass::HistoricalScientificReplay;
        assert_eq!(assess(&case, false, false).oracle_opportunity, None);
        case.evidence_class = EvidenceClass::ModeledLatencyReplay;
        case.oracle.as_mut().context("oracle")?.availability =
            Some(time(20, Basis::CaptureFittedPacketAvailability));
        assert_eq!(
            assess(&case, false, false).verdict,
            Verdict::NoAdvanceWarningUnderOracle
        );
        case.event_reference_sha256 = None;
        assert_eq!(
            assess(&case, false, false).insufficient_reason,
            Some(Inconclusive::EventReferenceUnavailable)
        );
        Ok(())
    }
}
