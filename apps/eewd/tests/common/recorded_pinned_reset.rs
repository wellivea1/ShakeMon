//! Authored exact original receipt order through the stopped-capture reader.
use super::*;
use eew_core::{SeedLinkCaptureEvent, WaveformObservation};
use eew_ingest::{SeedLinkProtocol, SequenceDisposition};

fn segment_index(
    root: &Path,
    name: &str,
    mut segments: Vec<Value>,
    finish: &Value,
) -> Result<PathBuf, Box<dyn Error>> {
    let path = root.join(format!("{name}.jsonl"));
    let count = u64::try_from(segments.len())?;
    segments.push(json!({"record_type":"finish","processing_clock":finish}));
    index(&path, &segments, count, 8 * 1024 * 1024)?;
    let original = fs::read_to_string(&path)?;
    let (header, tail) = original.split_once('\n').ok_or("index header")?;
    let mut header: Value = serde_json::from_str(header)?;
    header["native_station_motion"] = json!({"authority":"authored.pinned.reset"});
    header["native_station_assembly"] = json!({
        "release":"complete_triplet_or_deadline",
        "maximum_wait_nanos":5_000_000_000_u64,
        "triplets":[["FDSN:XF_REG01_00_H_H_Z","FDSN:XF_REG01_00_H_H_N","FDSN:XF_REG01_00_H_H_E"]],
    });
    header["native_station_diagnostics"] = json!(true);
    fs::write(&path, format!("{header}\n{tail}"))?;
    Ok(path)
}

fn segment_rows(path: &Path, ordinal: u64) -> Result<Vec<Value>, Box<dyn Error>> {
    Ok(
        fs::read_to_string(path.join(format!("segment-{ordinal:08}.jsonl")))?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()?,
    )
}

#[test]
fn recorded_reset_recovers_only_from_the_pinned_capture_order() -> Result<(), Box<dyn Error>> {
    check_recorded_reset(false)
}

#[test]
fn a_verified_new_transport_session_ends_the_previous_reset_fence() -> Result<(), Box<dyn Error>> {
    check_recorded_reset(true)
}

fn check_recorded_reset(continue_with_new_session: bool) -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let storage = Arc::new(FilesystemCaptureStorage::new(root.join("raw"))?);
    let station = STATIONS[0];
    let original = metadata("2000", "Authored pinned transport reset");
    let xml = root.join("original.xml");
    fs::write(&xml, &original)?;
    let (prefix, north) = original
        .split_once(r#"<Channel code="HHN""#)
        .ok_or("required north")?;
    let (_, tail) = north.split_once("</Channel>").ok_or("north end")?;
    let missing = format!("{prefix}{tail}");
    let missing_xml = root.join("missing-north.xml");
    fs::write(&missing_xml, &missing)?;
    let mut connection = connection_json("a", storage.root());
    connection["subscriptions"]
        .as_array_mut()
        .ok_or("subscriptions")?
        .truncate(1);
    let stations = json!([{"network":"XF","station":station,"selected_connection":"a"}]);

    let begin = clock(0)?;
    let finish = json!(clock(25_000_000_100)?);
    let region = br#"{"authored_fixture":"pinned original transport reset"}"#;
    let region_sha256 = format!("{:x}", Sha256::digest(region));
    fs::write(root.join("regional-config.json"), region)?;
    let profile = b"# authored capture fixture";
    fs::write(root.join("station-profile-0.toml"), profile)?;
    let provider = "provider-a";
    let endpoint = "seedlink4+plaintext://a.invalid:18000";
    let session = "authored-original-reset";
    let wire_station = format!("XF_{station}");
    let start = json!({
        "connection":"a","provider_id":provider,"endpoint_id":endpoint,"execution_mode":"development_regional_provider",
        "started_at":begin,"warning_capability":false,"descriptor_sha256":region_sha256,
        "subscriptions":[{"station":wire_station,"selectors":connection["subscriptions"][0]["selectors"]}],
        "original_profile_sha256":[format!("{:x}", Sha256::digest(profile))],
    });
    let start_bytes = serde_json::to_vec(&start)?;
    fs::write(root.join("start.json"), &start_bytes)?;

    let mut journal = json_line(&json!({
        "record_type":"header","warning_capability":false,"started_at":begin,"descriptor_sha256":region_sha256,
    }))?;
    let mut deliveries = Vec::new();
    let mut previous = None;
    let mut deliver = |second,
                       channel,
                       sequence,
                       metadata_index,
                       arrival|
     -> Result<(), Box<dyn Error>> {
        let raw = capture_at(
            &storage,
            "a",
            station,
            sequence,
            frame_at(station, channel, second, sequence, 0)?,
            session,
            arrival,
        )?;
        let captured = SeedLinkCaptureEvent::Captured {
            provider_id: provider.to_owned(),
            endpoint_id: endpoint.to_owned(),
            session_id: session.to_owned(),
            configured_subscription: raw
                .record()
                .metadata()
                .identity()
                .source()
                .original()
                .to_owned(),
            wire_station_id: Some(wire_station.clone()),
            wire_sequence: sequence,
            sequence: previous.map_or(SequenceDisposition::First { current: sequence }, |last| {
                SequenceDisposition::following(SeedLinkProtocol::V4, last, sequence)
            }),
            capture: Box::new(raw.receipt().clone()),
            waveform: WaveformObservation::Unavailable {
                stream: None,
                reason: "authored transport evidence".to_owned(),
            },
        };
        previous = Some(sequence);
        journal.extend(json_line(
            &json!({"record_type":"capture_event","connection":"a","capture_event":captured}),
        )?);
        deliveries.push(json!({
            "connection":"a","manifest_file":raw.receipt().manifest_file,"manifest_sha256":raw.receipt().manifest_sha256,
            "metadata_index":metadata_index,"processing_clock":clock(arrival)?,
        }));
        Ok(())
    };
    for second in 0..23_u32 {
        for (component, channel) in CHANNELS.into_iter().enumerate() {
            let offset = u64::try_from(component)?;
            // 4..72 leaves the later originals 0..3 unused in this session.
            deliver(
                second,
                channel,
                u64::from(second) * 3 + offset + 4,
                0,
                (u64::from(second) + 1) * 1_000_000_000 + offset + 1,
            )?;
        }
    }
    deliver(23, "HHN", 0, 1, 23_000_000_075)?;
    for (component, channel) in CHANNELS.into_iter().enumerate() {
        let sequence = u64::try_from(component)? + 1;
        deliver(24, channel, sequence, 0, 25_000_000_000 + sequence)?;
    }
    let count = deliveries.len();
    let connection_result = json!({
        "connection":"a","failure":null,"unresolved_complete_frames":0,"original_profiles":1,
        "read_back_verified_records":count,"observations":{"captured_frames":count,"connection_attempts":1,"transport_failures":0},
        "acquisition":{"captured_frames":count,"warning_capability":false,"reconnects_scheduled":0},
    });
    let closed = serde_json::to_vec(&connection_result)?;
    fs::write(root.join("connection-result.json"), &closed)?;
    journal.extend(json_line(&json!({
        "record_type":"finalization","warning_capability":false,"completed_at":finish,"authority_failure":null,"stations":stations,
    }))?);
    fs::write(root.join("regional.jsonl"), &journal)?;
    let result_path = root.join("result.json");
    let result_bytes = serde_json::to_vec(&json!({
        "status":"stopped","execution_mode":"development_regional_provider","warning_capability":false,"authority_failure":null,
        "started_at":begin,"completed_at":finish,"descriptor_sha256":region_sha256,"connections":[connection_result],"stations":stations,
        "journal":{"failure":null,"bytes_written":journal.len(),"lines_written":count+2,"sha256":format!("{:x}",Sha256::digest(&journal))},
    }))?;
    fs::write(&result_path, &result_bytes)?;

    let metadata = |path: PathBuf, bytes: &str| -> Result<Value, Box<dyn Error>> {
        Ok(json!({
            "path":path,"sha256":format!("{:x}",Sha256::digest(bytes.as_bytes())),
            "provider_id":"metadata","endpoint_id":"metadata-endpoint","session_id":"metadata-session","retrieved_at":begin.utc,
            "source_url":"https://metadata.invalid/station.xml","parser_identity":snapshot(bytes)?.provenance().parser_identity(),
        }))
    };
    let descriptor = json!({
        "schema_version":RECORDED_REGIONAL_SCHEMA,"connections":[connection],"stations":stations,
        "metadata":[metadata(xml,&original)?,metadata(missing_xml,&missing)?],
        "deliveries":deliveries,"finish_clock":finish,
    });
    let mut segment = pin(&root.join("descriptor.json"), &descriptor)?;
    segment["closed_capture_epochs"] = json!({"a":{
        "start_sha256":format!("{:x}",Sha256::digest(start_bytes)),
        "result_sha256":format!("{:x}",Sha256::digest(closed)),
    }});
    let unproved = segment.clone();
    segment["observed_loss_journal"] = json!({
        "result":result_path,"sha256":format!("{:x}",Sha256::digest(&result_bytes)),
    });
    if continue_with_new_session {
        return check_successor(root, segment, &descriptor, start, connection_result);
    }
    let without = segment_index(root, "without-order", vec![unproved], &finish)?;
    let prior = run_series(&without, &root.join("without-original-order"), producer()?)?;
    assert_eq!(prior["refused"], 1);
    assert_eq!(prior["transport_overlaps_withheld"], 3);
    assert_eq!(prior["cursors"][0]["durable_resume_sequence"], 72);

    let mut replayed = descriptor.clone();
    replayed["deliveries"][70] = descriptor["deliveries"][68].clone();
    replayed["deliveries"][70]["processing_clock"] =
        descriptor["deliveries"][70]["processing_clock"].clone();
    let replayed_segment = pin(&root.join("reoffered-old.json"), &replayed)?;
    let mut replayed = segment.clone();
    replayed["path"] = replayed_segment["path"].clone();
    replayed["sha256"] = replayed_segment["sha256"].clone();
    let rejected = segment_index(root, "old-manifest-reoffer", vec![replayed], &finish)?;
    assert!(
        run_series(&rejected, &root.join("reoffered"), producer()?).is_err_and(|error| error
            .to_string()
            .contains("closed capture epoch receipt or transport identity differs"))
    );

    let pinned = segment_index(root, "proved-order", vec![segment], &finish)?;
    let output = root.join("with-original-order");
    let result = run_series(&pinned, &output, producer()?)?;
    assert_eq!(result["refused"], 1);
    assert_eq!(result["transport_overlaps_withheld"], 0);
    assert_eq!(result["cursors"][0]["durable_resume_sequence"], 3);
    let rows = segment_rows(&output, 0)?;
    assert!(
        !rows
            .iter()
            .any(|row| row["record_type"] == "connection_loss")
    );
    let refused = rows
        .iter()
        .find(|row| row["record_type"] == "delivery_refused")
        .ok_or("zero receipt refusal")?;
    assert_eq!(refused["index"], 69);
    assert_eq!(refused["scope"], "declared_station_epoch_refused");
    assert_eq!(
        refused["capture"]["manifest_sha256"],
        descriptor["deliveries"][69]["manifest_sha256"]
    );
    for sequence in 1..=3_usize {
        let index = 69 + sequence;
        let delivery = rows
            .iter()
            .find(|row| row["record_type"] == "delivery" && row["index"] == index)
            .ok_or("covered successor original")?;
        assert_eq!(
            delivery["capture"]["manifest_sha256"],
            descriptor["deliveries"][index]["manifest_sha256"]
        );
        assert_eq!(
            delivery["processing_clock"],
            descriptor["deliveries"][index]["processing_clock"]
        );
        assert_eq!(delivery["normalization"]["transport_sequence"], sequence);
        assert_eq!(delivery["normalization"]["session_id"], session);
        assert_eq!(
            delivery["sequence"],
            json!({"kind":"contiguous","previous":sequence-1,"current":sequence})
        );
        assert_eq!(delivery["transport_overlap_withheld"], false);
        assert_eq!(delivery["disposition"], "processed");
    }
    assert!(
        rows.iter()
            .any(|row| row["record_type"] == "station_frame_observed"
                && row["after_delivery_count"] == count
                && row["observation"]["components"]["emission_reason"]
                    == "complete_triplet_coverage")
    );
    Ok(())
}

fn check_successor(
    root: &Path,
    first: Value,
    descriptor: &Value,
    mut start: Value,
    mut closed: Value,
) -> Result<(), Box<dyn Error>> {
    let successor = root.join("successor-capture");
    fs::create_dir(&successor)?;
    let storage = Arc::new(FilesystemCaptureStorage::new(successor.join("raw"))?);
    let station = STATIONS[0];
    let session = "authored-verified-new-session";
    let mut deliveries = Vec::new();
    for (index, channel) in CHANNELS.into_iter().enumerate() {
        let sequence = u64::try_from(index)? + 4;
        let arrival = 26_000_000_000 + sequence;
        let capture = capture_at(
            &storage,
            "a",
            station,
            sequence,
            frame_at(station, channel, 25, sequence, 0)?,
            session,
            arrival,
        )?;
        deliveries.push(json!({
            "connection":"a","manifest_file":capture.receipt().manifest_file,
            "manifest_sha256":capture.receipt().manifest_sha256,
            "metadata_index":0,"processing_clock":clock(arrival)?,
        }));
    }
    for path in ["regional-config.json", "station-profile-0.toml"] {
        fs::copy(root.join(path), successor.join(path))?;
    }
    start["started_at"] = json!(clock(25_000_000_101)?);
    closed["read_back_verified_records"] = json!(3);
    closed["observations"]["captured_frames"] = json!(3);
    closed["acquisition"]["captured_frames"] = json!(3);
    let start = serde_json::to_vec(&start)?;
    let closed = serde_json::to_vec(&closed)?;
    fs::write(successor.join("start.json"), &start)?;
    fs::write(successor.join("connection-result.json"), &closed)?;

    let finish = json!(clock(26_000_000_100)?);
    let mut next = descriptor.clone();
    next["connections"][0]["capture_directory"] = json!(storage.root());
    next["deliveries"] = json!(deliveries);
    next["finish_clock"] = finish.clone();
    let mut second = pin(&successor.join("descriptor.json"), &next)?;
    second["closed_capture_epochs"] = json!({"a":{
        "start_sha256":format!("{:x}",Sha256::digest(start)),
        "result_sha256":format!("{:x}",Sha256::digest(closed)),
    }});
    // The existing closed epoch admits the new transport without requiring a
    // detailed regional journal for a later authored-clock segment.
    let path = segment_index(root, "verified-successor", vec![first, second], &finish)?;
    let output = root.join("verified-successor-output");
    let result = run_series(&path, &output, producer()?)?;
    assert_eq!(result["segments"], 2);
    assert_eq!(result["deliveries"], 76);
    assert_eq!(result["refused"], 1);
    assert_eq!(result["transport_overlaps_withheld"], 0);
    assert_eq!(result["cursors"][0]["durable_resume_sequence"], 6);

    let rows = segment_rows(&output, 1)?;
    let boundary = rows
        .iter()
        .position(|row| row["record_type"] == "connection_loss")
        .ok_or("verified old-session loss")?;
    assert_eq!(
        rows[boundary]["cause"],
        "original_transport_session_changed"
    );
    assert_eq!(
        rows[boundary]["affected_stations"],
        json!([{"network":"XF","station":station}])
    );
    let accepted: Vec<_> = rows[boundary + 1..]
        .iter()
        .filter(|row| row["record_type"] == "delivery")
        .collect();
    assert_eq!(accepted.len(), 3);
    for (index, (row, original)) in accepted.into_iter().zip(&deliveries).enumerate() {
        let sequence = index + 4;
        assert_eq!(
            row["capture"]["manifest_sha256"],
            original["manifest_sha256"]
        );
        assert_eq!(row["processing_clock"], original["processing_clock"]);
        assert_eq!(row["normalization"]["session_id"], session);
        assert_eq!(
            row["sequence"],
            json!({"kind":"contiguous","previous":sequence-1,"current":sequence})
        );
        assert_eq!(row["disposition"], "processed");
    }
    Ok(())
}
