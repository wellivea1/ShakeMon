//! Authored recorded replay of station-local refusal on one pooled connection.
use super::*;
use eew_backend::site::policy::{PREVIEW_SCHEMA, PolicyPreview};

const REFUSAL_NANOS: u64 = 24_000_000_075;

fn products(row: &Value) -> impl Iterator<Item = &Value> {
    row["products"].as_array().into_iter().flatten()
}

fn pga_grid(row: &Value) -> Option<&Value> {
    if row["record_type"] != "native_direct_motion_update" {
        return None;
    }
    products(row).find(|p| p["lifecycle"] == "active" && p["payload"]["measure"] == "pga")
}

fn policy(row: &Value) -> Option<&Value> {
    products(row)
        .find(|product| product["payload_schema_version"] == PREVIEW_SCHEMA)
        .map(|product| &product["payload"])
}

fn run_case(
    root: &Path,
    name: &str,
    descriptor: &Value,
    selections: &Value,
) -> Result<(PathBuf, Value), Box<dyn Error>> {
    let segment = pin(&root.join(format!("{name}-segment.json")), descriptor)?;
    let path = root.join(format!("{name}-index.jsonl"));
    index(
        &path,
        &[
            segment,
            json!({"record_type":"finish","processing_clock":descriptor["finish_clock"]}),
        ],
        1,
        64 * 1024 * 1024,
    )?;
    let original = fs::read_to_string(&path)?;
    let (header, tail) = original.split_once('\n').ok_or("index header")?;
    let mut header: Value = serde_json::from_str(header)?;
    for (key, value) in selections.as_object().ok_or("selected replay tracks")? {
        header[key] = value.clone();
    }
    fs::write(&path, format!("{header}\n{tail}"))?;
    let output = root.join(name);
    let result = run_series(&path, &output, producer()?)?;
    Ok((output, result))
}

#[test]
fn explicit_reset_refusal_preserves_the_healthy_station_on_the_same_connection()
-> Result<(), Box<dyn Error>> {
    let temporary = TempDir::new()?;
    let root = temporary.path();
    let mut descriptor = fixture(root, 24)?;
    let storage = Arc::new(FilesystemCaptureStorage::open_existing(root.join("raw"))?);
    let affected = STATIONS[0];
    let peer = STATIONS[1];
    descriptor["connections"][0]["subscriptions"]
        .as_array_mut()
        .ok_or("pooled subscriptions")?
        .push(connection_json("a", storage.root())["subscriptions"][1].clone());
    descriptor["stations"]
        .as_array_mut()
        .ok_or("pooled station assignments")?
        .push(json!({"network":"XF","station":peer,"selected_connection":"a"}));

    let xml_path = descriptor["metadata"][0]["path"]
        .as_str()
        .ok_or("original metadata path")?;
    let original = fs::read_to_string(xml_path)?;
    let (prefix, north) = original
        .split_once(r#"<Channel code="HHN""#)
        .ok_or("selected north channel")?;
    let (_, tail) = north.split_once("</Channel>").ok_or("north channel end")?;
    let missing = format!("{prefix}{tail}");
    let missing_path = root.join("without-first-north.xml");
    fs::write(&missing_path, &missing)?;
    let mut unavailable_epoch = descriptor["metadata"][0].clone();
    unavailable_epoch["path"] = json!(missing_path);
    unavailable_epoch["sha256"] = json!(format!("{:x}", Sha256::digest(missing.as_bytes())));
    descriptor["metadata"]
        .as_array_mut()
        .ok_or("metadata list")?
        .push(unavailable_epoch);

    let deliveries = descriptor["deliveries"]
        .as_array_mut()
        .ok_or("pooled deliveries")?;
    deliveries.extend(station_deliveries(&storage, "a", peer, 0..25, 0)?);
    deliveries.sort_by_key(|row| row["processing_clock"]["monotonic"].as_u64());
    for (index, pair) in deliveries.chunks_mut(2 * CHANNELS.len()).enumerate() {
        let end = u64::try_from(index + 1)? * 1_000_000_000;
        for row in pair {
            row["processing_clock"] = json!(clock(end + 10)?);
        }
    }
    // The later peer triplet uses the same connection and original epochs.
    let refusal_index = deliveries.len() - CHANNELS.len();
    let refusal = capture(
        &storage,
        "a",
        affected,
        0,
        frame_at(affected, "HHN", 24, 0, 0)?,
        "authored-recorded-series",
    )?;
    let cut = json!(clock(REFUSAL_NANOS)?);
    deliveries.insert(
        refusal_index,
        json!({
            "connection":"a", "manifest_file":refusal.receipt().manifest_file,
            "manifest_sha256":refusal.receipt().manifest_sha256, "metadata_index":1,
            "processing_clock":cut,
        }),
    );
    descriptor["finish_clock"] = json!(clock(25_000_000_100)?);

    let (direct, direct_sha256) = recorded_direct_configuration(root)?;
    let source = root.join("pooled-source.json");
    let bytes = serde_json::to_vec(&source_config())?;
    fs::write(&source, &bytes)?;
    let triplets = [affected, peer].map(|station| {
        CHANNELS.map(|component| format!("FDSN:XF_{station}_00_H_H_{}", &component[2..]))
    });
    let selections = json!({
        "native_station_motion":{"authority":"authored.pooled.motion"},
        "native_station_assembly":{
            "release":"complete_triplet_or_deadline","maximum_wait_nanos":5_000_000_000_u64,
            "triplets":triplets,
        },
        "native_direct_motion":{
            "path":direct,"sha256":direct_sha256,"authority":"authored.pooled.direct",
            "maximum_cell_comparisons":100_000,
        },
        "native_observed_policy":recorded_policy_selection(root,"pooled-policy",3_000_000_000)?,
        "native_source":{
            "path":source,"sha256":format!("{:x}", Sha256::digest(&bytes)),
            "authority":"authored.pooled.source",
        },
        "native_source_work_budget":"regional_observation_window",
    });
    // Finish once before any peer reoffer to catch a global receiver reset.
    // The continued arm also catches removal of the peer alone, since its
    // next triplet would reregister alongside the mistakenly retained epochs.
    let mut cut_only = descriptor.clone();
    cut_only["deliveries"]
        .as_array_mut()
        .ok_or("deliveries through refusal")?
        .truncate(refusal_index + 1);
    cut_only["finish_clock"] = json!(clock(REFUSAL_NANOS + 1)?);
    let (_, stopped) = run_case(root, "at-refusal", &cut_only, &selections)?;
    assert_eq!(stopped["deliveries"], 145);
    assert_eq!(stopped["refused"], 1);
    assert_eq!(stopped["native_source"]["registered_epochs"], 3);

    let (output, result) = run_case(root, "peer-continued", &descriptor, &selections)?;
    assert_eq!(result["deliveries"], 148);
    assert_eq!(result["refused"], 1);
    assert_eq!(result["transport_overlaps_withheld"], 0);
    let cursors = result["cursors"].as_array().ok_or("pooled cursors")?;
    for (station, sequence) in [(affected, 72), (peer, 75)] {
        let cursor = cursors
            .iter()
            .find(|cursor| cursor["connection"] == "a" && cursor["station"] == station)
            .ok_or("station cursor on the pooled connection")?;
        assert_eq!(cursor["durable_resume_sequence"], sequence);
    }
    assert_eq!(result["native_source"]["registered_epochs"], 3);
    assert_eq!(result["native_source"]["active_hypotheses"], 0);
    let retained: Vec<Value> = fs::read_to_string(output.join("segment-00000000.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let (at, row) = retained
        .iter()
        .enumerate()
        .find(|(_, row)| row["record_type"] == "delivery_refused")
        .ok_or("verified required-epoch refusal")?;
    assert_eq!(row["capture"], json!(refusal.receipt()));
    assert_eq!(row["processing_clock"], cut);
    assert_eq!(row["scope"], "declared_station_epoch_refused");
    let terminals = row["terminal_motion_products"]
        .as_array()
        .ok_or("station withdrawals")?;
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["lifecycle"], "expired");
    assert_eq!(
        terminals[0]["payload"]["station_id"],
        format!("XF.{affected}.00")
    );
    let before = &retained[..at];
    let after = &retained[at + 1..];
    let original_grid = before
        .iter()
        .rev()
        .find_map(pga_grid)
        .ok_or("original pooled PGA grid")?;
    let current_grid = after
        .iter()
        .take_while(|row| row["processing_clock"] == cut)
        .find_map(pga_grid)
        .ok_or("same-cut peer-only PGA grid")?;
    let original_inputs = original_grid["payload"]["inputs"]
        .as_array()
        .ok_or("pooled grid inputs")?;
    assert_eq!(original_inputs.len(), 2);
    let retired_input = original_inputs
        .iter()
        .find(|input| input["motion"]["observation_id"] == terminals[0]["product_id"])
        .ok_or("affected prior grid input")?;
    assert_eq!(
        terminals[0]["revision"].as_u64(),
        retired_input["revision"]
            .as_u64()
            .map(|revision| revision + 1)
    );
    assert_eq!(
        retired_input["payload_sha256"],
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&terminals[0]["payload"])?)
        )
    );
    let peer_id = format!("XF.{peer}");
    let peer_input = original_inputs
        .iter()
        .find(|i| i["site_id"] == peer_id)
        .ok_or("original peer input")?;
    assert_eq!(current_grid["payload"]["inputs"], json!([peer_input]));
    assert_eq!(current_grid["product_id"], original_grid["product_id"]);
    assert_eq!(
        current_grid["revision"].as_u64(),
        original_grid["revision"]
            .as_u64()
            .map(|revision| revision + 1)
    );
    let original = before
        .iter()
        .rev()
        .find_map(policy)
        .ok_or("original policy preview")?;
    let current = after
        .iter()
        .take_while(|row| row["processing_clock"] == cut)
        .find_map(policy)
        .ok_or("same-cut peer policy preview")?;
    let original: PolicyPreview = serde_json::from_value(original.clone())?;
    let current: PolicyPreview = serde_json::from_value(current.clone())?;
    let original_owner = original
        .recorded_owner()?
        .ok_or("previous decision owner")?;
    let active = original_owner
        .records()
        .find(|record| !record.state.is_terminal())
        .ok_or("previous active decision")?;
    assert!(clock(REFUSAL_NANOS)?.monotonic < active.expires_at_monotonic);
    let current_owner = current.recorded_owner()?.ok_or("current decision owner")?;
    let kept = current_owner
        .record(active.identity.decision_id)
        .ok_or("same site decision")?;
    assert!(!kept.state.is_terminal());
    assert_eq!(kept.action, eew_core::DecisionAction::Update);
    assert_eq!(kept.supersedes_revision, Some(active.identity.revision));
    assert!(!current.warning_capability && !current.protective_action_capability);
    let evaluation = current.rows.first().ok_or("peer-only evaluated site")?;
    assert_eq!(evaluation.decision, Some(kept.identity));
    assert_eq!(
        current_grid["product_id"],
        evaluation.evaluation.parent_product_id
    );
    assert_eq!(
        Some(evaluation.evaluation.parent_revision),
        current_grid["revision"].as_u64()
    );
    assert_eq!(
        evaluation.evaluation.parent_payload_sha256,
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&current_grid["payload"])?)
        )
    );
    assert!(evaluation.evaluation.score.value.is_some());

    let continuing = after
        .iter()
        .filter(|row| row["record_type"] == "delivery")
        .flat_map(products)
        .find(|product| product["product_id"] == peer_input["motion"]["observation_id"])
        .ok_or("continued peer station motion")?;
    assert_eq!(continuing["lifecycle"], "active");
    assert_eq!(
        continuing["revision"].as_u64(),
        peer_input["revision"].as_u64().map(|revision| revision + 1)
    );
    assert!(continuing["payload"]["pga"]["peaks"].is_object());
    Ok(())
}
