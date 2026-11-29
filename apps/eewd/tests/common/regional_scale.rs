//! Paced authored capture and scoped reconnect through the ordinary station monitor.

use std::{collections::BTreeMap, time::Duration};

use tokio::time::{Instant, sleep_until, timeout};

use super::*;

#[path = "regional_scale_cold.rs"]
mod cold;

const OWNERS: [&str; 10] = [
    "REG01", "REG02", "REG03", "REG07", "REG08", "REG04", "REG05", "REG06", "REG09", "REG10",
];
const PER_ROUTE: usize = 5;
const ROUNDS: u8 = 15;
const LOSS_BEFORE: u8 = 6;
const RESUME_AT: u8 = 10;
const SECOND: i64 = 1_000_000_000;
const ORIGIN: i64 = 1_484_006_400_000_000_000;

fn outage(second: u8) -> bool {
    (LOSS_BEFORE..RESUME_AT).contains(&second)
}

fn sample_start(second: u8) -> i64 {
    ORIGIN + i64::from(second) * SECOND
}

fn first_sequence(second: u8, affected: bool) -> u64 {
    let skipped = if affected && second >= RESUME_AT {
        RESUME_AT - LOSS_BEFORE
    } else {
        0
    };
    u64::from(second - skipped) * 3 + 1
}

async fn send_round(
    peer: &mut TcpStream,
    owners: &[&str],
    second: u8,
    sequence_start: u64,
) -> Result<(), Box<dyn Error>> {
    for station in owners {
        for (index, channel) in CHANNELS.iter().enumerate() {
            let sequence = sequence_start + u64::try_from(index)?;
            peer.write_all(&frame(station, channel, second, sequence, 0)?)
                .await?;
        }
    }
    Ok(())
}

async fn accept_route(
    listener: &TcpListener,
    owners: &[&str],
    resume: Option<u64>,
) -> Result<TcpStream, Box<dyn Error>> {
    let (mut peer, address) = listener.accept().await?;
    assert!(address.ip().is_loopback());
    let commands = negotiate(&mut peer)
        .await
        .map_err(|error| error.to_string())?;
    let mut advertised = commands
        .iter()
        .filter_map(|line| line.strip_prefix("STATION XF_"))
        .collect::<Vec<_>>();
    advertised.sort_unstable();
    assert_eq!(advertised, owners);
    let expected = resume.map_or_else(|| "DATA".to_owned(), |cursor| format!("DATA {cursor}"));
    assert_eq!(
        commands
            .iter()
            .filter(|line| line.starts_with("DATA"))
            .collect::<Vec<_>>(),
        vec![&expected; owners.len()]
    );
    for channel in CHANNELS {
        let expected = format!("SELECT 00_H_H_{}.3D", &channel[2..]);
        assert_eq!(
            commands
                .iter()
                .filter(|line| line.as_str() == expected)
                .count(),
            owners.len()
        );
    }
    Ok(peer)
}

async fn await_roster(
    service: &mut BackendService,
    receivers: &mut [(String, watch::Receiver<Arc<View>>)],
    second: u8,
) -> Result<monitor::Monitor, Box<dyn Error>> {
    for (station, receiver) in receivers {
        let empty = OWNERS[..PER_ROUTE].contains(&station.as_str()) && outage(second);
        let end = if empty {
            sample_start(LOSS_BEFORE)
        } else {
            sample_start(second + 1)
        };
        wait_for_view(receiver, |view| {
            let Some(active) = view.active_transport_session.as_deref() else {
                return false;
            };
            view.health.transport_link == LinkState::Connected
                && view.health.channels.len() == CHANNELS.len()
                && view.health.channels.iter().all(|channel| {
                    channel.sample_end_utc.unix_nanos() == end
                        && (channel.transport_session == active) != empty
                })
        })
        .await?;
    }
    monitor_cut(service)
}

fn route_session(
    roster: &monitor::Monitor,
    owners: &[&str],
    known_loss: u64,
) -> Result<String, Box<dyn Error>> {
    let stations = roster
        .stations
        .iter()
        .filter(|row| owners.contains(&row.station.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(stations.len(), owners.len());
    let session = stations[0]
        .active_transport_session
        .clone()
        .ok_or("active route session")?;
    for row in stations {
        assert_eq!(row.network, "XF");
        assert_eq!(row.health.known_loss_events, known_loss);
        assert_eq!(
            row.active_transport_session.as_deref(),
            Some(session.as_str())
        );
        assert!(!row.health.data_age_qualified && !row.health.warning_capability);
        assert!(row.health.failure_category.is_none() && row.health.processing.failure.is_none());
    }
    Ok(session)
}

fn verify_route(
    directory: &Path,
    rows: &[Value],
    name: &str,
    owners: &[&str],
    prior_session: &str,
    successor_session: Option<&str>,
) -> Result<usize, Box<dyn Error>> {
    let stored = verify_capture_directory(&FilesystemCaptureStorage::open_existing(directory)?)?;
    let mut by_id = stored
        .iter()
        .map(|entry| (entry.receipt().record_id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let deliveries = rows
        .iter()
        .filter(|row| row["record_type"] == "station_delivery" && row["connection"] == name)
        .collect::<Vec<_>>();
    assert_eq!(by_id.len(), deliveries.len());
    for station in owners {
        let mut inputs = deliveries
            .iter()
            .copied()
            .filter(|row| row["station"] == *station);
        for second in 0..ROUNDS {
            if successor_session.is_some() && outage(second) {
                continue;
            }
            let active = successor_session.filter(|_| second >= RESUME_AT);
            for (ordinal, channel) in CHANNELS.iter().enumerate() {
                let row = inputs.next().ok_or("missing original station delivery")?;
                let sequence =
                    first_sequence(second, successor_session.is_some()) + u64::try_from(ordinal)?;
                let norm = &row["normalization"];
                assert_eq!(row["disposition"], "processed");
                assert!(row["failure"].is_null());
                assert_eq!(row["generation"], u64::from(active.is_some()));
                assert_eq!(norm["session_id"], active.unwrap_or(prior_session));
                assert_eq!(norm["transport_sequence"], sequence);
                assert_eq!(
                    norm["canonical_source"],
                    format!("FDSN:XF_{station}_00_H_H_{}", &channel[2..])
                );
                assert_eq!(norm["record_start_utc"], sample_start(second));
                assert_eq!(norm["record_end_exclusive_utc"], sample_start(second + 1));
                let receipt = row["capture"]["record_id"].as_str().ok_or("capture id")?;
                let original = by_id.remove(receipt).ok_or("unique verified capture")?;
                assert_eq!(serde_json::to_value(original.receipt())?, row["capture"]);
                let offered = frame(station, channel, second, sequence, 0)?;
                assert_eq!(original.record().payload(), offered.as_slice());
            }
        }
        assert!(inputs.next().is_none());
    }
    assert!(by_id.is_empty());
    Ok(deliveries.len())
}

fn ten_station_descriptor(
    root: &Path,
    a_port: u16,
    b_port: u16,
) -> Result<PathBuf, Box<dyn Error>> {
    let xml = regional_fixture::metadata_for_stations(
        "2000",
        "Authored ten-station route recovery",
        OWNERS.map(|owner| (owner, (34.0, -118.0))),
    );
    let path = pooled_descriptor(root, a_port, b_port, &OWNERS, &xml)?;
    for (old, new) in [
        ("max_records = 18", "max_records = 390"),
        ("max_file_count = 64", "max_file_count = 1024"),
        (
            "max_original_payload_bytes = 32768",
            "max_original_payload_bytes = 1048576",
        ),
        (
            "max_finalized_bytes = 1048576",
            "max_finalized_bytes = 4194304",
        ),
        ("max_duration_millis = 5000", "max_duration_millis = 60000"),
        ("frame_timeout_ms = 5000", "frame_timeout_ms = 15000"),
    ] {
        replace_profile_limits(&path, old, new)?;
    }
    let mut descriptor: Value = serde_json::from_slice(&fs::read(&path)?)?;
    descriptor["verified_station_assembly"] = json!({
        "maximum_wait_nanos": 2_000_000_000_u64,
        "release": "complete_triplet_or_deadline",
        "triplets": OWNERS.map(|station| ["Z", "N", "E"].map(|axis| format!("FDSN:XF_{station}_00_H_H_{axis}"))),
    });
    fs::write(&path, serde_json::to_vec(&descriptor)?)?;
    Ok(path)
}

#[tokio::test]
#[ignore = "explicit paced ten-station localhost capture and route recovery"]
#[expect(
    clippy::print_stdout,
    reason = "the opt-in control prints scoped engineering evidence"
)]
async fn authored_ten_station_runtime_sustains_a_healthy_route_through_reconnect()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener_a = TcpListener::bind("127.0.0.1:0").await?;
    let listener_b = TcpListener::bind("127.0.0.1:0").await?;
    let path = ten_station_descriptor(
        root.path(),
        listener_a.local_addr()?.port(),
        listener_b.local_addr()?.port(),
    )?;
    let journal = root.path().join("runs/a/regional.jsonl");
    let (monitor, ready) = eewd::development_regional::StationViewRequest::monitor();
    let (stop, stopped) = watch::channel(false);
    let clock = Arc::new(SystemClock::new());
    let daemon_clock = clock.clone();
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let run_producer = producer()?;
    let mut daemon = tokio::spawn(async move {
        eewd::development_regional::run_with_admission(
            &path,
            &context,
            run_producer,
            daemon_clock,
            stopped,
            eewd::development_regional::RegionalRunOptions {
                working_retirement: true,
                station_motion: true,
                ..Default::default()
            },
            eewd::development_regional::RegionalRunAdmission {
                station_view: Some(monitor),
                ..Default::default()
            },
        )
        .await
    });
    let driven = timeout(Duration::from_secs(48), async {
        let subscribed = ready.await?;
        let mut watchers = subscribed
            .iter()
            .map(|item| (item.station.station().to_owned(), item.receiver.clone()))
            .collect::<Vec<_>>();
        let mut service = empty_backend(clock)?;
        service.attach_development_regional_station_monitor(subscribed)?;
        assert_eq!(monitor_cut(&mut service)?.stations.len(), OWNERS.len());
        let (left, right) = OWNERS.split_at(PER_ROUTE);
        let (mut a, mut b) = tokio::try_join!(
            accept_route(&listener_a, left, None),
            accept_route(&listener_b, right, None)
        )?;
        let mut prior_a = String::new();
        let mut successor_a = String::new();
        let mut healthy_b = String::new();
        let mut round_offers = Vec::new();
        let mut progress = StationDeliveryProgress::default();
        let mut sent = 0;
        let mut next = Instant::now();
        for second in 0..ROUNDS {
            sleep_until(next).await;
            let offered = Instant::now();
            round_offers.push(offered);
            next = offered + Duration::from_secs(1);
            if second == LOSS_BEFORE {
                a.shutdown().await?;
                drop(a);
                // Keep the unaffected route offering input while A renegotiates.
                let (fresh_a, ()) = tokio::try_join!(
                    accept_route(&listener_a, left, Some(u64::from(LOSS_BEFORE) * 3)),
                    async {
                        wait_for_grant_journal(&journal, |row| {
                            row["record_type"] == "capture_event"
                                && row["connection"] == "a"
                                && row["capture_event"]["event"] == "transport_failure"
                                && row["capture_event"]["category"] == "clean_eof"
                        })
                        .await?;
                        send_round(&mut b, right, second, first_sequence(second, false)).await
                    },
                )?;
                a = fresh_a;
            } else if outage(second) {
                send_round(&mut b, right, second, first_sequence(second, false)).await?;
            } else {
                tokio::try_join!(
                    send_round(&mut a, left, second, first_sequence(second, true)),
                    send_round(&mut b, right, second, first_sequence(second, false))
                )?;
            }
            sent += PER_ROUTE * 3 * if outage(second) { 1 } else { 2 };
            progress
                .wait(&journal, sent)
                .await
                .map_err(|error| error.to_string())?;
            let roster = await_roster(&mut service, &mut watchers, second).await?;
            let a_session = route_session(&roster, left, u64::from(second >= LOSS_BEFORE))?;
            let b_session = route_session(&roster, right, 0)?;
            if second == 0 {
                prior_a = a_session.clone();
                healthy_b = b_session.clone();
            }
            if second == LOSS_BEFORE {
                successor_a = a_session.clone();
                assert_ne!(successor_a, prior_a);
            }
            assert_eq!(
                a_session,
                if second < LOSS_BEFORE {
                    &prior_a
                } else {
                    &successor_a
                }
                .as_str()
            );
            assert_eq!(b_session, healthy_b);
        }
        Ok::<_, Box<dyn Error>>((a, b, prior_a, successor_a, healthy_b, round_offers))
    })
    .await;
    stop.send_replace(true);
    let finalized = timeout(Duration::from_secs(8), &mut daemon).await;
    if finalized.is_err() {
        daemon.abort();
    }
    let result = finalized???;
    let (_a, _b, prior_a, successor_a, healthy_b, offers) = driven??;
    assert_eq!(result["status"], "stopped");
    assert!(result["authority_failure"].is_null());
    let rows = verified_cold_journal(journal.parent().ok_or("journal root")?, &result)?;
    let left = verify_route(
        &root.path().join("runs/a/raw"),
        &rows,
        "a",
        &OWNERS[..PER_ROUTE],
        &prior_a,
        Some(&successor_a),
    )?;
    let right = verify_route(
        &root.path().join("runs/b/raw"),
        &rows,
        "b",
        &OWNERS[PER_ROUTE..],
        &healthy_b,
        None,
    )?;
    assert_eq!((left, right), (165, 225));
    for (route, count) in [("a", left), ("b", right)] {
        let connection = result["connections"]
            .as_array()
            .ok_or("connections")?
            .iter()
            .find(|row| row["connection"] == route)
            .ok_or("route result")?;
        assert_eq!(connection["read_back_verified_records"], count);
        assert!(connection["failure"].is_null());
    }
    let station_rows = result["stations"].as_array().ok_or("station results")?;
    assert_eq!(station_rows.len(), OWNERS.len());
    for row in station_rows {
        let station = row["station"].as_str().ok_or("station name")?;
        assert!(OWNERS.contains(&station));
        let affected = OWNERS[..PER_ROUTE].contains(&station);
        assert_eq!(row["selected_connection"], if affected { "a" } else { "b" });
        assert_eq!(
            row["counters"]["processed_records"],
            if affected { 33 } else { 45 }
        );
        assert_eq!(row["counters"]["generation_resets"], u64::from(affected));
        assert_eq!(row["counters"]["queue_drops"], 0);
        assert_eq!(row["counters"]["stale_generation_withheld"], 0);
        assert!(row["runtime"]["runtime_failure"].is_null());
    }
    let losses = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            row["record_type"] == "capture_event"
                && row["capture_event"]["event"] == "transport_failure"
        })
        .collect::<Vec<_>>();
    let [(loss_index, loss)] = losses.as_slice() else {
        return Err("expected one scoped route loss".into());
    };
    assert_eq!(loss["connection"], "a");
    assert_eq!(loss["capture_event"]["category"], "clean_eof");
    assert_eq!(loss["capture_event"]["session_id"], prior_a);
    assert_eq!(loss["sample_loss"], "unknown");
    let resumed = rows
        .iter()
        .position(|row| {
            row["record_type"] == "station_delivery"
                && row["connection"] == "a"
                && row["generation"] == 1
        })
        .ok_or("first recovered original input")?;
    let protected = rows[*loss_index + 1..resumed]
        .iter()
        .filter(|row| {
            row["record_type"] == "station_delivery"
                && row["connection"] == "b"
                && row["normalization"]["record_start_utc"]
                    .as_i64()
                    .is_some_and(|sample| {
                        (sample_start(LOSS_BEFORE)..sample_start(RESUME_AT)).contains(&sample)
                    })
        })
        .count();
    assert_eq!(protected, 60);
    let offer_intervals_ms = offers
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).as_millis())
        .collect::<Vec<_>>();
    assert!(offer_intervals_ms.iter().all(|interval| *interval >= 1000));
    let queue_max = station_rows
        .iter()
        .filter_map(|row| row["counters"]["maximum_queue_residence_nanos"].as_u64())
        .max()
        .ok_or("station queue timing")?;
    let receipt_to_processing_max = station_rows
        .iter()
        .filter_map(|row| row["counters"]["maximum_receipt_to_processing_nanos"].as_u64())
        .max()
        .ok_or("station receipt-to-processing timing")?;
    println!(
        "{}",
        json!({"authored_stations": OWNERS.len(), "original_records_by_route": {"a":left,"b":right},
        "affected_route_empty_rounds": RESUME_AT - LOSS_BEFORE, "offer_intervals_ms": offer_intervals_ms,
        "unaffected_route_original_records_after_loss_before_first_recovered_input": protected,
        "largest_station_queue_residence_nanos": queue_max, "authored_sample_seconds": ROUNDS,
        "largest_receipt_to_processing_nanos": receipt_to_processing_max,
        "receipt_clock": "unqualified host monotonic", "provider_contact": false})
    );
    Ok(())
}
