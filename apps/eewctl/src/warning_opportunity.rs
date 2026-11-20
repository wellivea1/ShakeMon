//! Offline site timing interpretation of an independently submitted oracle case.

use anyhow::{Context, Result, ensure};
use eew_backend::decision::BackendDecisionSnapshot;
use eew_core::{DecisionLifecycleLedgerHead, DecisionLifecycleRecord, DecisionLifecycleState};
use eew_domain::{ContentHash, EvidenceClass, UtcTimestamp};
use eew_protocol::{OpaqueId, Sha256Hex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path};

const CASE_SCHEMA: &str = "eew.warning-opportunity-case/1";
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

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Basis {
    ObservedSiteThreshold,
    RecordedPacketAvailability,
    CaptureFittedPacketAvailability,
    ObservedClientPresentation,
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
        let alignment = self.utc_alignment.as_ref()?;
        let nominal = self
            .original_nanos
            .checked_add(alignment.utc_minus_original_nanos)?;
        let radius = i64::try_from(alignment.total_uncertainty_nanos).ok()?;
        let lower_nanos = nominal.checked_sub(radius)?;
        let upper_nanos = nominal.checked_add(radius)?;
        (lower_nanos >= window[0].unix_nanos() && upper_nanos <= window[1].unix_nanos()).then_some(
            Interval {
                lower_nanos,
                upper_nanos,
            },
        )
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
    TimingUncertaintyOverlapsBoundary,
}

#[derive(Serialize)]
struct Assessment {
    verdict: Verdict,
    insufficient_reason: Option<Inconclusive>,
    oracle_opportunity: Option<Interval>,
    actual_lead: Option<Interval>,
}

fn assess(case: &Case, action_bound_to_run: bool) -> Assessment {
    if case.event_reference_sha256.is_none() {
        return Assessment {
            verdict: Verdict::InsufficientEvidence,
            insufficient_reason: Some(Inconclusive::EventReferenceUnavailable),
            oracle_opportunity: None,
            actual_lead: None,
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
        _ => {
            let reason = if threshold.is_none() {
                Inconclusive::SiteThresholdUnavailableOrUnqualified
            } else if oracle_opportunity.is_none() {
                Inconclusive::OracleAvailabilityUnavailableOrUnqualified
            } else if oracle_opportunity.is_some_and(|o| o.lower_nanos >= REQUIRED_LEAD_NANOS)
                && actual_lead.is_none()
            {
                Inconclusive::ClientPresentationUnavailableOrUnqualified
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
        case.schema_version == CASE_SCHEMA,
        "unsupported warning opportunity case schema"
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

    let action_bound_to_run = if let Some(action) = &case.first_action
        && case.event_reference_sha256.is_some()
        && action.decision_commit_sequence <= head.sequence
        && matches!(
            case.evidence_class,
            EvidenceClass::Prospective | EvidenceClass::CapturedLatencyReplay
        )
        && !snapshot.has_retained_unacknowledged_tail()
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
    let assessment = assess(&case, action_bound_to_run);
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
            let observed = assess(&case(oracle, action)?, bound);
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

        let outcome = assess(&case, true);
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
        let assessment = assess(&near_boundary, false);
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
        let observed = assess(&case, true);
        assert_eq!(observed.verdict, Verdict::InsufficientEvidence);
        assert_eq!(
            observed.insufficient_reason,
            Some(Inconclusive::SiteThresholdUnavailableOrUnqualified)
        );
        case.threshold_crossing = Some(time(20, Basis::NominalSArrival));
        assert_eq!(assess(&case, true).oracle_opportunity, None);
        case.threshold_crossing = Some(time(20, Basis::ObservedSiteThreshold));
        for basis in [
            Basis::AuthoredReplay,
            Basis::ProcessMonotonic,
            Basis::UnqualifiedUtc,
        ] {
            case.first_action.as_mut().context("action")?.presentation = time(21, basis);
            let observed = assess(&case, true);
            assert_eq!(observed.verdict, Verdict::InsufficientEvidence);
            assert_eq!(observed.actual_lead, None);
        }
        case.first_action.as_mut().context("action")?.presentation =
            time(25, Basis::ObservedClientPresentation);
        let oracle = case.oracle.as_mut().context("oracle")?;
        oracle.availability = Some(time(61, Basis::RecordedPacketAvailability));
        assert_eq!(assess(&case, true).oracle_opportunity, None);
        case.oracle.as_mut().context("oracle")?.availability =
            Some(time(14, Basis::AuthoredReplay));
        assert_eq!(assess(&case, true).verdict, Verdict::InsufficientEvidence);
        case.oracle.as_mut().context("oracle")?.availability =
            Some(time(14, Basis::RecordedPacketAvailability));
        case.evidence_class = EvidenceClass::HistoricalScientificReplay;
        assert_eq!(assess(&case, false).oracle_opportunity, None);
        case.evidence_class = EvidenceClass::ModeledLatencyReplay;
        case.oracle.as_mut().context("oracle")?.availability =
            Some(time(20, Basis::CaptureFittedPacketAvailability));
        assert_eq!(
            assess(&case, false).verdict,
            Verdict::NoAdvanceWarningUnderOracle
        );
        case.event_reference_sha256 = None;
        assert_eq!(
            assess(&case, false).insufficient_reason,
            Some(Inconclusive::EventReferenceUnavailable)
        );
        Ok(())
    }
}
