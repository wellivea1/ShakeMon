use std::{error::Error, fs, ops::Range, path::Path, sync::Arc};

use eewd::recorded_regional::{run_selected, run_series};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::regional_fixture::frame_at;
use super::{
    CHANNELS, FilesystemCaptureStorage, RECORDED_REGIONAL_SCHEMA, STATIONS, TempDir, capture,
    clock, connection_json, metadata, producer, snapshot,
};

fn fixture(root: &Path, seconds: u32) -> Result<Value, Box<dyn Error>> {
    let storage = Arc::new(FilesystemCaptureStorage::new(root.join("raw"))?);
    let xml = metadata("2000", "Authored segmented regional stream");
    let xml_path = root.join("original.xml");
    fs::write(&xml_path, &xml)?;
    let mut connection = connection_json("a", storage.root());
    connection["subscriptions"]
        .as_array_mut()
        .ok_or("subscriptions")?
        .truncate(1);
    let station = STATIONS[0];
    let deliveries = station_deliveries(&storage, "a", station, 0..seconds, 0)?;
    Ok(json!({
        "schema_version": RECORDED_REGIONAL_SCHEMA, "connections": [connection],
        "stations": [{"network":"XF","station":station,"selected_connection":"a"}],
        "metadata": [{
            "path": xml_path, "sha256": format!("{:x}", Sha256::digest(xml.as_bytes())),
            "provider_id": "metadata", "endpoint_id": "metadata-endpoint", "session_id": "metadata-session",
            "retrieved_at": clock(0)?.utc, "source_url": "https://metadata.invalid/station.xml",
            "parser_identity": snapshot(&xml)?.provenance().parser_identity(),
        }],
        "deliveries": deliveries, "finish_clock": clock((u64::from(seconds) + 10) * 1_000_000_000)?,
    }))
}

fn station_deliveries(
    storage: &Arc<FilesystemCaptureStorage>,
    connection: &str,
    station: &str,
    seconds: Range<u32>,
    sequence_offset: u64,
) -> Result<Vec<Value>, Box<dyn Error>> {
    let mut deliveries = Vec::new();
    for second in seconds {
        for (channel_index, channel) in CHANNELS.iter().enumerate() {
            let sequence =
                sequence_offset + u64::from(second) * 3 + u64::try_from(channel_index)? + 1;
            let input = capture(
                storage,
                connection,
                station,
                sequence,
                frame_at(station, channel, second, sequence, 0)?,
                "authored-recorded-series",
            )?;
            deliveries.push(json!({
                "connection": connection,
                "manifest_file": input.receipt().manifest_file,
                "manifest_sha256": input.receipt().manifest_sha256,
                "metadata_index": 0,
                "processing_clock": clock(u64::from(second) * 1_000_000_000 + 10)?,
            }));
        }
    }
    Ok(deliveries)
}

fn pin(path: &Path, descriptor: &Value) -> Result<Value, Box<dyn Error>> {
    let bytes = serde_json::to_vec(descriptor)?;
    fs::write(path, &bytes)?;
    Ok(
        json!({"record_type": "segment", "path": path, "sha256": format!("{:x}", Sha256::digest(bytes))}),
    )
}

fn index(path: &Path, controls: &[Value], segments: u64, bytes: u64) -> Result<(), Box<dyn Error>> {
    let header = json!({
        "record_type": "header", "schema_version": "eew.recorded-regional-series/1",
        "maximum_segments": segments, "maximum_output_bytes": bytes, "minimum_free_bytes": 0,
    });
    let mut content = String::new();
    for row in std::iter::once(&header).chain(controls) {
        content.push_str(&serde_json::to_string(row)?);
        content.push('\n');
    }
    fs::write(path, content)?;
    Ok(())
}

fn rows(path: &Path, types: &[&str]) -> Result<Vec<String>, Box<dyn Error>> {
    let mut result = Vec::new();
    for line in fs::read_to_string(path)?.lines() {
        let row: Value = serde_json::from_str(line)?;
        if row["record_type"]
            .as_str()
            .is_some_and(|kind| types.contains(&kind))
        {
            result.push(line.to_owned());
        }
    }
    Ok(result)
}

#[test]
fn declared_loss_keeps_healthy_state_and_withholds_old_samples_on_recovery()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let mut first = fixture(root, 3)?;
    let a = Arc::new(FilesystemCaptureStorage::open_existing(root.join("raw"))?);
    let b = Arc::new(FilesystemCaptureStorage::new(root.join("second-raw"))?);
    let mut second_connection = connection_json("b", b.root());
    second_connection["subscriptions"]
        .as_array_mut()
        .ok_or("subscriptions")?
        .truncate(2);
    second_connection["subscriptions"]
        .as_array_mut()
        .ok_or("subscriptions")?
        .remove(0);
    first["connections"]
        .as_array_mut()
        .ok_or("connections")?
        .push(second_connection);
    first["stations"]
        .as_array_mut()
        .ok_or("stations")?
        .push(json!({"network":"XF","station":STATIONS[1],"selected_connection":"b"}));
    let deliveries = first["deliveries"].as_array_mut().ok_or("deliveries")?;
    deliveries.extend(station_deliveries(&b, "b", STATIONS[1], 0..3, 0)?);
    deliveries.sort_by_key(|delivery| delivery["processing_clock"]["monotonic"].as_u64());

    let late = capture(
        &a,
        "a",
        STATIONS[0],
        10,
        frame_at(STATIONS[0], CHANNELS[0], 0, 10, 0)?,
        "authored-recorded-series",
    )?;
    let mut deliveries = vec![json!({
        "connection":"a", "manifest_file":late.receipt().manifest_file,
        "manifest_sha256":late.receipt().manifest_sha256, "metadata_index":0,
        "processing_clock":clock(3_000_000_010)?,
    })];
    deliveries.extend(station_deliveries(&a, "a", STATIONS[0], 3..5, 1)?);
    deliveries.extend(station_deliveries(&b, "b", STATIONS[1], 3..5, 0)?);
    deliveries.sort_by_key(|delivery| delivery["processing_clock"]["monotonic"].as_u64());
    let mut second = first.clone();
    second["deliveries"] = json!(deliveries);
    let first_control = pin(&root.join("first.json"), &first)?;
    let second_control = pin(&root.join("second.json"), &second)?;
    let finish = json!({"record_type":"finish","processing_clock":second["finish_clock"]});
    let healthy_index = root.join("healthy.jsonl");
    index(
        &healthy_index,
        &[
            first_control.clone(),
            second_control.clone(),
            finish.clone(),
        ],
        2,
        512_000,
    )?;
    let healthy_output = root.join("healthy");
    let healthy = run_series(&healthy_index, &healthy_output, producer()?)?;
    let mut loss_control = second_control.clone();
    loss_control["lost_connections"] = json!(["a"]);
    let loss_index = root.join("loss.jsonl");
    index(
        &loss_index,
        &[first_control.clone(), loss_control, finish.clone()],
        2,
        512_000,
    )?;
    let loss_output = root.join("loss");
    let recovered = run_series(&loss_index, &loss_output, producer()?)?;
    assert_eq!(
        recovered["stations"][0]["processing"]["continuity_resets"],
        1
    );
    assert_eq!(recovered["stations"][1], healthy["stations"][1]);
    assert_eq!(recovered["cursors"], healthy["cursors"]);
    assert_eq!(recovered["refused"], 0);

    let segment = "segment-00000001.jsonl";
    let selected_stream = |folder: &Path| -> Result<Vec<String>, Box<dyn Error>> {
        Ok(rows(&folder.join(segment), &["delivery"])?
            .into_iter()
            .filter(|line| line.contains(r#""connection":"b""#))
            .collect())
    };
    assert_eq!(
        selected_stream(&loss_output)?,
        selected_stream(&healthy_output)?
    );
    let loss = rows(&loss_output.join(segment), &["connection_loss"])?;
    assert_eq!(loss.len(), 1);
    let evidence: Value = serde_json::from_str(&loss[0])?;
    assert_eq!(evidence["sample_loss"], "unknown");
    assert_eq!(
        evidence["affected_stations"],
        json!([{"network":"XF","station":STATIONS[0]}])
    );
    let replay = rows(&loss_output.join(segment), &["delivery"])?;
    let old: Value = serde_json::from_str(&replay[0])?;
    assert_eq!(
        old["capture"]["manifest_sha256"],
        late.receipt().manifest_sha256
    );
    assert_eq!(
        old["input_observation"]["disposition"]["disposition"],
        "late"
    );

    for (number, (connections, expected)) in [
        (
            json!(["missing"]),
            "unknown recorded series loss connection",
        ),
        (
            json!(["a", "a"]),
            "duplicate recorded series loss connection",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut invalid = second_control.clone();
        invalid["lost_connections"] = connections;
        let path = root.join(format!("invalid-{number}.jsonl"));
        let output = root.join(format!("invalid-{number}"));
        index(
            &path,
            &[first_control.clone(), invalid, finish.clone()],
            2,
            512_000,
        )?;
        assert_eq!(
            run_series(&path, &output, producer()?)
                .expect_err("invalid loss controls")
                .to_string(),
            expected
        );
        assert!(!output.join(segment).exists());
        assert!(!output.join("finalization.jsonl").exists());
    }
    Ok(())
}

#[test]
fn split_recorded_segments_preserve_pending_dsp_and_exact_products() -> Result<(), Box<dyn Error>> {
    let fixture_root = TempDir::new()?;
    let root = fixture_root.path();
    let mut whole = fixture(root, 30)?;
    let replacement = metadata("2000", "Authored later-segment snapshot");
    let replacement_path = root.join("replacement.xml");
    fs::write(&replacement_path, &replacement)?;
    let mut new_pin = whole["metadata"][0].clone();
    new_pin["path"] = json!(replacement_path);
    new_pin["sha256"] = json!(format!("{:x}", Sha256::digest(replacement.as_bytes())));
    whole["metadata"]
        .as_array_mut()
        .ok_or("metadata")?
        .push(new_pin);
    let deliveries = whole["deliveries"].as_array_mut().ok_or("deliveries")?;
    let duplicate = deliveries[0].clone();
    deliveries.insert(1, duplicate);
    for delivery in &mut deliveries[55..] {
        delivery["metadata_index"] = json!(1);
    }
    let deliveries = whole["deliveries"].as_array().ok_or("deliveries")?;
    let descriptors = [&deliveries[..1], &deliveries[1..55], &deliveries[55..]];
    let next_raw = root.join("second-raw");
    fs::create_dir(&next_raw)?;
    for item in fs::read_dir(root.join("raw"))? {
        let item = item?;
        fs::copy(item.path(), next_raw.join(item.file_name()))?;
    }
    let controls = descriptors
        .into_iter()
        .enumerate()
        .map(|(number, records)| {
            let mut segment = whole.clone();
            segment["deliveries"] = json!(records);
            let metadata_index = usize::from(number == 2);
            segment["metadata"] = json!([whole["metadata"][metadata_index]]);
            for delivery in segment["deliveries"].as_array_mut().ok_or("deliveries")? {
                delivery["metadata_index"] = json!(0);
            }
            if number == 1 {
                segment["connections"][0]["capture_directory"] = json!(next_raw);
            }
            pin(&root.join(format!("input-{number}.json")), &segment)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let original = root.join("whole.json");
    pin(&original, &whole)?;
    let expected = root.join("single.jsonl");
    let one = run_selected(&original, &expected, producer()?, true)?;

    let path = root.join("index.jsonl");
    let mut controls = controls;
    controls.push(json!({"record_type": "finish", "processing_clock": whole["finish_clock"]}));
    index(&path, &controls, 3, 64 * 1024 * 1024)?;
    let output = root.join("series");
    let mut split = run_series(&path, &output, producer()?)?;
    assert_eq!(split["segments"], 3);
    assert_eq!(split["transport_overlaps_withheld"], 1);
    assert!(
        split["stations"][0]["processing"]["candidates"]
            .as_u64()
            .ok_or("candidates")?
            > 0
    );
    assert_eq!(
        split["index_sha256"],
        format!("{:x}", Sha256::digest(fs::read(&path)?))
    );
    let mut actual = Vec::new();
    let kinds = [
        "delivery",
        "delivery_refused",
        "metadata_group_retired",
        "station_finished",
    ];
    for part in 0..3 {
        let file = output.join(format!("segment-{part:08}.jsonl"));
        assert!(rows(&file, &["station_finished", "finalization"])?.is_empty());
        actual.extend(rows(&file, &kinds)?);
    }
    actual.extend(rows(&output.join("finalization.jsonl"), &kinds)?);
    assert!(
        actual
            .iter()
            .any(|row| row.contains(r#""record_type":"metadata_group_retired""#))
    );
    assert_eq!(actual, rows(&expected, &kinds)?);
    let fields = split.as_object_mut().ok_or("split summary fields")?;
    for name in ["segments", "index_sha256", "segment_output_bytes"] {
        fields.remove(name).ok_or("series summary field")?;
    }
    split["schema_version"] = one["schema_version"].clone();
    assert_eq!(split, one);
    Ok(())
}

#[test]
fn series_refuses_bad_storage_pins_clocks_and_terminal_inputs_without_completion()
-> Result<(), Box<dyn Error>> {
    let fixture_root = TempDir::new()?;
    let root = fixture_root.path();
    let mut whole = fixture(root, 1)?;
    whole["deliveries"]
        .as_array_mut()
        .ok_or("deliveries")?
        .truncate(1);
    let original = pin(&root.join("first.json"), &whole)?;
    let finish = json!({"record_type":"finish", "processing_clock": whole["finish_clock"]});
    let mut changed = whole.clone();
    changed["connections"][0]["provider_id"] = json!("changed-provider");
    let wrong_topology = pin(&root.join("other-provider.json"), &changed)?;
    let mut backwards = whole.clone();
    backwards["deliveries"][0]["processing_clock"] = json!(clock(9)?);
    let wrong_clock = pin(&root.join("backwards.json"), &backwards)?;
    let mut wrong_hash = original.clone();
    wrong_hash["sha256"] = json!("0".repeat(64));
    let backwards_finish = json!({"record_type":"finish", "processing_clock": clock(9)?});
    for (label, tail, max_segments, max_bytes, expected) in [
        ("unsealed", Vec::new(), 3, 64_000, "explicit finish"),
        (
            "hash",
            vec![wrong_hash, finish.clone()],
            3,
            64_000,
            "SHA-256 mismatch",
        ),
        (
            "topology",
            vec![wrong_topology, finish.clone()],
            3,
            64_000,
            "changed connection identity",
        ),
        (
            "clock",
            vec![wrong_clock, finish.clone()],
            3,
            64_000,
            "clock regressed",
        ),
        (
            "limit",
            vec![original.clone(), finish.clone()],
            1,
            64_000,
            "segment capacity",
        ),
        (
            "quota",
            vec![finish.clone()],
            3,
            5,
            "total output byte capacity",
        ),
        (
            "terminal-clock",
            vec![backwards_finish],
            3,
            64_000,
            "clock regressed",
        ),
        (
            "after-finish",
            vec![finish, original.clone()],
            3,
            64_000,
            "entries follow finish",
        ),
    ] {
        let mut controls = vec![original.clone()];
        controls.extend(tail);
        let input = root.join(format!("{label}.jsonl"));
        index(&input, &controls, max_segments, max_bytes)?;
        let output = root.join(label);
        let error =
            run_series(&input, &output, producer()?).expect_err("the series must fail closed");
        assert!(error.to_string().contains(expected), "{label}: {error:#}");
        assert!(!output.join("finalization.jsonl").exists(), "{label}");
        assert!(!output.join("segment-00000001.jsonl").exists(), "{label}");
        assert_eq!(
            output.join("segment-00000000.jsonl").exists(),
            label != "quota"
        );
    }
    Ok(())
}

#[test]
#[ignore = "explicit sustained local check over more than one descriptor's delivery ceiling"]
fn series_processes_more_than_4096_unique_records_without_resetting_the_station()
-> Result<(), Box<dyn Error>> {
    let fixture_root = TempDir::new()?;
    let root = fixture_root.path();
    let mut whole = fixture(root, 1_370)?;
    let deliveries = whole["deliveries"].take();
    let deliveries = deliveries.as_array().ok_or("deliveries")?;
    let mut controls = Vec::new();
    for (part, chunk) in deliveries.chunks(901).enumerate() {
        let mut selected = chunk.to_vec();
        if part == 1 {
            selected.insert(0, deliveries[900].clone());
        }
        whole["deliveries"] = json!(selected);
        controls.push(pin(&root.join(format!("sustained-{part}.json")), &whole)?);
    }
    controls.push(json!({"record_type": "finish", "processing_clock": whole["finish_clock"]}));
    let path = root.join("index.jsonl");
    index(&path, &controls, 5, 64 * 1024 * 1024)?;
    let summary = run_series(&path, &root.join("series"), producer()?)?;
    assert_eq!(summary["deliveries"], 4_111);
    assert_eq!(summary["transport_overlaps_withheld"], 1);
    let processing = &summary["stations"][0]["processing"];
    assert_eq!(processing["records_consumed"], 4_110);
    assert_eq!(processing["continuity_resets"], 0);
    assert!(
        processing["frames_available"]
            .as_u64()
            .ok_or("available frames")?
            > 1_300
    );
    assert!(processing["candidates"].as_u64().ok_or("candidates")? > 0);
    Ok(())
}
