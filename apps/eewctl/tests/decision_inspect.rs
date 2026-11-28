//! Read-only decision diagnostics require retained anchors and preserve history.

use eew_backend::decision::{BackendDecision, BackendDecisionSettings};
use eew_core::{
    DecisionBasis, DecisionDraft, DecisionLifecycleCommand, DecisionLifecycleCommitReceipt,
    DecisionLifecycleLedgerHead, DecisionLifecycleProducer, DecisionPolicyClass, DecisionTargetRef,
    ManualClock,
};
use eew_domain::{
    ContentHash, DurationNanos, EvidenceClass, MonotonicTimestamp, ServerReceiptTimestamp,
    UtcTimestamp,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::Arc,
};
use tempfile::TempDir;

fn digest(value: u8) -> ContentHash {
    ContentHash::from_bytes([value; 32])
}
struct Fixture {
    temp: TempDir,
    registration: ContentHash,
    before: DecisionLifecycleLedgerHead,
    issue: DecisionLifecycleLedgerHead,
    head: DecisionLifecycleLedgerHead,
    checkpoint: ContentHash,
}
impl Fixture {
    fn root(&self) -> PathBuf {
        self.temp.path().join("decisions")
    }
}
async fn full_fixture() -> Result<Fixture, Box<dyn Error>> {
    full_fixture_with_content(false).await
}
fn content_bytes(value: u8) -> Vec<u8> {
    format!("decision-content-fixture-{value}").into_bytes()
}
fn reference_digest(value: u8, content: bool) -> ContentHash {
    if content {
        ContentHash::from_bytes(Sha256::digest(content_bytes(value)).into())
    } else {
        digest(value)
    }
}
async fn full_fixture_with_content(content: bool) -> Result<Fixture, Box<dyn Error>> {
    full_fixture_with_evidence_class(content, EvidenceClass::SyntheticFaultInjection, false).await
}

async fn full_fixture_with_evidence_class(
    content: bool,
    evidence_class: EvidenceClass,
    expire: bool,
) -> Result<Fixture, Box<dyn Error>> {
    let temp = TempDir::new()?;
    if content {
        let artifacts = temp.path().join("artifacts");
        fs::create_dir(&artifacts)?;
        for value in [3, 4, 5, 6, 8, 9] {
            fs::write(
                artifacts.join(format!("{}.bin", reference_digest(value, true).to_hex())),
                content_bytes(value),
            )?;
        }
    }
    let settings = BackendDecisionSettings {
        evidence_class,
        producer: DecisionLifecycleProducer {
            software_sha256: reference_digest(3, content),
            configuration_sha256: reference_digest(4, content),
        },
        max_decisions: 4,
        max_targets: 4,
        max_evidence_refs: 4,
        max_event_refs: 0,
        max_commits: if expire { 6 } else { 3 },
        max_storage_bytes: 1_048_576,
    };
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_000)?),
        MonotonicTimestamp::from_nanos(10),
    ));
    let mut manager = BackendDecision::open_or_create(
        temp.path().join("decisions"),
        settings,
        digest(1),
        digest(2),
        clock.clone(),
    )?;
    let before = manager.head();
    let registration = manager.registration_sha256();
    manager.submit(DecisionLifecycleCommand::Issue(DecisionDraft {
        basis: DecisionBasis {
            policy_sha256: reference_digest(5, content),
            evaluation_sha256: reference_digest(6, content),
            policy_class: DecisionPolicyClass::Human,
            targets: vec![DecisionTargetRef {
                identity_sha256: reference_digest(7, content),
                snapshot_sha256: reference_digest(8, content),
            }],
            evidence_refs: vec![reference_digest(9, content)],
            event_refs: vec![],
        },
        level: 1,
        lease: DurationNanos::from_nanos(100),
    }))?;
    let issued = next_commit(&mut manager).await?;
    let receipt = if expire {
        clock.advance(DurationNanos::from_nanos(100))?;
        manager.submit_expiry_if_due()?;
        next_commit(&mut manager).await?
    } else {
        issued.clone()
    };
    manager.close().await?;
    Ok(Fixture {
        temp,
        registration,
        before,
        issue: issued.head,
        head: receipt.head,
        checkpoint: receipt.checkpoint_sha256,
    })
}

async fn next_commit(
    manager: &mut BackendDecision,
) -> Result<DecisionLifecycleCommitReceipt, Box<dyn Error>> {
    Ok(
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(receipt) = manager.poll()? {
                    return Ok::<_, eew_backend::decision::BackendDecisionError>(receipt);
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await??,
    )
}
type RetainedFiles = Vec<(PathBuf, Vec<u8>)>;
fn verify_content(
    fixture: &Fixture,
    anchor: DecisionLifecycleLedgerHead,
    json: bool,
    extra: &[&str],
) -> Result<Output, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    command
        .current_dir(fixture.temp.path())
        .stdin(Stdio::null())
        .args([
            "--config",
            "missing.toml",
            "decision",
            "verify-content",
            "--root",
        ])
        .arg(fixture.root())
        .args([
            "--registration-sha256",
            &fixture.registration.to_hex(),
            "--acknowledged-sequence",
            &anchor.sequence.to_string(),
            "--acknowledged-commit-sha256",
            &anchor.commit_sha256.to_hex(),
            "--artifact-root",
        ])
        .arg(fixture.temp.path().join("artifacts"))
        .args(extra);
    if json {
        command.arg("--json");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(command.output()?)
}

#[tokio::test]
async fn content_cli_matches_all_declared_bytes_and_retains_unqualified_logical_identity()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture_with_content(true).await?;
    let original = retained(&fixture.root())?;
    let output = verify_content(&fixture, fixture.head, true, &[])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(
        result["schema_version"],
        "eewctl.decision-content-verification/1"
    );
    assert_eq!(result["status"], "all_declared_content_bytes_match");
    assert_eq!(
        result["reference_content"]["all_content_digests_match"],
        true
    );
    assert_eq!(
        result["reference_content"]["references"]
            .as_array()
            .ok_or("references")?
            .len(),
        6
    );
    assert_eq!(
        result["reference_content"]["unverified_target_identities"],
        serde_json::to_value(vec![reference_digest(7, true)])?
    );
    assert_eq!(
        result["acknowledged_head"],
        serde_json::to_value(fixture.head)?
    );
    for flag in [
        "reference_custody_verified",
        "policy_validity_verified",
        "clock_recovery_applied",
        "current_leases_evaluated",
        "scientific_policy_available",
        "warning_capability",
        "protective_action_capability",
    ] {
        assert_eq!(result[flag], false, "{flag}");
    }
    assert_eq!(result["read_only"], true);
    assert!(
        !String::from_utf8_lossy(&output.stdout)
            .contains(&fixture.temp.path().display().to_string())
    );
    assert_eq!(retained(&fixture.root())?, original);
    let text = verify_content(&fixture, fixture.head, false, &[])?;
    assert!(text.status.success());
    assert!(String::from_utf8_lossy(&text.stdout).contains("6/6 declared artifact digests match"));
    let bad_limits = verify_content(
        &fixture,
        fixture.head,
        true,
        &["--max-unique-references", "0"],
    )?;
    assert!(!bad_limits.status.success() && bad_limits.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&bad_limits.stderr)?["status"],
        "error"
    );
    assert_eq!(retained(&fixture.root())?, original);
    Ok(())
}

#[tokio::test]
async fn content_cli_reports_each_missing_or_mismatched_artifact_and_fails()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture_with_content(true).await?;
    let artifacts = fixture.temp.path().join("artifacts");
    fs::write(
        artifacts.join(format!("{}.bin", reference_digest(5, true).to_hex())),
        b"tampered policy",
    )?;
    fs::remove_file(artifacts.join(format!("{}.bin", reference_digest(6, true).to_hex())))?;
    let original = retained(&fixture.root())?;
    let output = verify_content(&fixture, fixture.head, true, &[])?;
    assert!(!output.status.success());
    assert!(output.stderr.is_empty());
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["status"], "content_verification_incomplete");
    let references = result["reference_content"]["references"]
        .as_array()
        .ok_or("references")?;
    assert_eq!(references.len(), 6);
    for (value, status) in [(5, "hash_mismatch"), (6, "missing")] {
        let expected = serde_json::to_value(reference_digest(value, true))?;
        assert_eq!(
            references
                .iter()
                .find(|row| row["sha256"] == expected)
                .ok_or("record")?["status"],
            status
        );
    }
    assert_eq!(
        result["reference_content"]["all_content_digests_match"],
        false
    );
    assert_eq!(retained(&fixture.root())?, original);
    Ok(())
}

#[tokio::test]
async fn content_cli_checks_verified_tail_without_acknowledgement_or_adoption()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture_with_content(true).await?;
    fs::remove_file(fixture.root().join("ack-0002.json"))?;
    let original = retained(&fixture.root())?;
    let output = verify_content(&fixture, fixture.before, true, &[])?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["has_unacknowledged_tail"], true);
    assert_eq!(
        result["acknowledged_head"],
        serde_json::to_value(fixture.before)?
    );
    assert_eq!(result["verified_head"], serde_json::to_value(fixture.head)?);
    assert_eq!(
        result["reference_content"]["all_content_digests_match"],
        true
    );
    assert!(
        result["reference_content"]["scope"]
            .as_str()
            .ok_or("scope")?
            .contains("verified_tail")
    );
    assert_eq!(retained(&fixture.root())?, original);
    let corrupt_anchor = DecisionLifecycleLedgerHead {
        commit_sha256: digest(99),
        ..fixture.before
    };
    let failed = verify_content(&fixture, corrupt_anchor, true, &[])?;
    assert!(!failed.status.success() && failed.stdout.is_empty());
    assert_eq!(retained(&fixture.root())?, original);
    Ok(())
}

fn retained(root: &Path) -> Result<RetainedFiles, Box<dyn Error>> {
    let mut files = Vec::new();
    for directory in [root.to_owned(), root.join("ledger")] {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                files.push((entry.path(), fs::read(entry.path())?));
            }
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}
fn inspect(
    root: &Path,
    registration: ContentHash,
    anchor: DecisionLifecycleLedgerHead,
    json: bool,
) -> Result<Output, Box<dyn Error>> {
    Ok(inspect_command(root, registration, anchor, json)?.output()?)
}

fn inspect_command(
    root: &Path,
    registration: ContentHash,
    anchor: DecisionLifecycleLedgerHead,
    json: bool,
) -> Result<Command, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    command
        .current_dir(root.parent().ok_or("parent")?)
        .stdin(Stdio::null())
        .args(["--config", "missing.toml", "decision", "inspect", "--root"])
        .arg(root)
        .args([
            "--registration-sha256",
            &registration.to_hex(),
            "--acknowledged-sequence",
            &anchor.sequence.to_string(),
            "--acknowledged-commit-sha256",
            &anchor.commit_sha256.to_hex(),
        ]);
    if json {
        command.arg("--json");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    Ok(command)
}

#[tokio::test]
async fn warning_review_uses_pinned_case_and_acknowledged_site_without_mutation()
-> Result<(), Box<dyn Error>> {
    const SECOND: i64 = 1_000_000_000;
    // An authored test of the interface for qualified captured-latency inputs.
    let fixture =
        full_fixture_with_evidence_class(false, EvidenceClass::CapturedLatencyReplay, true).await?;
    let original = retained(&fixture.root())?;
    let path = fixture.temp.path().join("warning-case.json");
    let timing = |basis: &str, seconds: i64| {
        json!({
            "basis":basis, "original_nanos":seconds * SECOND,
            "source_sha256":digest(11).to_hex(), "clock_identity_sha256":digest(12).to_hex(),
            "utc_alignment":{
                "reference_sha256":digest(13).to_hex(), "utc_minus_original_nanos":0,
                "total_uncertainty_nanos":20,
            }
        })
    };
    let mut case = json!({
        "schema_version":"eew.warning-opportunity-case/1",
        "decision_registration_sha256":fixture.registration.to_hex(),
        "acknowledged_sequence":fixture.head.sequence,
        "acknowledged_commit_sha256":fixture.head.commit_sha256.to_hex(),
        "evidence_class":"captured_latency_replay",
        "event_reference_sha256":digest(14).to_hex(),
        "event_window_utc_nanos":[SECOND, 60 * SECOND],
        "target_identity_sha256":digest(7).to_hex(),
        "target_snapshot_sha256":digest(8).to_hex(),
        "threshold_definition_sha256":digest(5).to_hex(),
        "threshold_crossing":timing("observed_site_threshold", 20),
        "oracle":{
            "rule_id":"four-independent-p-arrivals/1",
            "registration_sha256":digest(16).to_hex(),
            "availability":timing("recorded_packet_availability", 15),
        },
        "first_action":{
            "decision_commit_sequence":fixture.issue.sequence,
            "decision_commit_sha256":fixture.issue.commit_sha256.to_hex(),
            "decision_evaluation_sha256":digest(6).to_hex(),
            "presentation":timing("observed_client_presentation", 21),
        },
    });
    let review =
        |case: &Value, expected_sha256: Option<ContentHash>| -> Result<Output, Box<dyn Error>> {
            let bytes = serde_json::to_vec(case)?;
            fs::write(&path, &bytes)?;
            let sha = expected_sha256
                .unwrap_or_else(|| ContentHash::from_bytes(Sha256::digest(bytes).into()));
            Ok(
                inspect_command(&fixture.root(), fixture.registration, fixture.head, true)?
                    .arg("--warning-review")
                    .arg(&path)
                    .args(["--warning-review-sha256", &sha.to_hex()])
                    .output()?,
            )
        };
    let report = |case: &Value| -> Result<Value, Box<dyn Error>> {
        let result = review(case, None)?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let output: Value = serde_json::from_slice(&result.stdout)?;
        assert_eq!(output["records_as_recorded"][0]["state"], "expired");
        assert_eq!(
            output["checkpoint_sha256"],
            serde_json::to_value(fixture.checkpoint)?
        );
        let warning = output["warning_opportunity"].clone();
        assert_eq!(warning["inputs_as_submitted"], *case);
        assert_eq!(warning["prospective_metrics_eligible"], false);
        assert_eq!(warning["warning_capability"], false);
        Ok(warning)
    };

    let delayed = report(&case)?;
    assert_eq!(delayed["acknowledged_site_evaluation_matches"], true);
    assert!(
        delayed["assessment"]
            .get("client_no_action_coverage")
            .is_none()
    );
    assert_eq!(
        delayed["assessment"]["verdict"],
        "avoidable_processing_or_delivery_delay"
    );
    assert_eq!(
        delayed["assessment"]["actual_lead"]["upper_nanos"],
        -SECOND + 40
    );
    case["first_action"]["decision_commit_sha256"] = json!(digest(99).to_hex());
    assert_eq!(
        report(&case)?["assessment"]["verdict"],
        "insufficient_evidence"
    );
    case["first_action"]["decision_commit_sha256"] = json!(fixture.issue.commit_sha256.to_hex());

    case["first_action"]["presentation"]["basis"] = json!("authored_replay");
    assert_eq!(
        report(&case)?["assessment"]["verdict"],
        "insufficient_evidence"
    );
    case["first_action"]["presentation"]["basis"] = json!("observed_client_presentation");
    case["target_snapshot_sha256"] = json!(digest(99).to_hex());
    let mismatch = report(&case)?;
    assert_eq!(mismatch["acknowledged_site_evaluation_matches"], false);
    assert_eq!(mismatch["assessment"]["verdict"], "insufficient_evidence");
    assert!(mismatch["assessment"]["actual_lead"].is_null());
    case["target_snapshot_sha256"] = json!(digest(8).to_hex());
    case["threshold_definition_sha256"] = json!(digest(99).to_hex());
    assert_eq!(
        report(&case)?["assessment"]["verdict"],
        "insufficient_evidence"
    );
    case["threshold_definition_sha256"] = json!(digest(5).to_hex());
    case["oracle"]["availability"] = timing("recorded_packet_availability", 22);
    assert_eq!(
        report(&case)?["assessment"]["verdict"],
        "no_advance_warning_under_oracle"
    );
    let changed_hash = review(&case, Some(digest(99)))?;
    assert!(!changed_hash.status.success() && changed_hash.stdout.is_empty());
    case["acknowledged_sequence"] = json!(fixture.before.sequence);
    let changed_scope = review(&case, None)?;
    assert!(!changed_scope.status.success() && changed_scope.stdout.is_empty());
    assert_eq!(retained(&fixture.root())?, original);
    Ok(())
}

#[tokio::test]
async fn warning_review_distinguishes_covered_no_action_from_unknown_and_no_advance()
-> Result<(), Box<dyn Error>> {
    const SECOND: i64 = 1_000_000_000;
    // Authored control for an acknowledged decision and a declared no-action observation.
    let fixture =
        full_fixture_with_evidence_class(false, EvidenceClass::CapturedLatencyReplay, false)
            .await?;
    let original = retained(&fixture.root())?;
    let path = fixture.temp.path().join("warning-coverage-case.json");
    let alignment = |offset| {
        json!({
            "reference_sha256":digest(13).to_hex(), "utc_minus_original_nanos":offset,
            "total_uncertainty_nanos":20,
        })
    };
    let timing = |basis, seconds| {
        json!({
            "basis":basis, "original_nanos":seconds * SECOND,
            "source_sha256":digest(11).to_hex(), "clock_identity_sha256":digest(12).to_hex(),
            "utc_alignment":alignment(0),
        })
    };
    let mut case = json!({
        "schema_version":"eew.warning-opportunity-case/2",
        "decision_registration_sha256":fixture.registration.to_hex(),
        "acknowledged_sequence":fixture.head.sequence,
        "acknowledged_commit_sha256":fixture.head.commit_sha256.to_hex(),
        "evidence_class":"captured_latency_replay",
        "event_reference_sha256":digest(14).to_hex(),
        "event_window_utc_nanos":[SECOND, 60 * SECOND],
        "target_identity_sha256":digest(7).to_hex(),
        "target_snapshot_sha256":digest(8).to_hex(),
        "threshold_definition_sha256":digest(5).to_hex(),
        "threshold_crossing":timing("observed_site_threshold", 20_i64),
        "oracle":{
            "rule_id":"four-independent-p-arrivals/1",
            "registration_sha256":digest(16).to_hex(),
            "availability":timing("recorded_packet_availability", 15_i64),
        },
        "first_action":null,
        "client_no_action_observation":{
            "basis":"observed_client_no_action", "client_identity_sha256":digest(17).to_hex(),
            "source_sha256":digest(18).to_hex(), "clock_identity_sha256":digest(19).to_hex(),
            "original_interval_nanos":[-20, 19 * SECOND + 40],
            "utc_alignment":alignment(SECOND), "continuity":"continuous",
        },
    });
    let review = |case: &Value, anchor| -> Result<Output, Box<dyn Error>> {
        let bytes = serde_json::to_vec(case)?;
        fs::write(&path, &bytes)?;
        let sha = ContentHash::from_bytes(Sha256::digest(bytes).into());
        Ok(
            inspect_command(&fixture.root(), fixture.registration, anchor, true)?
                .arg("--warning-review")
                .arg(&path)
                .args(["--warning-review-sha256", &sha.to_hex()])
                .output()?,
        )
    };
    let report = |case: &Value, anchor| -> Result<Value, Box<dyn Error>> {
        let result = review(case, anchor)?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let output: Value = serde_json::from_slice(&result.stdout)?;
        let warning = &output["warning_opportunity"];
        assert_eq!(warning["inputs_as_submitted"], *case);
        for flag in [
            "acknowledged_site_evaluation_matches",
            "reference_artifacts_independently_verified",
            "prospective_metrics_eligible",
            "warning_capability",
        ] {
            assert_eq!(warning[flag], false, "{flag}");
        }
        assert_eq!(output["protective_action_capability"], false);
        assert!(warning["assessment"]["actual_lead"].is_null());
        Ok(warning["assessment"].clone())
    };

    let covered = report(&case, fixture.head)?;
    assert_eq!(
        covered["verdict"],
        "no_client_action_despite_oracle_opportunity"
    );
    let coverage = &covered["client_no_action_coverage"];
    assert_eq!(coverage["status"], "complete_through_threshold");
    assert_eq!(coverage["start_utc"]["upper_nanos"], SECOND);
    assert_eq!(coverage["end_utc"]["lower_nanos"], 20 * SECOND + 20);

    for (field, value, status) in [
        (
            "original_interval_nanos",
            json!([-19, 19 * SECOND + 40]),
            "observation_does_not_cover_window",
        ),
        (
            "original_interval_nanos",
            json!([-20, 19 * SECOND + 39]),
            "observation_does_not_cover_window",
        ),
        (
            "original_interval_nanos",
            json!([1, 0]),
            "observation_clock_unqualified",
        ),
        (
            "original_interval_nanos",
            json!([i64::MIN, i64::MAX]),
            "observation_clock_unqualified",
        ),
        ("continuity", json!("incomplete"), "observation_incomplete"),
        (
            "basis",
            json!("authored_replay"),
            "observation_basis_unqualified",
        ),
        (
            "utc_alignment",
            Value::Null,
            "observation_clock_unqualified",
        ),
    ] {
        let mut invalid = case.clone();
        invalid["client_no_action_observation"][field] = value;
        let result = report(&invalid, fixture.head)?;
        assert_eq!(result["verdict"], "insufficient_evidence", "{field}");
        assert_eq!(
            result["insufficient_reason"], "client_no_action_coverage_unavailable_or_unqualified",
            "{field}"
        );
        assert_eq!(
            result["client_no_action_coverage"]["status"], status,
            "{field}"
        );
    }
    let mut wrong_scope = case.clone();
    wrong_scope["evidence_class"] = json!("prospective");
    let mismatch = report(&wrong_scope, fixture.head)?;
    assert_eq!(mismatch["verdict"], "insufficient_evidence");
    assert_eq!(
        mismatch["client_no_action_coverage"]["status"],
        "decision_scope_unqualified"
    );
    let mut absent_threshold = case.clone();
    absent_threshold["threshold_crossing"] = Value::Null;
    let missing = report(&absent_threshold, fixture.head)?;
    assert_eq!(missing["verdict"], "insufficient_evidence");
    assert_eq!(
        missing["client_no_action_coverage"]["status"],
        "site_threshold_unqualified"
    );
    let mut tail = case.clone();

    case["oracle"]["availability"] = timing("recorded_packet_availability", 21_i64);
    let no_advance = report(&case, fixture.head)?;
    assert_eq!(no_advance["verdict"], "no_advance_warning_under_oracle");
    assert_eq!(
        no_advance["client_no_action_coverage"]["status"],
        "complete_through_threshold"
    );

    let mut conflicting = case.clone();
    conflicting["first_action"] = json!({
        "decision_commit_sequence":fixture.issue.sequence,
        "decision_commit_sha256":fixture.issue.commit_sha256.to_hex(),
        "decision_evaluation_sha256":digest(6).to_hex(),
        "presentation":timing("observed_client_presentation", 16_i64),
    });
    let conflict = review(&conflicting, fixture.head)?;
    assert!(!conflict.status.success() && conflict.stdout.is_empty());
    case["schema_version"] = json!("eew.warning-opportunity-case/1");
    let legacy = review(&case, fixture.head)?;
    assert!(!legacy.status.success() && legacy.stdout.is_empty());
    assert_eq!(retained(&fixture.root())?, original);

    fs::remove_file(fixture.root().join("ack-0002.json"))?;
    let original_tail = retained(&fixture.root())?;
    tail["acknowledged_sequence"] = json!(fixture.before.sequence);
    tail["acknowledged_commit_sha256"] = json!(fixture.before.commit_sha256.to_hex());
    let unacknowledged = report(&tail, fixture.before)?;
    assert_eq!(
        unacknowledged["client_no_action_coverage"]["status"],
        "decision_scope_unqualified"
    );
    assert_eq!(unacknowledged["verdict"], "insufficient_evidence");
    assert_eq!(retained(&fixture.root())?, original_tail);
    Ok(())
}

#[tokio::test]
async fn cli_reads_full_recorded_decisions_without_recovery_and_requires_correct_anchors()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture().await?;
    let original = retained(&fixture.root())?;
    let output = inspect(&fixture.root(), fixture.registration, fixture.head, true)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["schema_version"], "eewctl.decision-snapshot/1");
    assert_eq!(result["verified_head"], serde_json::to_value(fixture.head)?);
    assert_eq!(
        result["acknowledged_head"],
        serde_json::to_value(fixture.head)?
    );
    assert_eq!(
        result["checkpoint_sha256"],
        serde_json::to_value(fixture.checkpoint)?
    );
    assert_eq!(
        result["records_as_recorded"]
            .as_array()
            .ok_or("records")?
            .len(),
        1
    );
    assert_eq!(result["records_as_recorded"][0]["state"], "active");
    assert_eq!(
        result["records_as_recorded"][0]["basis"]["policy_sha256"],
        serde_json::to_value(digest(5))?
    );
    assert_eq!(result["has_unacknowledged_tail"], false);
    assert_eq!(result["read_only"], true);
    for flag in [
        "clock_recovery_applied",
        "current_leases_evaluated",
        "policy_references_verified",
        "scientific_policy_available",
        "warning_capability",
        "protective_action_capability",
    ] {
        assert_eq!(result[flag], false, "{flag}");
    }
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains(&fixture.root().display().to_string())
    );
    assert_eq!(retained(&fixture.root())?, original);
    let text = inspect(&fixture.root(), fixture.registration, fixture.head, false)?;
    assert!(text.status.success());
    assert!(String::from_utf8_lossy(&text.stdout).contains("1 recorded decisions"));
    assert!(String::from_utf8_lossy(&text.stdout).contains("current leases unevaluated"));
    for (registration, anchor) in [
        (digest(99), fixture.head),
        (
            fixture.registration,
            DecisionLifecycleLedgerHead {
                commit_sha256: digest(99),
                ..fixture.head
            },
        ),
    ] {
        let failed = inspect(&fixture.root(), registration, anchor, true)?;
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert_eq!(
            serde_json::from_slice::<Value>(&failed.stderr)?["status"],
            "error"
        );
        assert_eq!(retained(&fixture.root())?, original);
    }
    Ok(())
}

#[tokio::test]
async fn cli_exposes_unacknowledged_tail_without_adoption_and_never_creates_absent_roots()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture().await?;
    fs::remove_file(fixture.root().join("ack-0002.json"))?;
    let original = retained(&fixture.root())?;
    let output = inspect(&fixture.root(), fixture.registration, fixture.before, true)?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(result["verified_head"], serde_json::to_value(fixture.head)?);
    assert_eq!(
        result["acknowledged_head"],
        serde_json::to_value(fixture.before)?
    );
    assert_eq!(result["has_unacknowledged_tail"], true);
    assert_eq!(retained(&fixture.root())?, original);
    let absent = fixture.temp.path().join("absent");
    assert!(
        !inspect(&absent, fixture.registration, fixture.before, true)?
            .status
            .success()
    );
    assert!(!absent.exists());
    Ok(())
}

#[tokio::test]
async fn cli_refuses_corrupt_history_and_active_writer_without_success_output()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture().await?;
    let held = BackendDecision::read_snapshot(fixture.root(), fixture.registration, fixture.head)?;
    let failed = inspect(&fixture.root(), fixture.registration, fixture.head, true)?;
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    drop(held);
    fs::write(
        fixture.root().join("ack-0001.json"),
        b"corrupt authored control",
    )?;
    let original = retained(&fixture.root())?;
    let failed = inspect(&fixture.root(), fixture.registration, fixture.head, true)?;
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    assert_eq!(retained(&fixture.root())?, original);
    Ok(())
}

fn stopped_command(
    root: &Path,
    registration: ContentHash,
    head: DecisionLifecycleLedgerHead,
    operation: &str,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_eewctl"));
    command
        .stdin(Stdio::null())
        .args([
            "--json",
            "--config",
            "missing.toml",
            "decision",
            operation,
            "--root",
        ])
        .arg(root)
        .args([
            "--registration-sha256",
            &registration.to_hex(),
            "--acknowledged-sequence",
            &head.sequence.to_string(),
            "--acknowledged-commit-sha256",
            &head.commit_sha256.to_hex(),
        ]);
    command
}

#[tokio::test]
async fn continuation_cli_retains_full_history_and_audits_predecessor_bytes()
-> Result<(), Box<dyn Error>> {
    let fixture = full_fixture_with_content(true).await?;
    let original = retained(&fixture.root())?;
    let child = fixture.temp.path().join("successor");
    let mut continuation = stopped_command(
        &fixture.root(),
        fixture.registration,
        fixture.before,
        "continue",
    );
    continuation.arg("--destination").arg(&child).args([
        "--software-sha256",
        &reference_digest(3, true).to_hex(),
        "--configuration-sha256",
        &reference_digest(4, true).to_hex(),
    ]);
    let result = continuation.output()?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let output: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(output["schema_version"], "eewctl.decision-continuation/1");
    assert_eq!(output["generation"], 1);
    assert_eq!(
        output["checkpoint_sha256"],
        serde_json::to_value(fixture.checkpoint)?
    );
    assert_eq!(output["source_closed_for_continuation"], true);
    assert_eq!(output["clock_recovery_applied"], false);
    assert_eq!(output["warning_capability"], false);
    let registration: ContentHash = serde_json::from_value(output["registration_sha256"].clone())?;
    let head: DecisionLifecycleLedgerHead =
        serde_json::from_value(output["acknowledged_head"].clone())?;
    for (path, bytes) in &original {
        assert_eq!(fs::read(path)?, *bytes);
    }
    let source_after = retained(&fixture.root())?;
    let child_before = retained(&child)?;
    let retry = continuation.output()?;
    assert!(retry.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&retry.stdout)?, output);
    let refusal = stopped_command(&child, registration, head, "inspect").output()?;
    assert!(!refusal.status.success());
    assert!(refusal.stdout.is_empty());
    let inspected = stopped_command(&child, registration, head, "inspect")
        .arg("--predecessor-root")
        .arg(fixture.root())
        .output()?;
    assert!(inspected.status.success());
    let inspected: Value = serde_json::from_slice(&inspected.stdout)?;
    assert_eq!(inspected["schema_version"], "eewctl.decision-snapshot/2");
    assert_eq!(inspected["generation"], 1);
    assert_eq!(inspected["checkpoint_sha256"], output["checkpoint_sha256"]);
    let mut audit = stopped_command(&child, registration, head, "verify-content");
    audit
        .arg("--predecessor-root")
        .arg(fixture.root())
        .arg("--artifact-root")
        .arg(fixture.temp.path().join("artifacts"));
    let result = audit.output()?;
    assert!(result.status.success());
    let result: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(
        result["schema_version"],
        "eewctl.decision-content-verification/2"
    );
    assert_eq!(result["reference_content"]["retained_commits"], 4);
    assert_eq!(result["reference_content"]["retained_journals"], 2);
    assert_eq!(
        result["reference_content"]["all_content_digests_match"],
        true
    );
    assert_eq!(retained(&fixture.root())?, source_after);
    assert_eq!(retained(&child)?, child_before);
    fs::write(
        fixture
            .root()
            .join("ledger/commit-00000000000000000001.json"),
        b"corrupt old journal",
    )?;
    let corrupt = audit.output()?;
    assert!(!corrupt.status.success());
    assert!(corrupt.stdout.is_empty());
    Ok(())
}
