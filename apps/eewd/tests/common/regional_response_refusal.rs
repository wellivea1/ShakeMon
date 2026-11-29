//! Authored localhost check for a complete triplet with one unsupported response design.
use super::*;
use eew_backend::{decision::DecisionView, live_station::motion::ResponseEligibility};
use eew_core::{Clock, ManualClock};
use eew_domain::{DurationNanos, MonotonicTimestamp};
use eew_ingest::{StationXmlLimits, admit_stationxml};
use eew_products::ground_motion_v2::StationMotionObservation;
use std::time::Duration;

const FIRST_UNSUPPORTED_SECOND: u8 = 5;
const FIRST_SAMPLE_UTC: i64 = 1_484_006_400_000_000_000;
const SWITCH_UTC: i64 = FIRST_SAMPLE_UTC + 5_000_000_000;
const EAST: &str = "FDSN:XF_REG01_00_H_H_E";
const UNSUPPORTED: &str = "unsupported_pole_zero_convention";

fn configure(root: &Path, port: u16) -> Result<(PathBuf, String), Box<dyn Error>> {
    let authored = regional_fixture::metadata_for_stations(
        "2000",
        "Authored required response refusal",
        [("REG01", (34.0, -118.0))],
    );
    let before = authored.replace(
        r#"locationCode="00" startDate="2016-01-01T00:00:00Z""#,
        r#"locationCode="00" startDate="2016-01-01T00:00:00Z" endDate="2017-01-10T00:00:05Z""#,
    );
    let (prefix, east) = authored
        .split_once(r#"<Channel code="HHE""#)
        .ok_or("one required east channel")?;
    let after = format!(
        r#"{prefix}<Channel code="HHE"{}"#,
        east.replacen("LAPLACE (RADIANS/SECOND)", "DIGITAL (Z-TRANSFORM)", 1),
    )
    .replace(
        r#"locationCode="00" startDate="2016-01-01T00:00:00Z""#,
        r#"locationCode="00" startDate="2017-01-10T00:00:05Z""#,
    );
    let path = pooled_descriptor(root, port, port, &["REG01", "REG02"], &before)?;
    let mut config: Value = serde_json::from_slice(&fs::read(&path)?)?;
    config["connections"]
        .as_array_mut()
        .ok_or("connections")?
        .truncate(1);
    config["stations"]
        .as_array_mut()
        .ok_or("stations")?
        .truncate(1);
    let replacement_path = root.join("successor-metadata.xml");
    fs::write(&replacement_path, after.as_bytes())?;
    let mut replacement = config["metadata"][0].clone();
    replacement["path"] = json!(replacement_path);
    replacement["sha256"] = json!(format!("{:x}", Sha256::digest(after.as_bytes())));
    config["metadata"]
        .as_array_mut()
        .ok_or("metadata")?
        .push(replacement);
    let triplet = CHANNELS.map(|channel| format!("FDSN:XF_REG01_00_H_H_{}", &channel[2..]));
    config["verified_station_assembly"] = json!({
        "maximum_wait_nanos":500_000_000_u64,
        "release":"complete_triplet_or_deadline", "triplets":[triplet],
    });
    config["verified_station_diagnostics"] = json!(true);
    config["verified_station_response_preparation_utc_nanos"] = json!(SWITCH_UTC);
    let grid = root.join("authored-response-grid.json");
    let bytes = serde_json::to_vec(&json!({
        "grid":{"grid_id":"authored.response.test","crs":"EPSG:4326","rows":3,"columns":3,
            "min_latitude_deg":33.95,"max_latitude_deg":34.05,"min_longitude_deg":-118.05,"max_longitude_deg":-117.95},
        "radius_km":25.0,"decay_exponent":1.0,"extrapolation_radius_km":12.0,
        "maximum_data_age_nanos":60_000_000_000_u64,
    }))?;
    fs::write(&grid, &bytes)?;
    config["verified_direct_motion"] = json!({
        "path":grid,"sha256":format!("{:x}", Sha256::digest(&bytes)),
        "authority":"authored.response.refusal","maximum_cell_comparisons":100_000,
    });
    config["verified_observed_policy"] = host_policy::policy_selection(root)?;
    fs::write(&path, serde_json::to_vec(&config)?)?;
    replace_profile_limits(&path, "max_records = 18", "max_records = 21")?;
    replace_profile_limits(
        &path,
        "max_duration_millis = 5000",
        "max_duration_millis = 15000",
    )?;
    Ok((path, after))
}

fn products(row: &Value) -> impl Iterator<Item = &Value> {
    row["products"].as_array().into_iter().flatten()
}

fn active_motion(product: &Value) -> bool {
    product["product_kind"] == "station_ground_motion" && product["lifecycle"] == "active"
}

fn refused_motion(product: &Value) -> bool {
    active_motion(product)
        && product["payload"]["response_eligibility"]["window_start_utc"] == SWITCH_UTC
}

fn grid_for_motion(grid: &Value, motion: &Value, measure: &str) -> bool {
    grid["measure"] == measure
        && grid["inputs"].as_array().is_some_and(|inputs| {
            inputs.iter().any(|parent| {
                parent["motion"]["observation_id"] == motion["product_id"]
                    && parent["revision"] == motion["revision"]
            })
        })
}

fn payload_sha256(payload: &Value) -> Result<String, serde_json::Error> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(payload)?)
    ))
}

async fn wait_product(
    journal: &Path,
    description: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Result<Value, Box<dyn Error>> {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            if let Some(product) = fs::read_to_string(journal)
                .unwrap_or_default()
                .lines()
                .rev()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .find_map(|row| products(&row).filter(|p| predicate(p)).last().cloned())
            {
                return product;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .map_err(|_| format!("missing {description} in {}", journal.display()).into())
}

fn read_site_content(publication: &Path, digest: &str) -> Result<Value, Box<dyn Error>> {
    let body = fs::read(publication.join("content").join(format!("{digest}.bin")))?;
    assert_eq!(digest, format!("{:x}", Sha256::digest(&body)));
    Ok(serde_json::from_slice(&body)?)
}

async fn wait_site(
    publication: &Path,
    description: &str,
    predicate: impl Fn(&Value) -> bool,
) -> Result<(Value, Value), Box<dyn Error>> {
    tokio::time::timeout(Duration::from_secs(8), async {
        for index in 1..=32 {
            let path = publication.join(format!("cut-{index:08}.json"));
            while !path.is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let cut: Value = serde_json::from_slice(&fs::read(path)?)?;
            let digest = cut["evaluation_sha256"]
                .as_str()
                .ok_or("site evaluation hash")?;
            let assessment = read_site_content(publication, digest)?;
            if let Some(parent) = assessment["parent_payload_sha256"].as_str()
                && predicate(&read_site_content(publication, parent)?)
            {
                return Ok((cut, assessment));
            }
        }
        Err(format!("site cut bound reached before {description}").into())
    })
    .await
    .map_err(|_| format!("timed out waiting for {description}"))?
}

#[tokio::test]
async fn complete_regional_triplet_refuses_only_the_admitted_unsupported_response()
-> Result<(), Box<dyn Error>> {
    let root = TempDir::new()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (descriptor, successor_xml) = configure(root.path(), listener.local_addr()?.port())?;
    let context = ConfigValidationContext::new(None, root.path().join("unused-platform"));
    let (stop, shutdown) = watch::channel(false);
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(SWITCH_UTC + 2_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let packets = frames(&["REG01"], FIRST_UNSUPPORTED_SECOND + 1)?;
    let supported_count = usize::from(FIRST_UNSUPPORTED_SECOND) * CHANNELS.len();
    let run = root.path().join("runs/a");
    let journal = run.join("regional.jsonl");
    let grid_journal = run.join("regional-direct-motion.jsonl");
    let policy = run.join("regional-observed-policy");

    let serve = async {
        Ok::<_, Box<dyn Error>>(
            eewd::development_regional::run_with_options(
                &descriptor,
                &context,
                producer()?,
                clock.clone(),
                shutdown,
                eewd::development_regional::RegionalRunOptions {
                    working_retirement: true,
                    station_motion: true,
                    ..Default::default()
                },
            )
            .await?,
        )
    };
    let feed = async {
        let (mut stream, _) = listener.accept().await?;
        negotiate(&mut stream)
            .await
            .map_err(|error| error.to_string())?;
        let mut progress = StationDeliveryProgress::default();
        for (index, packet) in packets[..supported_count].iter().enumerate() {
            stream.write_all(packet).await?;
            progress
                .wait(&journal, index + 1)
                .await
                .map_err(|error| error.to_string())?;
        }
        let earlier = wait_product(&journal, "supported station head", active_motion).await?;
        assert!(earlier["payload"]["pga"]["peaks"].is_object());
        assert!(earlier["payload"]["pgv"]["peaks"].is_object());
        // The live policy cut retains its exact PGA payload. The bounded
        // direct-grid journal itself is read after its segments are sealed.
        let (_, prior_site) = wait_site(
            &policy,
            "numeric site score for the supported head",
            |grid| grid_for_motion(grid, &earlier, "pga"),
        )
        .await?;
        assert!(prior_site["score"]["value"].is_number());
        assert!(prior_site["valid_until_monotonic"].is_number());
        clock.advance(DurationNanos::from_nanos(1_000_000))?;
        let next_cut = clock.now()?;
        assert!(
            next_cut.monotonic.nanos()
                < prior_site["valid_until_monotonic"]
                    .as_u64()
                    .ok_or("initial site lease")?
        );
        for (index, packet) in packets[supported_count..].iter().enumerate() {
            stream.write_all(packet).await?;
            progress
                .wait(&journal, supported_count + index + 1)
                .await
                .map_err(|error| error.to_string())?;
        }
        let refused =
            wait_product(&journal, "current refused station head", refused_motion).await?;
        let (site_cut, site) = wait_site(&policy, "site cut for refused source", |grid| {
            grid_for_motion(grid, &refused, "pga")
        })
        .await?;
        assert!(site["score"]["value"].is_null());
        assert!(site["score"]["unavailable"].is_string());
        assert!(site["valid_until_monotonic"].is_null());
        assert_eq!(site["warning_capability"], false);
        let decision: DecisionView = serde_json::from_value(site_cut["decision_view"].clone())?;
        let owner = decision
            .recorded_owner()?
            .ok_or("refused site's acknowledged lifecycle state")?;
        assert!(owner.records().all(|record| record.state.is_terminal()));
        stop.send_replace(true);
        Ok::<_, Box<dyn Error>>((earlier, refused))
    };
    let (result, (earlier, refused)) = tokio::time::timeout(Duration::from_secs(22), async {
        tokio::try_join!(serve, feed)
    })
    .await??;
    assert_eq!(result["status"], "stopped", "{result:#}");
    assert!(result["authority_failure"].is_null());
    assert_eq!(
        result["connections"][0]["read_back_verified_records"],
        packets.len()
    );
    assert_eq!(
        result["verified_station_motion"]["journal_terminal_state"],
        "closed"
    );
    assert_eq!(
        result["verified_direct_motion"]["journal_terminal_state"],
        "closed"
    );

    let grid_rows = journal_rows(
        &grid_journal,
        &result["verified_direct_motion"]["journal"],
        Some(8 * 1024 * 1024),
    )?;
    let refusal_hash = payload_sha256(&refused["payload"])?;
    for measure in ["pga", "pgv"] {
        let grid = grid_rows
            .iter()
            .flat_map(products)
            .find(|grid| {
                grid["product_kind"] == "ground_motion_grid"
                    && grid["lifecycle"] == "active"
                    && grid_for_motion(&grid["payload"], &refused, measure)
            })
            .ok_or("sealed grid for the refused station revision")?;
        let payload = &grid["payload"];
        let cells = payload["cells"].as_array().ok_or("direct cells")?;
        assert!(!cells.is_empty() && cells.iter().all(|cell| cell["value_si"].is_null()));
        let inputs = payload["inputs"].as_array().ok_or("direct inputs")?;
        assert_eq!(
            inputs.len(),
            1,
            "superseded station is still an input: {inputs:?}"
        );
        assert_eq!(inputs[0]["motion"]["inputs"], json!([]));
        assert_eq!(inputs[0]["payload_sha256"], refusal_hash);
    }
    let captured = FilesystemCaptureStorage::open_existing(run.join("raw"))?;
    let mut verified = verify_capture_directory(&captured)?;
    verified.sort_by_key(|capture| capture.record().metadata().identity().sequence().get());
    for (capture, packet) in verified.iter().zip(&packets) {
        assert_eq!(capture.record().payload(), packet);
    }
    assert_eq!(verified.len(), packets.len());
    let rows = journal_rows(&journal, &result, None)?;
    let terminal = rows
        .iter()
        .flat_map(products)
        .find(|product| {
            product["product_id"] == earlier["product_id"] && product["lifecycle"] == "expired"
        })
        .ok_or("missing terminal for the supported station head")?;
    assert_eq!(
        terminal["status_reason"],
        "superseded station metadata retired"
    );
    assert_eq!(
        terminal["revision"].as_u64(),
        earlier["revision"].as_u64().map(|revision| revision + 1)
    );
    assert_eq!(terminal["payload"], earlier["payload"]);
    assert_ne!(refused["product_id"], earlier["product_id"]);

    let current = rows
        .iter()
        .find(|row| products(row).any(|product| *product == refused))
        .ok_or("unavailable revision's own station delivery")?;
    assert_eq!(current["record_type"], "station_delivery");
    let observation = &current["frame_observations"][0];
    let window = &observation["components"];
    assert_eq!(window["component_count"], 3);
    assert_eq!(window["emission_reason"], "complete_triplet_coverage");
    let payload = &refused["payload"];
    let motion: StationMotionObservation = serde_json::from_value(payload.clone())?;
    assert!(motion.inputs.is_empty() && !motion.warning_capability);
    assert!(motion.pga.peaks.is_none() && motion.pgv.peaks.is_none());
    for measure in ["pga", "pgv"] {
        assert_eq!(
            payload[measure]["unavailable_reason"],
            "canonical_input_unavailable"
        );
    }
    let evidence = ResponseEligibility::from_payload(payload, &motion)
        .ok_or("current response refusal evidence")?;
    assert!(!evidence.incomplete_component_coverage);
    assert_eq!(evidence.window_start_utc.unix_nanos(), SWITCH_UTC);
    assert_eq!(evidence.channels.len(), 3);
    let admitted = admit_stationxml(
        successor_xml.as_bytes(),
        StationXmlSnapshotProvenance::new(
            ProviderId::new("authored-metadata")?,
            EndpointId::new("authored-metadata-endpoint")?,
            TransportSessionId::new("authored-metadata-session")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?),
            "https://metadata.invalid/authored.xml",
        )?,
        StationXmlLimits::default(),
    )?;
    let prepared = result["station_response_preparation"]["channels"]
        .as_array()
        .ok_or("prepared responses")?;
    for channel in &evidence.channels {
        let source = &channel.canonical_source;
        let epoch = admitted
            .catalog()
            .resolve(source, evidence.window_start_utc)
            .ok_or("current authored response epoch")?;
        assert_eq!(
            channel.metadata_snapshot_sha256,
            epoch.snapshot_sha256().to_hex()
        );
        assert_eq!(channel.metadata_epoch_sha256, epoch.epoch_sha256().to_hex());
        assert_eq!(
            channel.response_sha256,
            epoch.response_sha256().map(|digest| digest.to_hex())
        );
        let raw = verified[supported_count..]
            .iter()
            .find(|capture| capture.receipt().record_id == channel.capture_record_id)
            .ok_or("current channel's original verified receipt")?;
        assert!(rows.iter().any(|row| row["capture"] == json!(raw.receipt())
            && row["normalization"]["canonical_source"] == *source));
        let correction = observation["physical_stages"]["channels"]
            .as_array()
            .ok_or("physical stages")?
            .iter()
            .find(|stage| stage["canonical_source"] == *source)
            .ok_or("same channel's physical stages")?;
        assert_eq!(channel.correction, correction["correction"]);
        let preparation = prepared
            .iter()
            .find(|entry| entry["source"] == *source)
            .ok_or("same channel's preparation")?;
        assert_eq!(preparation["epoch_sha256"], channel.metadata_epoch_sha256);
        if source == EAST {
            assert_eq!(preparation["status"], "unavailable");
            assert_eq!(preparation["detail"]["reason"], UNSUPPORTED);
            assert_eq!(channel.correction["state"], "unavailable");
            assert_eq!(channel.correction["reason"]["reason"], UNSUPPORTED);
            assert!(channel.validity.is_none());
        } else {
            assert_eq!(preparation["status"], "ready");
            assert_eq!(channel.correction["state"], "available");
        }
    }
    assert!(
        evidence
            .channels
            .iter()
            .any(|channel| channel.canonical_source == EAST)
    );
    Ok(())
}
