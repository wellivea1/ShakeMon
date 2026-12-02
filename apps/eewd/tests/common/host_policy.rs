//! Independently read the acknowledged revisions and original evidence from the daemon.
#[path = "host_policy_canonical.rs"]
mod canonical;
#[path = "host_policy_grids.rs"]
mod grids;
use super::*;
use eew_backend::decision::{BackendDecision, DecisionView};
use eew_core::{ClockReading, DecisionAction, DecisionLifecycleRecord};
use std::{path::PathBuf, time::Duration};
use time::OffsetDateTime;

fn selection(root: &Path, name: &str, document: &Value) -> Result<Value, Box<dyn Error>> {
    let path = root.join(format!("{name}.json"));
    let bytes = serde_json::to_vec(document)?;
    fs::write(&path, &bytes)?;
    Ok(
        json!({"path":path,"sha256":format!("{:x}",Sha256::digest(bytes)),"authority":format!("authored.regional.{name}")}),
    )
}

fn cut_directory(directory: &Path, ordinal: u64, cuts_per_epoch: Option<u64>) -> PathBuf {
    cuts_per_epoch.map_or_else(
        || directory.to_path_buf(),
        |count| directory.join(format!("epoch-{:04}", (ordinal - 1) / count)),
    )
}

async fn wait_for_expiry(directory: &Path, cuts_per_epoch: Option<u64>) -> Result<(), PeerError> {
    tokio::time::timeout(Duration::from_secs(6), async {
        let maximum = cuts_per_epoch.map_or(512, |count| count * 16);
        for ordinal in 1..=maximum {
            let path = cut_directory(directory, ordinal, cuts_per_epoch)
                .join(format!("cut-{ordinal:08}.json"));
            while !path.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let cut: Value = serde_json::from_slice(&fs::read(path)?)?;
            let revisions = cut["decision_revisions"]
                .as_array()
                .ok_or("missing decision revisions")?;
            if revisions.iter().any(|r| r["action"] == "expire") {
                return Ok(());
            }
        }
        Err("authored policy cut bound reached before expiry".into())
    })
    .await?
}

pub(super) fn policy_selection(root: &Path) -> Result<Value, Box<dyn Error>> {
    policy_selection_with_lease(root, 250_000_000)
}

pub(super) fn policy_selection_with_lease(
    root: &Path,
    maximum_lease_nanos: u64,
) -> Result<Value, Box<dyn Error>> {
    let time = "2017-01-01T00:00:00Z";
    selection(
        root,
        "policy",
        &json!({
            "site":{"schema_version":eew_protocol::MONITORED_SITE_STATE_SCHEMA,"site_id":"authored.host",
                "revision":1,"label":"Authored host policy site","latitude_degrees":34.0,"longitude_degrees":-118.0,
                "horizontal_uncertainty_metres":0.0,"location_source":"manual","acquired_utc":time,"persistence":"session_only",
                "privacy":"private_local_exact","active":true,"created_utc":time,"updated_utc":time,"local_decision_profile_id":"test.peak"},
            "policy":{"profiles":[{"policy_id":"test.peak","policy_class":"human","measure":"pga","rule":{"kind":"observed_finite_window"},
                "levels":[{"ordinal":1,"issue_score":0.000001,"retain_score":0.0000008}],"maximum_lease_nanos":maximum_lease_nanos}]},
            "evidence_class":"component_only"
        }),
    )
}

#[tokio::test]
async fn fresh_authored_waveforms_issue_and_expire_through_the_daemon() -> Result<(), Box<dyn Error>>
{
    run_authored(AuthoredStop::Complete, None, None, None).await
}

#[tokio::test]
async fn ordinary_regional_monitor_publishes_acknowledged_site_decisions()
-> Result<(), Box<dyn Error>> {
    run_authored(
        AuthoredStop::Monitor(MonitorCheck::Expiry),
        None,
        None,
        None,
    )
    .await
}

#[tokio::test]
async fn ordinary_regional_monitor_publishes_a_scored_below_threshold_cut()
-> Result<(), Box<dyn Error>> {
    run_authored(AuthoredStop::Monitor(MonitorCheck::Quiet), None, None, None).await
}

#[tokio::test]
async fn ordinary_regional_monitor_preserves_cancellation_on_reconnect()
-> Result<(), Box<dyn Error>> {
    run_authored(
        AuthoredStop::Monitor(MonitorCheck::Cancellation),
        None,
        None,
        None,
    )
    .await
}

#[tokio::test]
async fn unacknowledged_policy_commit_never_publishes_a_timed_revision()
-> Result<(), Box<dyn Error>> {
    run_authored(AuthoredStop::FailAcknowledgement, None, None, None).await
}

#[tokio::test]
async fn bounded_projection_replays_original_batches_and_preserves_issue_and_expiry()
-> Result<(), Box<dyn Error>> {
    run_authored(AuthoredStop::Complete, Some(500), None, None).await
}

#[tokio::test]
async fn scoped_direct_motion_journal_replays_the_signed_policy_source()
-> Result<(), Box<dyn Error>> {
    run_authored(AuthoredStop::Complete, None, Some(2), None).await
}

#[tokio::test]
async fn scoped_policy_publication_preserves_original_revisions_across_epochs()
-> Result<(), Box<dyn Error>> {
    // A slow authored peer can service both a grid and an expiry before the
    // next input. Keep the rotation check distinct from total-cut exhaustion.
    run_authored(AuthoredStop::Complete, Some(500), Some(2), Some(4)).await
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum AuthoredStop {
    Complete,
    Monitor(MonitorCheck),
    FailAcknowledgement,
    KillBeforeAcknowledgement,
    KillBeforeCut,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MonitorCheck {
    Expiry,
    Cancellation,
    Quiet,
}

const CANCELLATION_RETAIN_SCORE: f64 = 29.2;

impl AuthoredStop {
    fn interrupted(self) -> bool {
        matches!(self, Self::KillBeforeAcknowledgement | Self::KillBeforeCut)
    }
}

#[tokio::test]
async fn killed_policy_producer_retains_commit_before_acknowledgement() -> Result<(), Box<dyn Error>>
{
    run_authored(
        AuthoredStop::KillBeforeAcknowledgement,
        Some(500),
        Some(2),
        Some(8),
    )
    .await
}

#[tokio::test]
async fn killed_policy_producer_retains_acknowledgement_before_cut() -> Result<(), Box<dyn Error>> {
    run_authored(AuthoredStop::KillBeforeCut, Some(500), Some(2), Some(8)).await
}

async fn run_authored(
    stop: AuthoredStop,
    interval_millis: Option<u64>,
    journal_epochs: Option<u8>,
    policy_epoch_cuts: Option<u64>,
) -> Result<(), Box<dyn Error>> {
    let temporary = TempDir::new()?;
    let ack_fault = stop == AuthoredStop::FailAcknowledgement;
    let monitor = if let AuthoredStop::Monitor(check) = stop {
        Some(check)
    } else {
        None
    };
    let destination = if monitor == Some(MonitorCheck::Expiry) {
        "EEW_AUTHORED_CURRENT_SITE_MONITOR_DIRECTORY"
    } else if monitor == Some(MonitorCheck::Quiet) {
        "EEW_AUTHORED_QUIET_SITE_MONITOR_DIRECTORY"
    } else if monitor == Some(MonitorCheck::Cancellation) {
        "EEW_AUTHORED_CANCELLED_SITE_MONITOR_DIRECTORY"
    } else if stop == AuthoredStop::KillBeforeAcknowledgement {
        "EEW_HOST_POLICY_KILL_BEFORE_ACK_DIRECTORY"
    } else if stop == AuthoredStop::KillBeforeCut {
        "EEW_HOST_POLICY_KILL_BEFORE_CUT_DIRECTORY"
    } else if ack_fault {
        "EEW_HOST_POLICY_ACK_FAULT_TEST_DIRECTORY"
    } else if policy_epoch_cuts.is_some() {
        "EEW_HOST_POLICY_SCOPED_PUBLICATION_TEST_DIRECTORY"
    } else if journal_epochs.is_some() {
        "EEW_HOST_POLICY_SCOPED_MOTION_TEST_DIRECTORY"
    } else if interval_millis.is_some() {
        "EEW_HOST_POLICY_CADENCED_TEST_DIRECTORY"
    } else {
        "EEW_HOST_POLICY_TEST_DIRECTORY"
    };
    let retained = std::env::var_os(destination).map(std::path::PathBuf::from);
    if let Some(directory) = &retained {
        fs::create_dir(directory)?;
    }
    let root = retained.as_deref().unwrap_or(temporary.path());
    let can_hold_input = matches!(
        monitor,
        Some(MonitorCheck::Quiet | MonitorCheck::Cancellation)
    );
    let server = TcpListener::bind("127.0.0.1:0").await?;
    let port = server.local_addr()?.port();
    let path = pooled_descriptor(
        root,
        port,
        port,
        &["REG01", "REG02"],
        &metadata("2000", "Authored private host policy"),
    )?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["stations"]
        .as_array_mut()
        .ok_or("stations")?
        .truncate(1);
    config["connections"]
        .as_array_mut()
        .ok_or("connections")?
        .truncate(1);
    config["station_queue_capacity"] = json!(32);
    config["verified_station_assembly"] = json!({"maximum_wait_nanos":2_000_000_000_u64,
        "release":"complete_triplet_or_deadline","triplets":[["FDSN:XF_REG01_00_H_H_Z","FDSN:XF_REG01_00_H_H_N","FDSN:XF_REG01_00_H_H_E"]]});
    let mut grid = selection(
        root,
        "grid",
        &json!({
            "grid":{"grid_id":"host.test","crs":"EPSG:4326","rows":3,"columns":3,"min_latitude_deg":33.95,"max_latitude_deg":34.05,"min_longitude_deg":-118.05,"max_longitude_deg":-117.95},
            "radius_km":25.0,"decay_exponent":1.0,"extrapolation_radius_km":12.0,"maximum_data_age_nanos":60_000_000_000_u64
        }),
    )?;
    grid["maximum_cell_comparisons"] = json!(100_000);
    config["verified_direct_motion"] = grid;
    if let Some(maximum) = journal_epochs {
        config["verified_direct_motion_journal_maximum_epochs"] = json!(maximum);
    }
    if let Some(interval_millis) = interval_millis {
        config["verified_direct_motion_interval_millis"] = json!(interval_millis);
    }
    let registry = root.join("sites.json");
    config["verified_observed_policy"] = if let Some(check) = monitor {
        policy_selection_with_lease(root, 1_500_000_000)?;
        let mut policy: Value = serde_json::from_slice(&fs::read(root.join("policy.json"))?)?;
        policy["site"]["site_id"] = json!("site.local.00000000000000000001");
        policy["site"]["persistence"] = json!("local_file");
        let thresholds = match check {
            MonitorCheck::Quiet => Some((1_000.0, 800.0)),
            // The authored series starts above 30, stays above retention through
            // several updates, and then drops below retention on a fresh grid.
            MonitorCheck::Cancellation => Some((30.0, CANCELLATION_RETAIN_SCORE)),
            MonitorCheck::Expiry => None,
        };
        if let Some((issue, retain)) = thresholds {
            policy["policy"]["profiles"][0]["levels"][0] =
                json!({"ordinal": 1, "issue_score": issue, "retain_score": retain});
        }
        if check == MonitorCheck::Quiet {
            let configured: eew_protocol::MonitoredSite =
                serde_json::from_value(policy["site"].clone())?;
            let mut site_file = eew_backend::SiteRegistry::load_local_file(&registry, 16)?;
            let saved = site_file.create(configured.as_draft(), configured.created_utc)?;
            assert_eq!(saved, configured);
        } else {
            fs::write(
                &registry,
                serde_json::to_vec(&json!({
                    "schema_version": eew_backend::site::SITE_REGISTRY_SCHEMA,
                    "next_site_number": 2,
                    "sites": [policy["site"]]
                }))?,
            )?;
        }
        selection(root, "policy", &policy)?
    } else {
        policy_selection(root)?
    };
    if let Some(cuts) = policy_epoch_cuts {
        config["verified_observed_policy_publication_epochs"] =
            json!({"maximum_epochs":16,"cuts_per_epoch":cuts});
    }
    fs::write(&path, serde_json::to_vec(&config)?)?;
    const SECONDS: u8 = 22;
    replace_profile_limits(
        &path,
        "max_records = 18",
        if monitor.is_some() {
            "max_records = 70"
        } else {
            "max_records = 66"
        },
    )?;
    replace_profile_limits(&path, "max_file_count = 64", "max_file_count = 256")?;
    replace_profile_limits(
        &path,
        "max_original_payload_bytes = 32768",
        "max_original_payload_bytes = 1048576",
    )?;
    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        "max_duration_millis = 30000",
    )?;
    let run = root.join("runs/a");
    let publication = run.join("regional-observed-policy");
    let start = OffsetDateTime::now_utc() - time::Duration::seconds(i64::from(SECONDS) + 1);
    let mut frames = Vec::new();
    for second in 0..SECONDS {
        let time = start + time::Duration::seconds(i64::from(second));
        let stamp = NanoTime {
            year: u16::try_from(time.year())?,
            day: time.ordinal(),
            hour: time.hour(),
            minute: time.minute(),
            second: time.second(),
            nanosecond: 0,
        };
        for (k, channel) in CHANNELS.iter().enumerate() {
            let seq = u64::from(second) * 3 + u64::try_from(k)? + 1;
            let samples = (0..100)
                .map(|i| ((i * 17 + i32::from(second) * 13) % 23 - 11) * 200)
                .collect();
            frames.push(regional_fixture::encode_frame(
                "REG01", channel, stamp, seq, samples,
            )?);
        }
    }
    let journal = run.join("regional.jsonl");
    let (crash, mut crash_ready) = tokio::sync::oneshot::channel();
    let peer_publication = publication.clone();
    let blocker = match stop {
        AuthoredStop::Complete | AuthoredStop::Monitor(_) => None,
        AuthoredStop::FailAcknowledgement | AuthoredStop::KillBeforeAcknowledgement => {
            Some(publication.join("decisions/ack-0002.json"))
        }
        AuthoredStop::KillBeforeCut => {
            Some(cut_directory(&publication, 2, policy_epoch_cuts).join("cut-00000002.json"))
        }
    };
    let peer_blocker = blocker.clone();
    let (monitor_connected, start_input) = tokio::sync::oneshot::channel();
    let (hold_input, mut hold_requested) = tokio::sync::oneshot::channel();
    let (confirm_hold, input_held) = tokio::sync::oneshot::channel();
    let peer = async move {
        let (mut stream, _) = server.accept().await?;
        negotiate(&mut stream).await?;
        if monitor.is_some() {
            start_input.await?;
        }
        if let Some(path) = peer_blocker {
            // Reserve the next promotion path in this fresh test directory.
            fs::create_dir(path)?;
        }
        let mut progress = StationDeliveryProgress::default();
        for (s, batch) in frames.chunks(3).enumerate() {
            for frame in batch {
                stream.write_all(frame).await?;
            }
            if s + 1 < usize::from(SECONDS) {
                progress.wait(&journal, (s + 1) * 3).await?;
            }
            if monitor.is_some() {
                tokio::select! {
                    result = &mut hold_requested, if can_hold_input => {
                        result?;
                        break;
                    }
                    () = tokio::time::sleep(Duration::from_millis(240)) => {}
                }
                continue;
            }
            if s == 0 && stop == AuthoredStop::KillBeforeAcknowledgement {
                // The first triplet has PGV but still needs PGA conversion
                // history. Let cadence publish that grid before sending the
                // triplets that can issue a PGA decision.
                let pre_issue = cut_directory(&peer_publication, 2, policy_epoch_cuts)
                    .join("cut-00000002.json");
                tokio::time::timeout(Duration::from_secs(6), async {
                    while !pre_issue.is_file() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await?;
            }
            if s + 2 == usize::from(SECONDS) {
                if stop.interrupted() {
                    let path = match stop {
                        AuthoredStop::KillBeforeAcknowledgement => peer_publication
                            .join("decisions/ledger/commit-00000000000000000003.json"),
                        _ => peer_publication.join("decisions/ack-0002.json"),
                    };
                    tokio::time::timeout(Duration::from_secs(6), async {
                        while !path.is_file() {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await?;
                    crash
                        .send(())
                        .map_err(|()| "crash monitor is unavailable")?;
                    let mut eof = [0];
                    match stream.read(&mut eof).await {
                        Ok(0) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
                        other => {
                            return Err(
                                format!("unexpected interrupted stream result: {other:?}").into()
                            );
                        }
                    }
                    return Ok(());
                }
                if !ack_fault {
                    wait_for_expiry(&peer_publication, policy_epoch_cuts).await?;
                }
            }
        }
        if can_hold_input {
            confirm_hold
                .send(())
                .map_err(|()| "monitor stopped before input was held")?;
        }
        let mut eof = [0];
        match stream.read(&mut eof).await {
            Ok(0) => {}
            Err(error)
                if monitor.is_some() && error.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => return Err(format!("unexpected authored stream end: {other:?}").into()),
        }
        Ok::<_, PeerError>(())
    };
    if let Some(check) = monitor {
        let hold = can_hold_input.then_some(InputHold {
            request: hold_input,
            confirmed: input_held,
        });
        let output = run_monitor(
            &path,
            &registry,
            &publication,
            monitor_connected,
            check,
            hold,
        );
        tokio::time::timeout(Duration::from_secs(16), async {
            tokio::try_join!(
                async { peer.await.map_err(|error| error.to_string()) },
                async { output.await.map_err(|error| error.to_string()) }
            )
        })
        .await??;
        return Ok(());
    }
    let command = async move {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_eewd"));
        command
            .arg("--development-regional")
            .arg(path)
            .args(["--regional-working-state", "--regional-station-motion"]);
        if stop.interrupted() {
            let mut daemon = InterruptedDaemon(
                command
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()?,
            );
            loop {
                tokio::select! {
                    ready = &mut crash_ready => {
                        ready.map_err(|_| "authored peer did not reach the crash boundary")?;
                        daemon.0.kill()?;
                        assert!(!daemon.0.wait()?.success());
                        return Ok(());
                    }
                    () = tokio::time::sleep(Duration::from_millis(10)) => {
                        if let Some(status) = daemon.0.try_wait()? {
                            return Err(format!("daemon exited early: {status}").into());
                        }
                    }
                }
            }
        }
        let output = tokio::task::spawn_blocking(move || command.output()).await??;
        if !output.status.success() {
            return Err(format!(
                "daemon exited with {}\n{}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        Ok::<_, PeerError>(())
    };
    tokio::time::timeout(Duration::from_secs(40), async {
        tokio::try_join!(command, peer)
    })
    .await?
    .map_err(|e| e.to_string())?;
    if stop.interrupted() {
        assert!(!run.join("result.json").exists());
        fs::remove_dir(blocker.ok_or("missing test promotion blocker")?)?;
        return check_interrupted(&publication, stop, policy_epoch_cuts);
    }
    let result: Value = serde_json::from_slice(&fs::read(run.join("result.json"))?)?;
    assert_eq!(result["connections"][0]["read_back_verified_records"], 66);
    if ack_fault {
        let path = run.join("result.json");
        let pin = eew_domain::ContentHash::from_bytes(Sha256::digest(fs::read(&path)?).into());
        assert!(
            eewd::development_regional::replay_observed_policy(&path, pin)
                .await
                .is_err()
        );
        return check_unacknowledged(&publication, &result);
    }
    assert_eq!(
        result["verified_observed_policy"]["terminal"], "upstream_closed",
        "{}",
        result["verified_observed_policy"]
    );
    let declaration_bytes = fs::read(publication.join("declaration.json"))?;
    let declaration: Value = serde_json::from_slice(&declaration_bytes)?;
    let config_bytes = fs::read(root.join("policy.json"))?;
    assert_eq!(
        config_bytes,
        fs::read(publication.join("content").join(format!(
                "{}.bin",
                declaration["original_config_sha256"]
                    .as_str()
                    .ok_or("config identity")?
            )))?
    );
    let mut previous = None;
    let mut actions = Vec::new();
    let mut final_view = None;
    let mut last_serviced = None;
    let cuts = result["verified_observed_policy"]["cuts"]
        .as_u64()
        .ok_or("cut count")?;
    if let Some(cuts_per_epoch) = policy_epoch_cuts {
        assert!(cuts > cuts_per_epoch);
        assert_eq!(declaration["maximum_cuts"], 16 * cuts_per_epoch);
        assert_eq!(
            declaration["schema_version"],
            "eew.development-regional.observed-policy/2"
        );
        assert_eq!(
            declaration["publication_epochs"]["cuts_per_epoch"],
            cuts_per_epoch
        );
        assert_eq!(
            result["verified_observed_policy"]["declaration_sha256"],
            format!("{:x}", Sha256::digest(&declaration_bytes))
        );
        assert!(!publication.join("cut-00000001.json").exists());
    }
    assert!((2..=512).contains(&cuts));
    let mut earlier_basis_objects = 0;
    for ordinal in 1..=cuts {
        let directory = cut_directory(&publication, ordinal, policy_epoch_cuts);
        let bytes = fs::read(directory.join(format!("cut-{ordinal:08}.json")))?;
        let row: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(row["ordinal"], ordinal);
        assert_eq!(row["previous_cut_sha256"], json!(previous));
        previous = Some(format!("{:x}", Sha256::digest(bytes)));
        let view: DecisionView = serde_json::from_value(row["decision_view"].clone())?;
        assert!(view.recorded_owner()?.is_some());
        assert!(!view.warning_capability && !view.host_utc_qualified);
        let eval = row["evaluation_sha256"].as_str().ok_or("evaluation hash")?;
        let body = fs::read(directory.join("content").join(format!("{eval}.bin")))?;
        assert_eq!(eval, format!("{:x}", Sha256::digest(&body)));
        let scored: Value = serde_json::from_slice(&body)?;
        let evaluated: ClockReading = serde_json::from_value(row["evaluation_clock"].clone())?;
        assert_eq!(scored["evaluated_at"], row["evaluation_clock"]);
        if row["trigger"] == "grid" {
            let admitted: ClockReading =
                serde_json::from_value(row["grid_admission_clock"].clone())?;
            assert!(admitted.monotonic <= evaluated.monotonic);
        }
        let revisions: Vec<DecisionLifecycleRecord> =
            serde_json::from_value(row["decision_revisions"].clone())?;
        assert_eq!(
            row["schema_version"],
            "eew.development-regional.observed-policy-cut/2"
        );
        let checked: ClockReading = serde_json::from_value(row["decision_check_clock"].clone())?;
        let ack: Option<ClockReading> =
            serde_json::from_value(row["acknowledgement_observed_clock"].clone())?;
        assert!(last_serviced.is_none_or(|prior| evaluated.monotonic >= prior));
        assert!(checked.monotonic >= evaluated.monotonic);
        assert_eq!(ack.is_some(), !revisions.is_empty());
        if let Some(ack) = ack {
            assert!(ack.monotonic >= checked.monotonic);
        }
        last_serviced = Some(ack.unwrap_or(checked).monotonic);
        for revision in revisions {
            assert_eq!(revision.generated_at_monotonic, checked.monotonic);
            assert_eq!(revision.generated_at_utc, checked.utc);
            actions.push(revision.action);
            assert!(revision.generated_at_monotonic >= evaluated.monotonic);
            if !revision.state.is_terminal() {
                assert_eq!(revision.basis.evaluation_sha256.to_hex(), eval);
                assert!(
                    revision.expires_at_monotonic.nanos()
                        <= scored["valid_until_monotonic"]
                            .as_u64()
                            .ok_or("monotonic deadline")?
                );
                let lease =
                    revision.expires_at_monotonic.nanos() - revision.generated_at_monotonic.nanos();
                assert!(
                    revision.generated_at_utc.utc().unix_nanos() + i64::try_from(lease)?
                        <= scored["valid_until_utc_nanos"]
                            .as_i64()
                            .ok_or("UTC deadline")?
                );
                assert!(revision.basis.event_refs.is_empty());
            }
            for id in revision.basis.evidence_refs.iter().chain([
                &revision.basis.policy_sha256,
                &revision.basis.evaluation_sha256,
                &revision.basis.targets[0].snapshot_sha256,
            ]) {
                let object = format!("content/{id}.bin");
                let stable = publication.join(&object);
                let current = directory.join(&object);
                let path = if stable.is_file() {
                    stable
                } else if current.is_file() {
                    current
                } else {
                    assert_eq!(revision.action, DecisionAction::Expire);
                    earlier_basis_objects += 1;
                    (1..ordinal)
                        .rev()
                        .map(|earlier| {
                            cut_directory(&publication, earlier, policy_epoch_cuts).join(&object)
                        })
                        .find(|path| path.is_file())
                        .ok_or("missing prefix evidence for expiry")?
                };
                let bytes = fs::read(path)?;
                assert_eq!(format!("{:x}", Sha256::digest(bytes)), id.to_hex());
            }
        }
        final_view = Some(view);
    }
    assert!(
        actions.contains(&DecisionAction::Issue) && actions.contains(&DecisionAction::Expire),
        "{actions:?}"
    );
    if let Some(span) = policy_epoch_cuts {
        assert!(earlier_basis_objects > 0);
        relay_refuses_missing_acknowledgement(&publication, span, cuts).await?;
    }
    let view = final_view.ok_or("missing final cut")?;
    let snapshot = BackendDecision::read_snapshot(
        publication.join("decisions"),
        view.registration_sha256,
        view.acknowledged_head,
    )?;
    assert!(!snapshot.has_unacknowledged_tail());
    drop(snapshot);
    assert!(
        view.recorded_owner()?
            .ok_or("final owner")?
            .records()
            .all(|r| r.state.is_terminal())
    );
    assert_eq!(
        result["verified_observed_policy"]["last_cut_sha256"],
        json!(previous)
    );
    if let Some(interval_millis) = interval_millis {
        let rows = grids::grid_rows(&run, &result["verified_direct_motion"])?;
        assert_eq!(
            rows[0]["selection"]["projection_interval_millis"],
            interval_millis
        );
        let batches = rows
            .iter()
            .filter_map(|row| row["station_motion_input_batches"].as_array());
        assert!(batches.clone().any(|batch| batch.len() > 1));
        let input_count = u64::try_from(batches.map(Vec::len).sum::<usize>())?;
        let direct = &result["verified_direct_motion"];
        assert_eq!(direct["accepted_batches"], input_count);
        assert_eq!(direct["processed_batches"], input_count);
        assert_eq!(direct["refused_batches"], 0);
        assert_eq!(direct["unprocessed_accepted_batches"], 0);
    }
    check_ordinary_assembly_clocks(&run)?;
    canonical::repeat(&run, &result).await?;
    let path = run.join("result.json");
    let hash = format!("{:x}", Sha256::digest(fs::read(&path)?));
    let command = std::process::Command::new(env!("CARGO_BIN_EXE_eewd"))
        .arg("--replay-regional-policy")
        .arg(&path)
        .arg(&hash)
        .output()?;
    assert!(
        command.status.success(),
        "{} {}",
        String::from_utf8_lossy(&command.stdout),
        String::from_utf8_lossy(&command.stderr)
    );
    let summary: Value = serde_json::from_slice(&command.stdout)?;
    let original = &result["verified_observed_policy"];
    assert_eq!(
        summary["decision_revisions"],
        original["decision_revisions"]
    );
    assert_eq!(summary["policy_cuts"], original["cuts"]);
    assert_eq!(summary["grid_batches"], original["processed_batches"]);
    assert_eq!(summary["terminal_cut_sha256"], original["last_cut_sha256"]);
    assert_eq!(summary["ledger_commits"], view.acknowledged_head.sequence);
    if let Some(maximum) = journal_epochs {
        let direct = &result["verified_direct_motion"];
        assert_eq!(direct["journal_layout"]["maximum_epochs"], maximum);
        assert_eq!(direct["journal_layout"]["encoding"], "gzip_compact_epoch");
        assert_eq!(direct["journal_terminal_state"], "closed");
        let mut changed = result.clone();
        changed["verified_direct_motion"]["journal_layout"]["budget_scope"] = json!("run");
        let changed = serde_json::to_vec(&changed)?;
        let changed_path = run.join("changed-motion-layout.json");
        fs::write(&changed_path, &changed)?;
        let pin = eew_domain::ContentHash::from_bytes(Sha256::digest(&changed).into());
        assert!(
            eewd::development_regional::replay_observed_policy(&changed_path, pin)
                .await
                .is_err_and(|error| error.to_string().contains("journal layout"))
        );
    }
    if policy_epoch_cuts.is_some() {
        let mut changed = result.clone();
        changed["verified_observed_policy"]["declaration_sha256"] = json!("0".repeat(64));
        let bytes = serde_json::to_vec(&changed)?;
        let changed_path = run.join("changed-policy-declaration.json");
        fs::write(&changed_path, &bytes)?;
        let pin = eew_domain::ContentHash::from_bytes(Sha256::digest(&bytes).into());
        assert!(
            eewd::development_regional::replay_observed_policy(&changed_path, pin)
                .await
                .is_err_and(|error| error.to_string().contains("policy declaration"))
        );
    }
    let wrong = eew_domain::ContentHash::from_bytes([0; 32]);
    assert!(
        eewd::development_regional::replay_observed_policy(&path, wrong)
            .await
            .is_err_and(|error| error.to_string().contains("result SHA-256"))
    );

    Ok(())
}

struct InputHold {
    request: tokio::sync::oneshot::Sender<()>,
    confirmed: tokio::sync::oneshot::Receiver<()>,
}

impl InputHold {
    async fn pause(self) -> Result<(), Box<dyn Error>> {
        self.request
            .send(())
            .map_err(|()| "authored input peer stopped")?;
        self.confirmed.await?;
        Ok(())
    }
}

async fn run_monitor(
    path: &Path,
    registry: &Path,
    publication: &Path,
    start_input: tokio::sync::oneshot::Sender<()>,
    check: MonitorCheck,
    mut input_hold: Option<InputHold>,
) -> Result<(), Box<dyn Error>> {
    use super::station_view::connect_local_monitor;
    use eew_backend::{
        DEFAULT_MAX_FRAME_BYTES, read_frame,
        site::policy::current::{
            CurrentSiteDecision, CurrentSiteDecisionStatus as Status, DirectMotionParent,
            PRODUCT_ID, SCHEMA, WATCH_REGISTRY_LINEAGE,
        },
    };
    use eew_protocol::{ClientReducer, LineageKind, LogicalMessage, Sha256Hex};

    #[cfg(windows)]
    let endpoint = format!(
        r"\\.\pipe\eewd-current-site-test-{}-{check:?}",
        std::process::id()
    );
    // A Unix endpoint needs a private 0700 parent; temporary directories are
    // not, so name a fresh child for the daemon to create.
    #[cfg(not(windows))]
    let endpoint = path
        .with_file_name("ipc")
        .join(format!("m-{}.sock", std::process::id()))
        .to_string_lossy()
        .into_owned();
    let mut daemon = InterruptedDaemon(
        std::process::Command::new(env!("CARGO_BIN_EXE_eewd"))
            .arg("--development-regional")
            .arg(path)
            .args([
                "--serve",
                "--regional-station-monitor",
                "--regional-working-state",
                "--regional-station-motion",
                "--endpoint",
                &endpoint,
            ])
            .arg("--site-registry")
            .arg(registry)
            .spawn()?,
    );
    let (mut stream, initial, _) = connect_local_monitor(&endpoint).await?;
    assert!(
        initial
            .capabilities
            .product_schema_versions
            .iter()
            .any(|s| s == SCHEMA)
    );
    let mut reducer = ClientReducer::new(initial.capabilities.limits);
    reducer.apply_snapshot(&initial)?;
    let root = registry.parent().ok_or("private test directory")?;
    let registry_file: Value = serde_json::from_slice(&fs::read(registry)?)?;
    let registry_identity: Option<Sha256Hex> =
        serde_json::from_value(registry_file["registry_identity"].clone())?;
    assert_eq!(registry_identity.is_some(), check == MonitorCheck::Quiet);
    fs::write(
        root.join("monitor-initial.json"),
        serde_json::to_vec(&initial)?,
    )?;
    start_input
        .send(())
        .map_err(|()| "authored input peer stopped")?;
    let mut issued = None;
    let mut updated = None;
    let mut last = None;
    let mut saw_active_heartbeat = false;
    let terminal = loop {
        let (publication_at, sequence, clock_only) =
            match read_frame(&mut stream, DEFAULT_MAX_FRAME_BYTES).await? {
                LogicalMessage::Delta(delta) => {
                    reducer.apply_delta(&delta)?;
                    (
                        delta.backend_publication,
                        delta.sequence,
                        delta.changes.is_empty() && delta.sequence == delta.previous_sequence,
                    )
                }
                LogicalMessage::Snapshot(snapshot) => {
                    reducer.apply_snapshot(&snapshot)?;
                    (snapshot.backend_publication, snapshot.sequence, false)
                }
                message => return Err(format!("unexpected monitor message: {message:?}").into()),
            };
        let publication_at = publication_at.ok_or("monitor publication clock")?;
        let products = reducer.products();
        let Some(envelope) = products
            .iter()
            .find(|p| p.product_id.as_str() == PRODUCT_ID)
        else {
            continue;
        };
        if last == Some(envelope.revision) {
            if clock_only {
                let view: CurrentSiteDecision = serde_json::from_value(envelope.payload.clone())?;
                if let Status::Active {
                    record,
                    valid_until_monotonic,
                    ..
                } = view.status
                    && publication_at.at_monotonic < valid_until_monotonic
                {
                    assert!(valid_until_monotonic <= record.expires_at_monotonic);
                    saw_active_heartbeat = true;
                }
            }
            continue;
        }
        last = Some(envelope.revision);
        let view: CurrentSiteDecision = serde_json::from_value(envelope.payload.clone())?;
        let mut registry_refs = envelope
            .lineage
            .iter()
            .filter(|reference| reference.id.as_str() == WATCH_REGISTRY_LINEAGE);
        if let Some(expected) = registry_identity {
            let marker = registry_refs
                .next()
                .ok_or("durable policy target registry identity")?;
            assert_eq!(marker.kind, LineageKind::Configuration);
            assert_eq!(marker.sha256, Some(expected));
        }
        assert!(registry_refs.next().is_none());
        assert_eq!(view.site_id.as_str(), "site.local.00000000000000000001");
        assert_eq!(view.profile_id, "test.peak");
        assert!(
            view.experimental && !view.warning_capability && !view.protective_action_capability
        );
        if check == MonitorCheck::Quiet
            && matches!(view.status, Status::Active { .. } | Status::Terminal { .. })
        {
            return Err("authored quiet policy produced a decision".into());
        }
        let retain = |stage: &str| -> Result<(), Box<dyn Error>> {
            fs::write(
                root.join(format!("monitor-{stage}.json")),
                serde_json::to_vec(&json!({
                    "mode": initial.mode, "service_instance_id": initial.service_instance_id,
                    "stream_epoch": initial.stream_epoch, "sequence": sequence,
                    "backend_publication": publication_at, "products": products
                }))?,
            )?;
            Ok(())
        };
        let (record, cut_sha256) = match &view.status {
            Status::Active {
                record,
                parent,
                cut_sha256,
                valid_until_monotonic,
                valid_until_utc_nanos,
            } => {
                let original = products
                    .iter()
                    .find(|p| p.product_id == parent.product_id && p.lifecycle.is_current())
                    .ok_or("current decision omitted its original live parent")?;
                assert_eq!(*parent, DirectMotionParent::of(original)?);
                assert!(*valid_until_monotonic <= record.expires_at_monotonic);
                if publication_at.at_monotonic < *valid_until_monotonic
                    && publication_at.at_utc.unix_nanos() < *valid_until_utc_nanos
                {
                    match record.action {
                        DecisionAction::Issue if issued.is_none() => {
                            retain("issue")?;
                            issued = Some(record.identity);
                        }
                        DecisionAction::Update if updated.is_none() => {
                            retain("update")?;
                            updated = Some(record.identity);
                        }
                        _ => {}
                    }
                }
                (record, cut_sha256)
            }
            Status::Terminal { record, cut_sha256 } => (record, cut_sha256),
            Status::EvaluatedBelowThreshold { .. } if check == MonitorCheck::Quiet => {
                let hold = input_hold
                    .take()
                    .ok_or("quiet monitor requires an input hold")?;
                check_quiet_cut(publication, &view.status, &products, &publication_at)?;
                retain("quiet")?;
                hold.pause().await?;
                drop(stream);
                let (_replacement, snapshot, _) = connect_local_monitor(&endpoint).await?;
                let selected = snapshot
                    .products
                    .iter()
                    .find(|p| p.product_id.as_str() == PRODUCT_ID)
                    .ok_or("quiet decision missing in the replacement snapshot")?;
                let observed: CurrentSiteDecision =
                    serde_json::from_value(selected.payload.clone())?;
                assert_eq!(snapshot.service_instance_id, initial.service_instance_id);
                assert_eq!(snapshot.stream_epoch, initial.stream_epoch);
                check_quiet_cut(
                    publication,
                    &observed.status,
                    &snapshot.products.iter().collect::<Vec<_>>(),
                    snapshot
                        .backend_publication
                        .as_ref()
                        .ok_or("quiet snapshot writer clock")?,
                )?;
                fs::write(
                    root.join("monitor-quiet-snapshot.json"),
                    serde_json::to_vec(&snapshot)?,
                )?;
                daemon.0.kill()?;
                daemon.0.wait()?;
                return Ok(());
            }
            Status::EvaluatedBelowThreshold { .. } if check == MonitorCheck::Expiry => {
                return Err("expiry monitor scored an unexpected below-threshold cut".into());
            }
            Status::EvaluatedBelowThreshold { .. } | Status::Unavailable { .. } => continue,
        };
        let cut = read_monitor_cut(publication, *cut_sha256)?;
        let revisions: Vec<DecisionLifecycleRecord> =
            serde_json::from_value(cut["decision_revisions"].clone())?;
        assert!(revisions.contains(record));
        if let Status::Active {
            valid_until_utc_nanos,
            ..
        } = &view.status
        {
            let original_evaluation =
                read_monitor_evaluation(publication, record.basis.evaluation_sha256)?;
            assert_eq!(
                original_evaluation["valid_until_utc_nanos"],
                *valid_until_utc_nanos
            );
        }
        if record.state.is_terminal()
            && issued.zip(updated).is_some_and(|(issue, update)| {
                issue.decision_id == update.decision_id
                    && update.decision_id == record.identity.decision_id
                    && issue.revision < update.revision
                    && update.revision < record.identity.revision
            })
        {
            if check == MonitorCheck::Cancellation {
                assert_eq!(record.action, DecisionAction::Cancel);
                assert!(record.generated_at_monotonic < record.expires_at_monotonic);
                assert_eq!(cut["trigger"], "grid");
                let evaluation_hash = eew_domain::ContentHash::from_hex(
                    cut["evaluation_sha256"]
                        .as_str()
                        .ok_or("cancellation cut omitted its evaluation hash")?,
                )?;
                let evaluation = read_monitor_evaluation(publication, evaluation_hash)?;
                let score = evaluation["score"]["value"]
                    .as_f64()
                    .ok_or("cancellation requires a supported score")?;
                assert!((0.0..CANCELLATION_RETAIN_SCORE).contains(&score));
            } else {
                assert_eq!(record.action, DecisionAction::Expire);
            }
            retain("terminal")?;
            break envelope.payload.clone();
        }
    };
    if let Some(hold) = input_hold {
        hold.pause().await?;
    } else {
        assert!(
            saw_active_heartbeat,
            "current monitor sent no clock-only publication while a decision was active"
        );
    }
    drop(stream);
    let (_replacement, snapshot, _) = connect_local_monitor(&endpoint).await?;
    fs::write(
        root.join("monitor-reconnected.json"),
        serde_json::to_vec(&snapshot)?,
    )?;
    assert_eq!(snapshot.service_instance_id, initial.service_instance_id);
    assert_eq!(snapshot.stream_epoch, initial.stream_epoch);
    assert_eq!(
        snapshot
            .products
            .iter()
            .find(|p| p.product_id.as_str() == PRODUCT_ID)
            .ok_or("terminal decision missing after reconnect")?
            .payload,
        terminal
    );
    daemon.0.kill()?;
    daemon.0.wait()?;
    Ok(())
}

fn read_monitor_cut(
    directory: &Path,
    hash: eew_domain::ContentHash,
) -> Result<Value, Box<dyn Error>> {
    let matching_cut = fs::read_dir(directory)?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("cut-"))
        .map(|entry| fs::read(entry.path()))
        .find_map(|bytes| {
            bytes
                .ok()
                .filter(|bytes| format!("{:x}", Sha256::digest(bytes)) == hash.to_hex())
        })
        .ok_or("IPC state preceded the matching original numbered cut")?;
    Ok(serde_json::from_slice(&matching_cut)?)
}

fn read_monitor_evaluation(
    directory: &Path,
    hash: eew_domain::ContentHash,
) -> Result<Value, Box<dyn Error>> {
    let bytes = fs::read(
        directory
            .join("content")
            .join(format!("{}.bin", hash.to_hex())),
    )?;
    assert_eq!(format!("{:x}", Sha256::digest(&bytes)), hash.to_hex());
    Ok(serde_json::from_slice(&bytes)?)
}

fn check_quiet_cut(
    directory: &Path,
    status: &eew_backend::site::policy::current::CurrentSiteDecisionStatus,
    products: &[&eew_protocol::ProductEnvelope],
    publication: &eew_protocol::BackendPublication,
) -> Result<(), Box<dyn Error>> {
    use eew_backend::site::policy::current::{CurrentSiteDecisionStatus, DirectMotionParent};
    let CurrentSiteDecisionStatus::EvaluatedBelowThreshold {
        cut_sha256,
        evaluation_sha256,
        parent,
        score,
        issue_score,
        evaluated_at,
        valid_until_monotonic,
        valid_until_utc_nanos,
    } = status
    else {
        return Err("expected a supported below-threshold result".into());
    };
    let cut = read_monitor_cut(directory, *cut_sha256)?;
    assert_eq!(cut["evaluation_sha256"], evaluation_sha256.to_hex());
    assert_eq!(cut["decision_revisions"], json!([]));
    assert_eq!(cut["trigger"], "grid");
    let evaluation = read_monitor_evaluation(directory, *evaluation_sha256)?;
    assert_eq!(
        evaluation["evaluated_at"],
        serde_json::to_value(evaluated_at)?
    );
    assert_eq!(evaluation["score"]["value"], *score);
    assert_eq!(evaluation["score"]["unavailable"], Value::Null);
    assert_eq!(
        evaluation["parent_payload_sha256"],
        serde_json::to_value(parent.payload_sha256)?
    );
    assert_eq!(
        evaluation["valid_until_monotonic"],
        valid_until_monotonic.nanos()
    );
    assert_eq!(evaluation["valid_until_utc_nanos"], *valid_until_utc_nanos);
    assert!(*issue_score == 1_000.0 && *score >= 0.0 && *score < *issue_score);
    assert!(
        evaluated_at.monotonic <= publication.at_monotonic
            && publication.at_monotonic < *valid_until_monotonic
    );
    let original = products
        .iter()
        .find(|p| p.product_id == parent.product_id && p.lifecycle.is_current())
        .ok_or("quiet view omitted the original live parent")?;
    assert_eq!(*parent, DirectMotionParent::of(original)?);
    Ok(())
}

fn check_ordinary_assembly_clocks(run: &Path) -> Result<(), Box<dyn Error>> {
    use std::io::{BufRead, BufReader};
    let mut deliveries = 0;
    let mut finished = false;
    for line in BufReader::new(fs::File::open(run.join("regional.jsonl"))?).lines() {
        let row: Value = serde_json::from_str(&line?)?;
        let kind = row["record_type"].as_str();
        if !matches!(
            kind,
            Some("station_delivery" | "station_advanced" | "station_finished")
        ) {
            continue;
        }
        let at: ClockReading = serde_json::from_value(row["assembly_started_at"].clone())?;
        assert!(row.get("frame_observations").is_none());
        if kind == Some("station_delivery") {
            let worker: ClockReading =
                serde_json::from_value(row["processing_started_at"].clone())?;
            assert!(worker.monotonic <= at.monotonic);
            deliveries += 1;
        }
        finished |= kind == Some("station_finished");
        for p in row["products"].as_array().ok_or("products")? {
            if p["product_kind"] == "station_ground_motion" && p["lifecycle"] == "active" {
                let frame = &p["payload"]["input_frame_summary"];
                assert_eq!(
                    frame["processing_started_at_monotonic"],
                    json!(at.monotonic)
                );
                assert_eq!(frame["processing_started_at_utc"], json!(at.utc));
            }
        }
    }
    assert_eq!(deliveries, 66);
    assert!(finished);
    Ok(())
}

fn copy_content(source: &Path, target: &Path) -> Result<(), Box<dyn Error>> {
    let target = target.join("content");
    fs::create_dir(&target)?;
    for entry in fs::read_dir(source.join("content"))? {
        let entry = entry?;
        fs::copy(entry.path(), target.join(entry.file_name()))?;
    }
    Ok(())
}

async fn relay_refuses_missing_acknowledgement(
    original: &Path,
    cuts_per_epoch: u64,
    cut_count: u64,
) -> Result<(), Box<dyn Error>> {
    let temporary = TempDir::new()?;
    let copy = temporary.path();
    let declaration = fs::read(original.join("declaration.json"))?;
    fs::write(copy.join("declaration.json"), &declaration)?;
    copy_content(original, copy)?;
    let mut copied_advanced_head = false;
    for ordinal in 1..=cut_count {
        let source = cut_directory(original, ordinal, Some(cuts_per_epoch));
        let target = cut_directory(copy, ordinal, Some(cuts_per_epoch));
        if !target.exists() {
            fs::create_dir(&target)?;
            copy_content(&source, &target)?;
        }
        let name = format!("cut-{ordinal:08}.json");
        let bytes = fs::read(source.join(&name))?;
        let row: Value = serde_json::from_slice(&bytes)?;
        fs::write(target.join(name), bytes)?;
        if row["decision_view"]["acknowledged_head"]["sequence"] == 3 {
            copied_advanced_head = true;
            break;
        }
    }
    assert!(copied_advanced_head);
    fs::create_dir_all(copy.join("decisions/ledger"))?;
    for name in ["decisions/registration.json", "decisions/ack-0001.json"] {
        fs::copy(original.join(name), copy.join(name))?;
    }
    for sequence in 1..=3 {
        let name = format!("decisions/ledger/commit-{sequence:020}.json");
        fs::copy(original.join(&name), copy.join(name))?;
    }
    let key = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
        .map_err(|_| "generate relay test key")?;
    let key_file = copy.join("private-key.pkcs8");
    fs::write(&key_file, key.as_ref())?;
    #[cfg(windows)]
    let endpoint = format!(
        r"\\.\pipe\eewd-regional-ack-test-{}",
        copy.file_name()
            .ok_or("relay test endpoint")?
            .to_string_lossy()
    );
    #[cfg(not(windows))]
    let endpoint = copy.join("ipc").join("relay.sock");
    let log_path = copy.join("relay.log");
    let log = fs::File::create(&log_path)?;
    let mut process = InterruptedDaemon(
        std::process::Command::new(env!("CARGO_BIN_EXE_eewd"))
            .args(["--serve", "--regional-observed-policy"])
            .arg(copy)
            .arg(format!("{:x}", Sha256::digest(declaration)))
            .arg("--development-signing-key")
            .arg(&key_file)
            .arg("--endpoint")
            .arg(endpoint)
            .stdout(std::process::Stdio::from(log.try_clone()?))
            .stderr(std::process::Stdio::from(log))
            .spawn()?,
    );
    let status = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(status) = process.0.try_wait()? {
                return Ok::<_, std::io::Error>(status);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    let logs = fs::read_to_string(log_path)?;
    assert!(
        !status.success() && logs.contains("durable decision acknowledgement"),
        "{logs}"
    );
    Ok(())
}

fn check_interrupted(
    publication: &Path,
    stop: AuthoredStop,
    policy_epoch_cuts: Option<u64>,
) -> Result<(), Box<dyn Error>> {
    let first = cut_directory(publication, 1, policy_epoch_cuts);
    let started_bytes = fs::read(first.join("cut-00000001.json"))?;
    let started: Value = serde_json::from_slice(&started_bytes)?;
    assert_eq!(started["trigger"], "started");
    assert_eq!(started["ordinal"], 1);
    assert_eq!(started["decision_revisions"], json!([]));
    let view: DecisionView = serde_json::from_value(started["decision_view"].clone())?;
    assert_eq!(view.acknowledged_head.sequence, 2);
    assert_eq!(
        view.recorded_owner()?
            .ok_or("startup owner")?
            .records()
            .len(),
        0
    );
    let before_ack = stop == AuthoredStop::KillBeforeAcknowledgement;
    if before_ack {
        let maximum = policy_epoch_cuts.map_or(512, |count| count * 16);
        let mut last = 1;
        let mut previous_sha256 = format!("{:x}", Sha256::digest(started_bytes));
        for ordinal in 2..=maximum {
            let path = cut_directory(publication, ordinal, policy_epoch_cuts)
                .join(format!("cut-{ordinal:08}.json"));
            let bytes = match fs::read(path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            assert_eq!(ordinal, last + 1, "published prefix has a gap");
            let cut: Value = serde_json::from_slice(&bytes)?;
            assert_eq!(cut["ordinal"], ordinal);
            assert_eq!(cut["previous_cut_sha256"], previous_sha256);
            if ordinal == 2 {
                assert_eq!(cut["trigger"], "grid");
            }
            assert_eq!(cut["decision_revisions"], json!([]));
            let current: DecisionView = serde_json::from_value(cut["decision_view"].clone())?;
            assert_eq!(current.registration_sha256, view.registration_sha256);
            assert_eq!(current.acknowledged_head, view.acknowledged_head);
            assert!(
                current
                    .recorded_owner()?
                    .ok_or("published owner")?
                    .records()
                    .next()
                    .is_none()
            );
            last = ordinal;
            previous_sha256 = format!("{:x}", Sha256::digest(bytes));
        }
        assert!(last >= 2, "missing authored no-decision grid cut");
    } else {
        assert!(
            !cut_directory(publication, 2, policy_epoch_cuts)
                .join("cut-00000002.json")
                .exists()
        );
    }
    BackendDecision::verify_fresh_publication(&publication.join("decisions"), &view, None, &[])?;
    let snapshot = BackendDecision::read_snapshot(
        publication.join("decisions"),
        view.registration_sha256,
        view.acknowledged_head,
    )?;
    assert_eq!(snapshot.has_unacknowledged_tail(), before_ack);
    assert_eq!(
        snapshot.acknowledged_head().sequence,
        if before_ack { 2 } else { 3 }
    );
    assert_eq!(snapshot.ledger().head().sequence, 3);
    let tail = snapshot
        .ledger()
        .owner()
        .records()
        .next()
        .ok_or("verified tail issue")?;
    assert_eq!(tail.action, DecisionAction::Issue);
    Ok(())
}

fn check_unacknowledged(publication: &Path, result: &Value) -> Result<(), Box<dyn Error>> {
    let summary = &result["verified_observed_policy"];
    assert_eq!(summary["terminal"], "unconfirmed");
    assert!(summary["failure"].is_string());
    assert_eq!(summary["decision_revisions"], 0);
    assert_eq!(
        result["verified_station_motion"]["journal_terminal_state"],
        "closed"
    );
    let cuts = summary["cuts"].as_u64().ok_or("confirmed prefix")?;
    assert!(cuts > 0 && cuts < 512);
    let mut head = None;
    for ordinal in 1..=cuts {
        let bytes = fs::read(publication.join(format!("cut-{ordinal:08}.json")))?;
        let cut: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(cut["decision_revisions"], json!([]));
        assert!(
            cut["decision_check_clock"].is_object()
                && cut["acknowledgement_observed_clock"].is_null()
        );
        assert!(!matches!(
            cut["trigger"].as_str(),
            Some("upstream_closed" | "upstream_lost")
        ));
        let view: DecisionView = serde_json::from_value(cut["decision_view"].clone())?;
        assert!(
            view.recorded_owner()?
                .ok_or("owner")?
                .records()
                .next()
                .is_none()
        );
        assert_eq!(
            *head.get_or_insert(view.acknowledged_head),
            view.acknowledged_head
        );
        if ordinal == cuts {
            assert_eq!(
                summary["last_cut_sha256"],
                format!("{:x}", Sha256::digest(&bytes))
            );
        }
    }
    assert!(
        !publication
            .join(format!("cut-{:08}.json", cuts + 1))
            .exists()
    );
    let next = head.ok_or("initial head")?.sequence + 1;
    let stored: Value = serde_json::from_slice(&fs::read(
        publication
            .join("decisions/ledger")
            .join(format!("commit-{next:020}.json")),
    )?)?;
    assert_eq!(stored["revisions"][0]["action"], "issue");
    assert!(publication.join("decisions/ack-0002.json").is_dir());
    Ok(())
}
