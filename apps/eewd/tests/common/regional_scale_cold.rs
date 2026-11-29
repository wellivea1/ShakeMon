//! An authored sample interval between two restored route frontiers.

use eew_capture::{CaptureReceiptReference, VerifiedCapture};

use super::*;

const BETWEEN: u8 = 1;
const AFTER_BOTH: u8 = 2;

fn on_a(station: &str) -> bool {
    OWNERS[..PER_ROUTE].contains(&station)
}

fn closed_checkpoint(snapshot: &Value, right_second: u8) -> bool {
    snapshot["state"] == "confirmed_native_progress"
        && snapshot["stations"].as_array().is_some_and(|stations| {
            stations.len() == OWNERS.len()
                && OWNERS.iter().all(|owner| {
                    stations.iter().any(|row| {
                        let progress = &row["runtime"]["working_state"]["closed_progress"];
                        let second = if on_a(owner) { 0 } else { right_second };
                        row["station"] == *owner
                            && progress.as_array().is_some_and(|frontiers| {
                                frontiers.len() == 1
                                    && frontiers[0]["finalized_through_start_utc"]
                                        == sample_start(second)
                            })
                    })
                })
        })
}

fn verify_originals(
    directory: &Path,
    rows: &[Value],
    connection: &str,
    stations: &[&str],
    session: &str,
    plan: &[(u8, u64, Option<u8>)],
) -> Result<Vec<VerifiedCapture>, Box<dyn Error>> {
    let stored = verify_capture_directory(&FilesystemCaptureStorage::open_existing(directory)?)?;
    let mut by_id = stored
        .iter()
        .map(|verified| (verified.receipt().record_id.as_str(), verified))
        .collect::<BTreeMap<_, _>>();
    let deliveries = rows
        .iter()
        .filter(|row| row["record_type"] == "station_delivery" && row["connection"] == connection)
        .collect::<Vec<_>>();
    let expected = plan.len() * CHANNELS.len() * stations.len();
    assert_eq!(by_id.len(), expected);
    assert_eq!(deliveries.len(), expected);
    for station in stations {
        let mut received = deliveries
            .iter()
            .copied()
            .filter(|row| row["station"] == *station);
        for &(second, first, closed) in plan {
            for (index, channel) in CHANNELS.iter().enumerate() {
                let row = received.next().ok_or("missing station original")?;
                let seq = first + u64::try_from(index)?;
                let norm = &row["normalization"];
                assert_eq!(row["network"], "XF");
                assert_eq!(row["disposition"], "processed");
                assert_eq!(row["generation"], 0);
                assert!(row["failure"].is_null());
                assert_eq!(norm["session_id"], session);
                assert_eq!(norm["transport_sequence"], seq);
                assert_eq!(
                    norm["canonical_source"],
                    format!("FDSN:XF_{station}_00_H_H_{}", &channel[2..])
                );
                assert_eq!(norm["record_start_utc"], sample_start(second));
                assert_eq!(norm["record_end_exclusive_utc"], sample_start(second + 1));
                let receipt = row["capture"]["record_id"]
                    .as_str()
                    .ok_or("capture record ID")?;
                let original = by_id.remove(receipt).ok_or("unique verified original")?;
                assert_eq!(serde_json::to_value(original.receipt())?, row["capture"]);
                assert_eq!(
                    original.record().payload(),
                    frame(station, channel, second, seq, 0)?.as_slice()
                );
                let input = &row["input_observation"];
                assert_eq!(input["capture_record_id"], receipt);
                assert_eq!(input["record_start_utc"], sample_start(second));
                if let Some(frontier) = closed {
                    assert_eq!(input["disposition"]["disposition"], "late");
                    assert_eq!(
                        input["disposition"]["finalized_through_start_utc"],
                        sample_start(frontier)
                    );
                } else {
                    assert_eq!(input["disposition"]["disposition"], "accepted_pending");
                }
            }
        }
        assert!(received.next().is_none());
    }
    assert!(by_id.is_empty());
    Ok(stored)
}

fn verify_frontier_witnesses(
    result: &Value,
    rows: &[Value],
    roots: [&Path; 2],
    captures: [&[VerifiedCapture]; 2],
) -> Result<(), Box<dyn Error>> {
    let all = result["closed_progress_witnesses"]
        .as_array()
        .ok_or("finalized witnesses")?;
    assert_eq!(all.len(), OWNERS.len());
    for station in OWNERS {
        let witnesses = all
            .iter()
            .filter(|row| row["frontier"]["group"]["station"] == station)
            .collect::<Vec<_>>();
        let [witness] = witnesses.as_slice() else {
            return Err("one independent witness per station".into());
        };
        let owner = usize::from(!on_a(station));
        let second = if owner == 0 { 0 } else { BETWEEN };
        let connection = if owner == 0 { "a" } else { "b" };
        assert_eq!(
            witness["frontier"]["finalized_through_start_utc"],
            sample_start(second)
        );
        let raw_directory = witness["raw_directory"]
            .as_str()
            .ok_or("witness raw directory")?;
        assert_eq!(Path::new(raw_directory), roots[owner]);
        let id = witness["capture"]["record_id"]
            .as_str()
            .ok_or("witness original identity")?;
        let raw = captures[owner]
            .iter()
            .find(|raw| raw.receipt().record_id == id)
            .ok_or("witness outside exact route raw storage")?;
        assert_eq!(
            witness["capture"],
            serde_json::to_value(CaptureReceiptReference::from(raw.receipt()))?
        );
        assert!(
            rows.iter()
                .any(|row| row["record_type"] == "station_delivery"
                    && row["station"] == station
                    && row["connection"] == connection
                    && row["capture"]["record_id"] == id
                    && row["normalization"]["record_start_utc"] == sample_start(second))
        );
    }
    Ok(())
}

#[tokio::test]
#[ignore = "explicit ten-station authored checkpoint and served process restart"]
#[expect(
    clippy::print_stdout,
    reason = "the opt-in control prints exact recovery accounting"
)]
async fn served_cold_restart_keeps_asymmetric_closed_frontiers_per_route()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener_a = TcpListener::bind("127.0.0.1:0").await?;
    let listener_b = TcpListener::bind("127.0.0.1:0").await?;
    let descriptor = ten_station_descriptor(
        root.path(),
        listener_a.local_addr()?.port(),
        listener_b.local_addr()?.port(),
    )?;
    let successor = continued_descriptor(root.path(), &descriptor, None, "cold")?;
    replace_profile_limits(&successor, "max_records = 390", "max_records = 30")?;
    let first_root = root.path().join("runs/a");
    let final_root = root.path().join("runs/cold-a");
    let journal = first_root.join("regional.jsonl");
    let checkpoint = first_root.join("checkpoint.json");
    let (left, right) = OWNERS.split_at(PER_ROUTE);
    let (request, ready) = eewd::development_regional::StationViewRequest::monitor();
    let (stop, stopped) = watch::channel(false);
    let clock = Arc::new(SystemClock::new());
    let run_clock = clock.clone();
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let run_producer = producer()?;
    let mut predecessor = tokio::spawn(async move {
        eewd::development_regional::run_with_admission(
            &descriptor,
            &context,
            run_producer,
            run_clock,
            stopped,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                checkpoint: true,
                ..Default::default()
            },
            eewd::development_regional::RegionalRunAdmission {
                station_view: Some(request),
                ..Default::default()
            },
        )
        .await
    });
    let driven = timeout(Duration::from_secs(24), async {
        let subscriptions = ready.await?;
        let mut watchers = subscriptions
            .iter()
            .map(|sub| (sub.station.station().to_owned(), sub.receiver.clone()))
            .collect::<Vec<_>>();
        let mut service = empty_backend(clock)?;
        service.attach_development_regional_station_monitor(subscriptions)?;
        let (mut a, mut b) = tokio::try_join!(
            accept_route(&listener_a, left, None),
            accept_route(&listener_b, right, None)
        )?;
        tokio::try_join!(
            send_round(&mut a, left, 0, 1),
            send_round(&mut b, right, 0, 1)
        )?;
        let before = await_roster(&mut service, &mut watchers, 0).await?;
        let prior_a = route_session(&before, left, 0)?;
        let prior_b = route_session(&before, right, 0)?;
        wait_checkpoint_for(&checkpoint, |snapshot| closed_checkpoint(snapshot, 0)).await?;
        a.shutdown().await?;
        drop(a);
        let (empty, ()) = tokio::try_join!(accept_route(&listener_a, left, Some(3)), async {
            wait_for_grant_journal(&journal, |row| {
                row["record_type"] == "capture_event"
                    && row["connection"] == "a"
                    && row["capture_event"]["event"] == "transport_failure"
                    && row["capture_event"]["category"] == "clean_eof"
            })
            .await?;
            send_round(&mut b, right, BETWEEN, 4).await
        })?;
        wait_checkpoint_for(&checkpoint, |snapshot| closed_checkpoint(snapshot, BETWEEN)).await?;
        for (station, receiver) in &mut watchers {
            let waiting = on_a(station);
            let observed_sample_end = sample_start(if waiting { BETWEEN } else { AFTER_BOTH });
            wait_for_view(receiver, |view| {
                let Some(session) = view.active_transport_session.as_deref() else {
                    return false;
                };
                view.health.transport_link == LinkState::Connected
                    && view.health.channels.len() == CHANNELS.len()
                    && view.health.channels.iter().all(|channel| {
                        channel.sample_end_utc.unix_nanos() == observed_sample_end
                            && (channel.transport_session == session) != waiting
                    })
            })
            .await?;
        }
        let asymmetric = monitor_cut(&mut service)?;
        let empty_session = route_session(&asymmetric, left, 1)?;
        assert_ne!(empty_session, prior_a);
        assert_eq!(route_session(&asymmetric, right, 0)?, prior_b);
        Ok::<_, Box<dyn Error>>((empty, b, prior_a, empty_session, prior_b))
    })
    .await;
    stop.send_replace(true);
    let stopped = timeout(Duration::from_secs(8), &mut predecessor).await;
    if stopped.is_err() {
        predecessor.abort();
    }
    let previous = stopped???;
    let (empty_peer, healthy_peer, prior_a, empty_a, prior_b) = driven??;
    drop((empty_peer, healthy_peer));
    assert_eq!(previous["status"], "stopped");
    assert_eq!(
        previous["schema_version"],
        "eew.development-regional.result/5"
    );
    assert!(
        previous["unknown_tail_witnesses"]
            .as_array()
            .is_some_and(Vec::is_empty)
    );
    let result_path = first_root.join("result.json");
    let previous_bytes = fs::read(&result_path)?;
    assert_eq!(serde_json::from_slice::<Value>(&previous_bytes)?, previous);
    let pin = format!("{:x}", Sha256::digest(&previous_bytes));
    let previous_rows = verified_cold_journal(&first_root, &previous)?;
    let losses = previous_rows
        .iter()
        .filter(|row| {
            row["record_type"] == "capture_event"
                && row["capture_event"]["event"] == "transport_failure"
        })
        .collect::<Vec<_>>();
    let [loss] = losses.as_slice() else {
        return Err("expected exactly one real primary loss".into());
    };
    assert_eq!(loss["connection"], "a");
    assert_eq!(loss["capture_event"]["category"], "clean_eof");
    assert_eq!(loss["capture_event"]["session_id"], prior_a);
    assert_eq!(loss["sample_loss"], "unknown");
    let a_root = first_root.join("raw");
    let b_root = root.path().join("runs/b/raw");
    let old_a = verify_originals(
        &a_root,
        &previous_rows,
        "a",
        left,
        &prior_a,
        &[(0, 1, None)],
    )?;
    let old_b = verify_originals(
        &b_root,
        &previous_rows,
        "b",
        right,
        &prior_b,
        &[(0, 1, None), (BETWEEN, 4, None)],
    )?;
    verify_frontier_witnesses(
        &previous,
        &previous_rows,
        [&a_root, &b_root],
        [&old_a, &old_b],
    )?;

    let (_owned, endpoint) =
        start_cold_monitor_daemon(root.path(), &successor, &result_path, &pin)?;
    let (mut ipc, initial, _) = connect_local_monitor(&endpoint).await?;
    let product = initial
        .products
        .iter()
        .find(|item| read_monitor_product(item))
        .ok_or("initial served monitor")?;
    let cold: monitor::Monitor = serde_json::from_value(product.payload.clone())?;
    cold.validate()?;
    assert_eq!(cold.stations.len(), OWNERS.len());
    assert!(
        cold.stations
            .iter()
            .all(|row| row.active_transport_session.is_none()
                && row.health.channels.is_empty()
                && row.health.processing.frames_consumed == 0)
    );
    assert!(
        initial
            .products
            .iter()
            .all(|row| row.product_kind != ProductKind::WaveformViewport)
    );
    let before_peers: Value =
        serde_json::from_slice(&fs::read(final_root.join("checkpoint.json"))?)?;
    assert!(closed_checkpoint(&before_peers, BETWEEN));
    let (mut a, mut b) = timeout(Duration::from_secs(8), async {
        tokio::try_join!(
            accept_route(&listener_a, left, None),
            accept_route(&listener_b, right, None)
        )
    })
    .await??;
    tokio::try_join!(
        send_round(&mut a, left, BETWEEN, 1),
        send_round(&mut b, right, BETWEEN, 1)
    )?;
    let cut = monitor_over_local_pipe(&mut ipc, |cut| {
        cut.stations.len() == OWNERS.len()
            && cut.stations.iter().all(|row| {
                row.health.channels.len() == CHANNELS.len()
                    && row.health.channels.iter().all(|channel| {
                        channel.sample_start_utc.unix_nanos() == sample_start(BETWEEN)
                            && Some(channel.transport_session.as_str())
                                == row.active_transport_session.as_deref()
                    })
                    && row.health.processing.frames_consumed == u64::from(on_a(&row.station))
            })
    })
    .await?;
    let fresh_a = route_session(&cut, left, 0)?;
    let fresh_b = route_session(&cut, right, 0)?;
    assert_ne!(fresh_a, prior_a);
    assert_ne!(fresh_a, empty_a);
    assert_ne!(fresh_b, prior_b);
    tokio::try_join!(
        send_round(&mut a, left, AFTER_BOTH, 4),
        send_round(&mut b, right, AFTER_BOTH, 4)
    )?;
    let bytes = wait_checkpoint_for(&final_root.join("result.json"), |run| {
        run["status"] == "stopped"
    })
    .await?;
    let result: Value = serde_json::from_slice(&bytes)?;
    let rows = verified_cold_journal(&final_root, &result)?;
    assert_eq!(result["predecessor"]["mode"], "cold_finalized_predecessor");
    assert_eq!(result["predecessor"]["result_sha256"], pin);
    assert_eq!(result["predecessor"]["restored_frontiers"], OWNERS.len());
    assert_eq!(
        result["predecessor"]["verified_raw_records"],
        old_a.len() + old_b.len()
    );
    for flag in [
        "old_monotonic_clock_restored",
        "provider_resume_restored",
        "signal_history_restored",
    ] {
        assert_eq!(result["predecessor"][flag], false);
    }
    assert_eq!(result["warning_capability"], false);
    assert!(result["authority_failure"].is_null());
    let captured_a = verify_originals(
        &final_root.join("raw"),
        &rows,
        "a",
        left,
        &fresh_a,
        &[(BETWEEN, 1, None), (AFTER_BOTH, 4, None)],
    )?;
    let captured_b = verify_originals(
        &root.path().join("runs/cold-b/raw"),
        &rows,
        "b",
        right,
        &fresh_b,
        &[(BETWEEN, 1, Some(BETWEEN)), (AFTER_BOTH, 4, None)],
    )?;
    let stations = result["stations"]
        .as_array()
        .ok_or("resumed station summaries")?;
    assert_eq!(stations.len(), OWNERS.len());
    for station in stations {
        let name = station["station"]
            .as_str()
            .ok_or("resumed station identity")?;
        assert!(OWNERS.contains(&name));
        let affected = on_a(name);
        let expected = if affected { 0 } else { BETWEEN };
        let restored = rows
            .iter()
            .filter(|row| {
                row["record_type"] == "closed_progress_restored" && row["station"] == name
            })
            .collect::<Vec<_>>();
        let [restore] = restored.as_slice() else {
            return Err("one restored row per station".into());
        };
        assert_eq!(
            restore["closed_progress"][0]["finalized_through_start_utc"],
            sample_start(expected)
        );
        assert_eq!(
            station["runtime"]["processing"]["frames_consumed"],
            if affected { 2 } else { 1 }
        );
        assert_eq!(station["runtime"]["working_state"]["restored_frontiers"], 1);
        let closed = station["runtime"]["working_state"]["closed_progress"]
            .as_array()
            .ok_or("successor station closed progress")?;
        let [closed] = closed.as_slice() else {
            return Err("one fresh physical frontier per station".into());
        };
        assert_eq!(
            closed["finalized_through_start_utc"],
            sample_start(AFTER_BOTH)
        );
        assert_eq!(
            station["runtime"]["working_state"]["late_or_duplicate_inputs_withheld"],
            if affected { 0 } else { 3 }
        );
        assert_eq!(station["counters"]["processed_records"], 6);
        assert_eq!(station["counters"]["queue_drops"], 0);
    }
    assert_eq!(fs::read(&result_path)?, previous_bytes);
    assert_eq!(
        verified_cold_journal(&first_root, &previous)?,
        previous_rows
    );
    println!(
        "{}",
        json!({"predecessor_originals_by_route": [old_a.len(), old_b.len()],
        "predecessor_result_sha256": pin, "predecessor_journal_sha256": previous["journal"]["sha256"],
        "successor_journal_sha256": result["journal"]["sha256"],
        "successor_originals_by_route": [captured_a.len(), captured_b.len()], "restored_stations": OWNERS.len(),
        "between_frontiers_sample_utc": sample_start(BETWEEN), "a_first_supported_windows": PER_ROUTE,
        "b_raw_verified_and_late": PER_ROUTE * CHANNELS.len(), "b_new_windows_after_both": PER_ROUTE})
    );
    Ok(())
}
