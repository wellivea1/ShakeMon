//! Authored TCP exercise for the source dependencies and independent motion lane.

use std::{path::PathBuf, time::Duration};

use eew_core::{Clock, ManualClock};
use eew_domain::{ContentHash, DurationNanos, MonotonicTimestamp};

use super::*;

const ORIGIN: i64 = 1_484_006_400_000_000_000;
const PACKET_STEP: DurationNanos = DurationNanos::from_nanos(250_000_000);
const LEFT: [&str; 5] = ["REG01", "REG02", "REG03", "REG07", "REG08"];
const RIGHT: [&str; 5] = ["REG04", "REG05", "REG06", "REG09", "REG10"];
const PRESSURE_STATIONS: [&str; 4] = ["REG07", "REG08", "REG09", "REG10"];
const FIRST_PACKETS: u8 = 25;
const CHANGING_EPOCHS: u8 = 21;
const PAUSE_PACKETS: u8 = 4;
const TOTAL_STABLE_PACKETS: u8 = 49;
const SECOND_ONSET: u32 = 43;
const POLICY_CUTS_PER_EPOCH: u64 = 64;

fn selection(root: &Path, label: &str, value: &Value) -> Result<Value, Box<dyn Error>> {
    let path = root.join(format!("{label}.json"));
    let bytes = serde_json::to_vec(value)?;
    fs::write(&path, &bytes)?;
    Ok(json!({"path":path,"sha256":format!("{:x}", Sha256::digest(bytes))}))
}

fn project_source_and_motion(
    descriptor: &mut Value,
    root: &Path,
    projection_interval: Option<u64>,
    lease_nanos: u64,
) -> Result<(), Box<dyn Error>> {
    let source = regional_fixture::source_config();
    let mut grid = source["source"]["fitting"]["grid"].clone();
    grid["rows"] = json!(5);
    grid["columns"] = json!(4);
    descriptor["verified_source"] = selection(root, "pressure-source", &source)?;
    descriptor["verified_source"]["authority"] = json!("authored.regional.receiver-decision");
    descriptor["verified_source_prediction"] = selection(
        root,
        "pressure-prediction",
        &json!({
            "model_id":"boore-atkinson-2008-original-usgs-reference/1",
            "grid":grid,"region":"western_north_america_active_shallow_crust",
            "fault_style":"unspecified","distance_basis":"point_surface_projection_scenario",
            "reference_site":{"vs30_mps":760.0,"label":"authored reference rock"},
            "selected_sa_periods_s":[],
        }),
    )?;
    let stamp = "2017-01-10T00:00:00Z";
    let site = json!({
        "schema_version":eew_protocol::MONITORED_SITE_STATE_SCHEMA,
        "site_id":"authored.receiver.target","revision":1,"label":"Authored conditional target",
        "latitude_degrees":34.01,"longitude_degrees":-118.0,"horizontal_uncertainty_metres":100.0,
        "location_source":"manual","acquired_utc":stamp,"created_utc":stamp,"updated_utc":stamp,
        "persistence":"local_file","privacy":"private_local_exact","active":true,
    });
    descriptor["verified_source_sites"] = selection(root, "pressure-sites", &json!([site]))?;
    descriptor["verified_conditional_source_policy"] = selection(
        root,
        "pressure-conditional",
        &json!({
            "site":site,"evidence_class":"component_only",
            "policy":{"profiles":[{
                "policy_id":"authored.conditional.receiver","policy_class":"human","measure":"pga",
                "rule":{"kind":"conditional_source","exceedance_threshold_si":0.1,
                    "minimum_nominal_lead_s":0.25,"velocity_model":source["source"]["fitting"]["model"]},
                "levels":[{"ordinal":1,"issue_score":0.4,"retain_score":0.2}],
                "maximum_lease_nanos":4_000_000_000_u64,
            }]},
        }),
    )?;
    descriptor["verified_conditional_source_policy"]["authority"] =
        json!("authored.regional.receiver-conditional");
    descriptor["verified_direct_motion"] = selection(
        root,
        "pressure-motion",
        &json!({
            "grid":{"grid_id":"authored-receiver-pressure","crs":"EPSG:4326","rows":3,"columns":3,
                "min_latitude_deg":33.95,"max_latitude_deg":34.1,
                "min_longitude_deg":-118.1,"max_longitude_deg":-117.9},
            "radius_km":35.0,"extrapolation_radius_km":10.0,"decay_exponent":1.0,
            "maximum_data_age_nanos":60_000_000_000_u64,
        }),
    )?;
    descriptor["verified_direct_motion"]["authority"] = json!("authored.regional.receiver-motion");
    descriptor["verified_direct_motion"]["maximum_cell_comparisons"] = json!(100_000);
    if let Some(interval) = projection_interval {
        descriptor["verified_direct_motion_interval_millis"] = json!(interval);
    }
    descriptor["verified_observed_policy"] =
        host_policy::policy_selection_with_lease(root, lease_nanos)?;
    descriptor["verified_observed_policy_publication_epochs"] = json!({
        "maximum_epochs": 8, "cuts_per_epoch": POLICY_CUTS_PER_EPOCH,
    });
    Ok(())
}

fn descriptor(
    root: &Path,
    left: u16,
    right: u16,
    projection_interval: Option<u64>,
    lease_nanos: u64,
) -> Result<PathBuf, Box<dyn Error>> {
    let stable_xml = regional_fixture::metadata_for_stations(
        "2000",
        "Stable authored receiver control",
        STATIONS.into_iter().zip(AUTHORED_SOURCE_RECEIVERS),
    );
    let all_stations = LEFT.into_iter().chain(RIGHT).collect::<Vec<_>>();
    let path = pooled_descriptor(root, left, right, &all_stations, &stable_xml)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let metadata = config["metadata"]
        .as_array_mut()
        .ok_or("receiver metadata")?;
    for station in PRESSURE_STATIONS {
        let xml = regional_fixture::metadata_with_triplet_epochs(station, CHANGING_EPOCHS, true)?;
        let xml_path = root.join(format!("{station}-epochs.xml"));
        fs::write(&xml_path, &xml)?;
        let mut entry = metadata[0].clone();
        entry["path"] = json!(xml_path);
        entry["sha256"] = json!(format!("{:x}", Sha256::digest(xml.as_bytes())));
        metadata.push(entry);
    }
    project_source_and_motion(&mut config, root, projection_interval, lease_nanos)?;
    fs::write(&path, serde_json::to_vec(&config)?)?;
    for (old, new) in [
        ("max_records = 18", "max_records = 740"),
        ("max_file_count = 64", "max_file_count = 1500"),
        (
            "max_original_payload_bytes = 32768",
            "max_original_payload_bytes = 1048576",
        ),
        (
            "max_finalized_bytes = 1048576",
            "max_finalized_bytes = 8388608",
        ),
        ("max_duration_millis = 5000", "max_duration_millis = 120000"),
        ("frame_timeout_ms = 5000", "frame_timeout_ms = 30000"),
    ] {
        replace_profile_limits(&path, old, new)?;
    }
    Ok(path)
}

fn packets(
    stations: &[&str],
    first: u8,
    end: u8,
    onset: u32,
) -> Result<Vec<Vec<Vec<u8>>>, Box<dyn Error>> {
    (first..end)
        .map(|second| {
            let mut batch = Vec::new();
            for station in stations {
                for (index, channel) in CHANNELS.iter().enumerate() {
                    let sequence = u64::from(second) * 3 + u64::try_from(index)? + 1;
                    batch.push(regional_fixture::frame_with_onset(
                        station,
                        channel,
                        u32::from(second),
                        sequence,
                        0,
                        onset,
                    )?);
                }
            }
            Ok(batch)
        })
        .collect()
}

fn recovery_packets(stations: &[&str; 5], first: u8) -> Result<Vec<Vec<Vec<u8>>>, Box<dyn Error>> {
    let mut batches = packets(&stations[..3], first, TOTAL_STABLE_PACKETS, SECOND_ONSET)?;
    let mut pressure = packets(&stations[3..], first, first + 1, SECOND_ONSET)?;
    batches[0].append(&mut pressure[0]);
    Ok(batches)
}

struct Peers {
    left: TcpStream,
    right: TcpStream,
    journal: PathBuf,
    progress: StationDeliveryProgress,
    delivered: usize,
    clock: Arc<ManualClock>,
}

impl Peers {
    async fn send(
        &mut self,
        left: Vec<Vec<Vec<u8>>>,
        right: Vec<Vec<Vec<u8>>>,
    ) -> Result<(), PeerError> {
        for (left, right) in left.into_iter().zip(right) {
            self.clock.advance(PACKET_STEP)?;
            for (left, right) in left.iter().zip(&right) {
                tokio::try_join!(self.left.write_all(left), self.right.write_all(right))?;
                self.delivered += 2;
            }
            self.progress.wait(&self.journal, self.delivered).await?;
        }
        Ok(())
    }
}

fn source_head(row: &Value) -> bool {
    row["products"].as_array().is_some_and(|products| {
        products
            .iter()
            .any(|p| p["product_kind"] == "source_revision" && p["lifecycle"] == "active")
    })
}

fn check_projections(
    primary: &Path,
    result: &Value,
    paused: std::ops::Range<u64>,
) -> Result<(), Box<dyn Error>> {
    const DERIVED_SEGMENT_BYTES: usize = 8 * 1024 * 1024;
    let source = &result["verified_source"];
    let during = |name: &str, lane: &Value| -> Result<Vec<Value>, Box<dyn Error>> {
        Ok(journal_rows(
            &primary.join(format!("{name}.jsonl")),
            &lane["journal"],
            Some(DERIVED_SEGMENT_BYTES),
        )?
        .into_iter()
        .filter(|row| {
            row["processing_clock"]["monotonic"]
                .as_u64()
                .is_some_and(|at| paused.contains(&at))
        })
        .filter_map(|mut row| row["products"].take().as_array().cloned())
        .flatten()
        .collect())
    };
    let forecasts = during("regional-source-prediction", &source["predictions"])?;
    assert_eq!(forecasts.len(), 2);
    assert!(
        forecasts
            .iter()
            .all(|field| field["lifecycle"] == "cancelled")
    );
    let arrivals = during("regional-site-arrivals", &source["site_references"])?;
    assert_eq!(arrivals.len(), 1);
    assert_eq!(arrivals[0]["payload"]["parent_count"], 0);
    let motion = during("regional-direct-motion", &result["verified_direct_motion"])?;
    assert!(motion.iter().any(|grid| grid["lifecycle"] == "active"));
    Ok(())
}

#[tokio::test]
#[ignore = "sustained authored TCP source saturation, recovery and independent decision evidence"]
async fn receiver_saturation_withdraws_native_source_and_preserves_independent_motion()
-> Result<(), Box<dyn Error>> {
    run_receiver_saturation(Some(250), 250_000_000).await
}

#[tokio::test]
#[ignore = "sustained unpaced authored TCP source and observed-policy recovery"]
async fn unpaced_observed_policy_closes_and_replays_accounted_grid_omissions()
-> Result<(), Box<dyn Error>> {
    run_receiver_saturation(None, 1_500_000_000).await
}

#[tokio::test]
#[ignore = "sustained unpaced authored TCP with short leases reaching terminal capacity"]
async fn unpaced_observed_policy_closes_and_replays_past_terminal_capacity()
-> Result<(), Box<dyn Error>> {
    run_receiver_saturation(None, 250_000_000).await
}

#[expect(
    clippy::print_stdout,
    reason = "the opt-in exercise reports journal evidence"
)]
async fn run_receiver_saturation(
    projection_interval: Option<u64>,
    lease_nanos: u64,
) -> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let a = TcpListener::bind("127.0.0.1:0").await?;
    let b = TcpListener::bind("127.0.0.1:0").await?;
    let path = descriptor(
        root.path(),
        a.local_addr()?.port(),
        b.local_addr()?.port(),
        projection_interval,
        lease_nanos,
    )?;
    let primary = root.path().join("runs/a");
    let source = primary.join("regional-source.journal");
    let station = primary.join("regional.jsonl");
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            ORIGIN + i64::from(FIRST_PACKETS) * 1_000_000_000,
        )?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let peer_clock = clock.clone();
    let first_left = packets(&LEFT[..3], 0, FIRST_PACKETS, 16)?;
    let first_right = packets(&RIGHT[..3], 0, FIRST_PACKETS, 16)?;
    let pressure_left = packets(&LEFT[3..], 0, CHANGING_EPOCHS - 1, 16)?;
    let pressure_right = packets(&RIGHT[3..], 0, CHANGING_EPOCHS - 1, 16)?;
    let extra_left = packets(&LEFT[3..], CHANGING_EPOCHS - 1, CHANGING_EPOCHS, 16)?;
    let extra_right = packets(&RIGHT[3..], CHANGING_EPOCHS - 1, CHANGING_EPOCHS, 16)?;
    let first_after = FIRST_PACKETS + PAUSE_PACKETS;
    let pause_left = packets(&LEFT[..3], FIRST_PACKETS, first_after, SECOND_ONSET)?;
    let pause_right = packets(&RIGHT[..3], FIRST_PACKETS, first_after, SECOND_ONSET)?;
    let recovery_left = recovery_packets(&LEFT, first_after)?;
    let recovery_right = recovery_packets(&RIGHT, first_after)?;
    let (stop, shutdown) = watch::channel(false);
    let peer = tokio::spawn(async move {
        let ((mut left, _), (mut right, _)) = tokio::try_join!(a.accept(), b.accept())?;
        tokio::try_join!(negotiate(&mut left), negotiate(&mut right))?;
        let mut peers = Peers {
            left,
            right,
            journal: station,
            progress: StationDeliveryProgress::default(),
            delivered: 0,
            clock: peer_clock,
        };
        peers.send(first_left, first_right).await?;
        let initial = wait_for_derived_row(&source, "initial native source", source_head).await?;
        peers.send(pressure_left, pressure_right).await?;
        // The first 20 pressure epochs put 240 entries alongside the 18
        // stable entries. Observe their deferral before advancing the clock.
        let deferred = wait_for_source_work(&source, "deferred").await?;
        assert_eq!(deferred["source_fit_work"]["limit"], "receiver_epochs");
        let deferred_at = deferred["processing_clock"]["monotonic"]
            .as_u64()
            .ok_or("receiver deferral clock")?;
        let retry = deferred["source_fit_work"]["retry_at_monotonic"]
            .as_u64()
            .ok_or("receiver retry")?;
        assert_eq!(retry - deferred_at, 30_000_000_000);
        peers.send(extra_left, extra_right).await?;
        peers.send(pause_left, pause_right).await?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = peers.clock.now()?.monotonic.nanos();
        peers
            .clock
            .advance(DurationNanos::from_nanos(retry - before))?;
        let resumed = wait_for_source_work(&source, "resumed").await?;
        assert_eq!(resumed["processing_clock"]["monotonic"], retry);
        peers.send(recovery_left, recovery_right).await?;
        let fresh = wait_for_derived_row(&source, "native source from post-cut pulses", |row| {
            row["processing_clock"]["monotonic"]
                .as_u64()
                .is_some_and(|t| t > retry)
                && source_head(row)
        })
        .await?;
        stop.send_replace(true);
        tokio::time::timeout(Duration::from_secs(7), async {
            let mut left = [0];
            let mut right = [0];
            let closed =
                tokio::try_join!(peers.left.read(&mut left), peers.right.read(&mut right))?;
            assert_eq!(closed, (0, 0));
            Ok::<_, PeerError>(())
        })
        .await??;
        Ok::<_, PeerError>((peers.delivered, initial, deferred, resumed, fresh))
    });
    let context = ConfigValidationContext::new(None, root.path().join("unused"));
    let result = eewd::development_regional::run_with_options(
        &path,
        &context,
        producer()?,
        clock,
        shutdown,
        eewd::development_regional::RegionalRunOptions {
            working_retirement: true,
            station_motion: true,
            ..Default::default()
        },
    )
    .await?;
    let (verified, first, deferred, resumed, fresh) = peer.await?.map_err(|error| {
        format!(
            "{error}; source={}; motion={}; observed={}; connections={}",
            result["verified_source"],
            result["verified_direct_motion"],
            result["verified_observed_policy"],
            result["connections"]
        )
    })?;
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert_eq!(verified, 1146);
    for connection in result["connections"].as_array().ok_or("connections")? {
        assert_eq!(connection["read_back_verified_records"], verified / 2);
    }
    for station in result["stations"].as_array().ok_or("stations")? {
        assert_eq!(station["counters"]["generation_resets"], 0);
    }
    assert_eq!(
        result["verified_source"]["processing"]["registered_epochs"],
        30
    );
    let source = &result["verified_source"];
    for lane in [
        source,
        &source["site_references"],
        &source["predictions"],
        &source["conditional_policy"],
        &result["verified_direct_motion"],
    ] {
        assert!(lane["failure"].is_null(), "{lane:#}");
        assert_eq!(lane["journal_terminal_state"], "closed");
    }
    let cancelled = deferred["products"]
        .as_array()
        .ok_or("source withdrawals")?;
    assert_eq!(cancelled.len(), 4);
    assert!(
        cancelled
            .iter()
            .all(|product| product["lifecycle"] == "cancelled")
    );
    let prior_source = cancelled
        .iter()
        .find(|p| p["product_kind"] == "source_revision")
        .ok_or("cancelled source")?;
    let fresh_source = fresh["products"]
        .as_array()
        .ok_or("new source products")?
        .iter()
        .find(|p| p["product_kind"] == "source_revision")
        .ok_or("new source revision")?;
    assert_ne!(prior_source["product_id"], fresh_source["product_id"]);
    let start = deferred["processing_clock"]["monotonic"]
        .as_u64()
        .ok_or("deferral")?;
    let end = resumed["processing_clock"]["monotonic"]
        .as_u64()
        .ok_or("resumption")?;
    check_projections(&primary, &result, start..end)?;
    let observed = &result["verified_observed_policy"];
    let conditional = &source["conditional_policy"]["signed_decisions"];
    assert!(observed["failure"].is_null(), "{observed:#}");
    assert_eq!(observed["unprocessed_accepted_batches"], 0);
    if projection_interval.is_some() {
        assert_eq!(observed["refused_batches"], 0);
    } else {
        let path = primary.join("result.json");
        let pin = ContentHash::from_bytes(Sha256::digest(fs::read(&path)?).into());
        let replay = eewd::development_regional::replay_observed_policy(&path, pin).await?;
        assert_eq!(replay["terminal_cut_sha256"], observed["last_cut_sha256"]);
        assert_eq!(
            replay["omitted_grid_batches"],
            observed["omitted_grid_batches"]
        );
        assert_eq!(replay["terminal_prunes"], observed["terminal_prunes"]);
        if lease_nanos == 250_000_000 {
            assert!(observed["terminal_prunes"].as_u64().is_some_and(|n| n > 0));
        }
    }
    assert_eq!(observed["terminal"], "upstream_closed");
    assert!(observed["declaration_sha256"].is_string());
    assert!(
        observed["decision_revisions"]
            .as_u64()
            .is_some_and(|n| n > 0)
    );
    assert!(conditional["failure"].is_null(), "{conditional:#}");
    assert_eq!(conditional["terminal"], "upstream_closed");
    assert_eq!(conditional["decision_revisions"], 0);
    assert_eq!(
        source["conditional_policy"]["processing"]["scored_assessments"],
        0
    );
    assert!(
        source["conditional_policy"]["processing"]["paired_assessments"]
            .as_u64()
            .is_some_and(|n| n > 0)
    );
    let report = json!({
        "verified_records":verified,"initial_clock":first["processing_clock"],
        "deferred_clock":deferred["processing_clock"],"resumed_clock":resumed["processing_clock"],
        "fresh_clock":fresh["processing_clock"], "native_source_cancelled":true,
        "observed_policy_cuts_per_epoch":POLICY_CUTS_PER_EPOCH,
        "motion_windows":result["verified_direct_motion"]["processing"]["window_products"],
        "conditional":conditional, "observed":observed,
    });
    println!("{report}");
    if let Some(path) = std::env::var_os("EEW_TEST_RECEIVER_DECISION_EVIDENCE") {
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        serde_json::to_writer_pretty(
            file,
            &json!({
                "scratch":root.path(), "summary":report, "first":first, "deferred":deferred,
                "resumed":resumed, "fresh":fresh, "run":result,
            }),
        )?;
        let _retained_authored_fixture = root.keep();
    }
    Ok(())
}
