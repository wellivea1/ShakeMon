//! Authored localhost check for a complete triplet with one unsupported response design.
use super::*;
use eew_backend::{
    decision::{BackendDecision, DecisionView},
    live_station::motion::ResponseEligibility,
};
use eew_core::{Clock, DecisionAction, DecisionLifecycleRecord, ManualClock};
use eew_domain::{ContentHash, DurationNanos, MonotonicTimestamp};
use eew_ingest::{StationXmlLimits, admit_stationxml};
use eew_products::ground_motion_v2::StationMotionObservation;
use std::time::Duration;

const FIRST_UNSUPPORTED_SECOND: u8 = 5;
const FIRST_SAMPLE_UTC: i64 = 1_484_006_400_000_000_000;
const SWITCH_UTC: i64 = FIRST_SAMPLE_UTC + 5_000_000_000;
const EAST: &str = "FDSN:XF_REG01_00_H_H_E";
const UNSUPPORTED: &str = "unsupported_pole_zero_convention";
const MAX_SITE_CUTS: u64 = 32;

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

fn payload_sha256(payload: &Value) -> Result<ContentHash, serde_json::Error> {
    Ok(ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(payload)?).into(),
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

struct SiteCut {
    ordinal: u64,
    row: Value,
    assessment: Value,
    parent_sha256: Option<ContentHash>,
    parent: Option<Value>,
    sha256: String,
}

fn read_site_content(publication: &Path, digest: &str) -> Result<Value, Box<dyn Error>> {
    let body = fs::read(publication.join("content").join(format!("{digest}.bin")))?;
    assert_eq!(digest, format!("{:x}", Sha256::digest(&body)));
    Ok(serde_json::from_slice(&body)?)
}

fn read_site_cut(publication: &Path, ordinal: u64) -> Result<SiteCut, Box<dyn Error>> {
    let bytes = fs::read(publication.join(format!("cut-{ordinal:08}.json")))?;
    let row: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(row["ordinal"], ordinal);
    let digest = row["evaluation_sha256"]
        .as_str()
        .ok_or("site evaluation hash")?;
    let assessment = read_site_content(publication, digest)?;
    let parent_sha256: Option<ContentHash> = serde_json::from_value(
        assessment
            .get("parent_payload_sha256")
            .ok_or("site evaluation parent field")?
            .clone(),
    )?;
    let parent = parent_sha256
        .map(|digest| read_site_content(publication, &digest.to_hex()))
        .transpose()?;
    Ok(SiteCut {
        ordinal,
        row,
        assessment,
        parent_sha256,
        parent,
        sha256: format!("{:x}", Sha256::digest(&bytes)),
    })
}

async fn wait_site(
    publication: &Path,
    after: u64,
    description: &str,
    predicate: impl Fn(&SiteCut) -> bool,
) -> Result<SiteCut, Box<dyn Error>> {
    let mut last = Value::Null;
    let result = tokio::time::timeout(Duration::from_secs(8), async {
        for index in after + 1..=MAX_SITE_CUTS {
            let path = publication.join(format!("cut-{index:08}.json"));
            while !path.is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let cut = read_site_cut(publication, index)?;
            if predicate(&cut) {
                return Ok(cut);
            }
            last = json!({
                "ordinal":cut.ordinal,
                "trigger":cut.row["trigger"],
                "parent_sha256":cut.parent_sha256.map(|digest| digest.to_hex()),
                "station_parents":cut.parent.as_ref().and_then(|grid| grid["inputs"].as_array())
                    .map(|inputs| inputs.iter().map(|input| json!({
                        "observation_id":input["motion"]["observation_id"],
                        "revision":input["revision"]
                    })).collect::<Vec<_>>()),
                "score":cut.assessment["score"]["value"],
                "unavailable":cut.assessment["score"]["unavailable"],
            });
        }
        Err(format!("site cut bound reached before {description}; last cut {last}").into())
    })
    .await;
    result.map_err(|_| format!("timed out waiting for {description}; last cut {last}"))?
}

fn check_ordered_site_cuts(
    publication: &Path,
    summary: &Value,
    withdrawal_cut: u64,
    retired_grid_sha256: ContentHash,
) -> Result<(), Box<dyn Error>> {
    assert_eq!(summary["terminal"], "upstream_closed");
    assert!(summary["failure"].is_null(), "{summary:#}");
    assert_eq!(summary["refused_batches"], 0);
    assert_eq!(summary["unprocessed_accepted_batches"], 0);
    assert!(summary["omitted_grid_batches"].is_null());
    let count = summary["cuts"].as_u64().ok_or("confirmed site cuts")?;
    assert!((withdrawal_cut + 1..=MAX_SITE_CUTS).contains(&count));
    let mut previous_hash = Value::Null;
    let mut previous_head = None;
    for ordinal in 1..=count {
        let cut = read_site_cut(publication, ordinal)?;
        assert_eq!(cut.row["previous_cut_sha256"], previous_hash);
        previous_hash = json!(cut.sha256);
        assert_eq!(cut.row["warning_capability"], false);
        let view: DecisionView = serde_json::from_value(cut.row["decision_view"].clone())?;
        let revisions: Vec<DecisionLifecycleRecord> =
            serde_json::from_value(cut.row["decision_revisions"].clone())?;
        if previous_head != Some(view.acknowledged_head) {
            BackendDecision::verify_fresh_publication(
                &publication.join("decisions"),
                &view,
                previous_head,
                &revisions,
            )?;
        } else {
            assert!(revisions.is_empty());
        }
        previous_head = Some(view.acknowledged_head);
        if ordinal >= withdrawal_cut {
            assert_ne!(cut.parent_sha256, Some(retired_grid_sha256));
            assert!(cut.assessment["score"]["value"].is_null());
            assert!(cut.assessment["valid_until_monotonic"].is_null());
            let owner = view.recorded_owner()?.ok_or("acknowledged site owner")?;
            assert!(owner.records().all(|record| record.state.is_terminal()));
        }
    }
    assert_eq!(summary["last_cut_sha256"], previous_hash);
    Ok(())
}

fn check_ordered_grid_rows(
    rows: &[Value],
    prior_pga: &Value,
    refused: &Value,
) -> Result<(), Box<dyn Error>> {
    let prior = rows
        .iter()
        .position(|row| products(row).any(|product| product["payload"] == *prior_pga))
        .ok_or("original scored grid row")?;
    let advance = rows[prior + 1..]
        .iter()
        .position(|row| products(row).next().is_some())
        .ok_or("grid withdrawal row")?;
    let withdrawn = prior + 1 + advance;
    let original: Vec<_> = products(&rows[prior]).collect();
    let terminal: Vec<_> = products(&rows[withdrawn]).collect();
    assert_eq!(original.len(), 2);
    assert_eq!(terminal.len(), original.len());
    for grid in original {
        let expired = terminal
            .iter()
            .find(|entry| entry["product_id"] == grid["product_id"])
            .ok_or("terminal revision of the original grid")?;
        assert_eq!(expired["lifecycle"], "expired");
        assert_eq!(
            expired["status_reason"],
            "all original station motion withdrawn"
        );
        assert_eq!(expired["payload"], grid["payload"]);
        assert_eq!(
            expired["revision"].as_u64(),
            grid["revision"].as_u64().map(|revision| revision + 1)
        );
    }
    let refusal_hash = payload_sha256(&refused["payload"])?.to_hex();
    let mut measures = std::collections::BTreeSet::new();
    for grid in rows[withdrawn + 1..].iter().flat_map(products) {
        if grid["lifecycle"] == "active" {
            assert_eq!(grid["product_kind"], "ground_motion_grid");
            let payload = &grid["payload"];
            let measure = payload["measure"].as_str().ok_or("grid measure")?;
            assert!(grid_for_motion(payload, refused, measure));
            let inputs = payload["inputs"].as_array().ok_or("grid inputs")?;
            assert_eq!(inputs.len(), 1);
            assert_eq!(inputs[0]["motion"]["inputs"], json!([]));
            assert_eq!(inputs[0]["payload_sha256"], refusal_hash);
            let cells = payload["cells"].as_array().ok_or("grid cells")?;
            assert!(!cells.is_empty() && cells.iter().all(|cell| cell["value_si"].is_null()));
            measures.insert(measure);
        }
    }
    assert_eq!(measures.into_iter().collect::<Vec<_>>(), ["pga", "pgv"]);
    Ok(())
}

#[tokio::test]
async fn complete_regional_triplet_refuses_only_the_admitted_unsupported_response()
-> Result<(), Box<dyn Error>> {
    let temporary = TempDir::new()?;
    let retained =
        std::env::var_os("EEW_REGIONAL_RESPONSE_REFUSAL_TEST_DIRECTORY").map(PathBuf::from);
    if let Some(directory) = &retained {
        fs::create_dir(directory)?;
        eprintln!(
            "Retaining authored response-refusal evidence at {}",
            directory.display()
        );
    }
    let root = retained.as_deref().unwrap_or(temporary.path());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let (descriptor, successor_xml) = configure(root, listener.local_addr()?.port())?;
    let context = ConfigValidationContext::new(None, root.join("unused-platform"));
    let (stop, shutdown) = watch::channel(false);
    let clock = Arc::new(ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(SWITCH_UTC + 2_000_000_000)?),
        MonotonicTimestamp::from_nanos(0),
    ));
    let packets = frames(&["REG01"], FIRST_UNSUPPORTED_SECOND + 1)?;
    let supported_count = usize::from(FIRST_UNSUPPORTED_SECOND) * CHANNELS.len();
    let run = root.join("runs/a");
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
        let prior_site = wait_site(
            &policy,
            0,
            "numeric site score for the supported head",
            |cut| {
                cut.parent
                    .as_ref()
                    .is_some_and(|grid| grid_for_motion(grid, &earlier, "pga"))
            },
        )
        .await?;
        assert!(prior_site.assessment["score"]["value"].is_number());
        let prior_view: DecisionView =
            serde_json::from_value(prior_site.row["decision_view"].clone())?;
        let prior_owner = prior_view.recorded_owner()?.ok_or("supported site owner")?;
        let mut records = prior_owner.records();
        let active = records.next().ok_or("acknowledged active site decision")?;
        assert!(records.next().is_none() && !active.state.is_terminal());
        assert_eq!(
            prior_site.row["evaluation_sha256"],
            active.basis.evaluation_sha256.to_hex()
        );

        clock.advance(DurationNanos::from_nanos(1_000_000))?;
        let next_cut = clock.now()?;
        assert!(next_cut.monotonic < active.expires_at_monotonic);
        assert!(
            next_cut.monotonic.nanos()
                < prior_site.assessment["valid_until_monotonic"]
                    .as_u64()
                    .ok_or("initial site lease")?
        );
        // The forward Z receipt alone moves the selected epoch. Fence the
        // remaining components on the real downstream withdrawal.
        stream.write_all(&packets[supported_count]).await?;
        progress
            .wait(&journal, supported_count + 1)
            .await
            .map_err(|error| error.to_string())?;
        let withdrawal = wait_site(&policy, prior_site.ordinal, "site withdrawal", |cut| {
            cut.parent_sha256.is_none()
        })
        .await?;
        assert_eq!(withdrawal.ordinal, prior_site.ordinal + 1);
        assert_eq!(withdrawal.row["trigger"], "grid");
        assert_eq!(withdrawal.row["grid_admission_clock"], json!(next_cut));
        assert_eq!(
            withdrawal.row["acknowledgement_observed_clock"],
            json!(next_cut)
        );
        let revisions: Vec<DecisionLifecycleRecord> =
            serde_json::from_value(withdrawal.row["decision_revisions"].clone())?;
        assert_eq!(revisions.len(), 1);
        let cancellation = &revisions[0];
        assert_eq!(cancellation.action, DecisionAction::Cancel);
        assert!(cancellation.state.is_terminal());
        assert_eq!(
            cancellation.identity.decision_id,
            active.identity.decision_id
        );
        assert_eq!(
            cancellation.supersedes_revision,
            Some(active.identity.revision)
        );
        assert_eq!(cancellation.identity.revision, active.identity.revision + 1);
        assert_eq!(cancellation.generated_at_monotonic, next_cut.monotonic);
        assert_eq!(
            withdrawal.row["evaluation_sha256"],
            cancellation.basis.evaluation_sha256.to_hex()
        );
        for (index, packet) in packets.iter().enumerate().skip(supported_count + 1) {
            stream.write_all(packet).await?;
            progress
                .wait(&journal, index + 1)
                .await
                .map_err(|error| error.to_string())?;
        }
        let refused =
            wait_product(&journal, "current refused station head", refused_motion).await?;
        let site = wait_site(
            &policy,
            withdrawal.ordinal,
            "site cut for refused source",
            |cut| {
                cut.parent
                    .as_ref()
                    .is_some_and(|grid| grid_for_motion(grid, &refused, "pga"))
            },
        )
        .await?;
        assert!(site.assessment["score"]["value"].is_null());
        assert!(site.assessment["score"]["unavailable"].is_string());
        assert!(site.assessment["valid_until_monotonic"].is_null());
        assert_eq!(site.assessment["warning_capability"], false);
        let prior_grid = prior_site.parent.ok_or("original supported PGA payload")?;
        Ok::<_, Box<dyn Error>>((earlier, refused, prior_grid, withdrawal.ordinal))
    };
    let (result, outcome) = tokio::time::timeout(Duration::from_secs(22), async {
        // Preserve the sealed journals and producer outcomes when a wait
        // fails. A short-circuit would drop the authority before finalization.
        tokio::join!(serve, async {
            let outcome = feed.await;
            stop.send_replace(true);
            outcome
        })
    })
    .await?;
    let result = result?;
    let (earlier, refused, prior_grid, withdrawal_cut) = outcome.map_err(|error| {
        format!(
            "{error}; authority failure: {}; direct motion: {}; observed policy: {}",
            result["authority_failure"],
            result["verified_direct_motion"],
            result["verified_observed_policy"]
        )
    })?;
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

    let captured = FilesystemCaptureStorage::open_existing(run.join("raw"))?;
    let mut verified = verify_capture_directory(&captured)?;
    verified.sort_by_key(|capture| capture.record().metadata().identity().sequence().get());
    for (capture, packet) in verified.iter().zip(&packets) {
        assert_eq!(capture.record().payload(), packet);
    }
    assert_eq!(verified.len(), packets.len());
    let rows = journal_rows(&journal, &result, None)?;
    let (retired_at, terminal) = rows
        .iter()
        .enumerate()
        .find_map(|(index, row)| {
            products(row)
                .find(|product| {
                    product["product_id"] == earlier["product_id"]
                        && product["lifecycle"] == "expired"
                })
                .map(|terminal| (index, terminal))
        })
        .ok_or("missing terminal for the supported station head")?;
    assert_eq!(
        rows[retired_at]["capture"],
        json!(verified[supported_count].receipt())
    );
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

    let (refused_at, current) = rows
        .iter()
        .enumerate()
        .find(|(_, row)| products(row).any(|product| *product == refused))
        .ok_or("unavailable revision's own station delivery")?;
    assert!(retired_at < refused_at);
    assert_eq!(
        current["capture"],
        json!(verified.last().ok_or("final receipt")?.receipt())
    );
    assert_eq!(current["record_type"], "station_delivery");
    let grid_summary = &result["verified_direct_motion"];
    assert!(grid_summary["failure"].is_null(), "{grid_summary:#}");
    assert_eq!(grid_summary["refused_batches"], 0);
    assert_eq!(grid_summary["unprocessed_accepted_batches"], 0);
    let grid_rows = journal_rows(
        &grid_journal,
        &grid_summary["journal"],
        Some(8 * 1024 * 1024),
    )?;
    check_ordered_grid_rows(&grid_rows, &prior_grid, &refused)?;
    check_ordered_site_cuts(
        &policy,
        &result["verified_observed_policy"],
        withdrawal_cut,
        payload_sha256(&prior_grid)?,
    )?;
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
