//! Registered count stream at the actual recorded-series entry point.
use super::*;
use eew_capture::CaptureWriter;
use eew_domain::{
    EndpointId, EvidenceClass, ProviderId, RawRecordMetadata, RawTransportRecord, RecordIdentity,
    RecordSequence, SourceIdentity, TransportSessionId,
};

fn original(
    storage: &Arc<FilesystemCaptureStorage>,
    second: u8,
    seq: u64,
) -> Result<Value, Box<dyn Error>> {
    original_on(storage, "a", "HHZ", second, seq)
}

fn original_on(
    storage: &Arc<FilesystemCaptureStorage>,
    provider: &str,
    channel: &str,
    second: u8,
    seq: u64,
) -> Result<Value, Box<dyn Error>> {
    original_in_session(storage, provider, channel, second, seq, "authored-count")
}

fn original_in_session(
    storage: &Arc<FilesystemCaptureStorage>,
    provider: &str,
    channel: &str,
    second: u8,
    seq: u64,
    session: &str,
) -> Result<Value, Box<dyn Error>> {
    let wire = crate::regional_fixture::qualified_count_packet(channel, second, seq)?;
    let source = "SEEDLINK:CI_PASC:00_H_H_Z.2D";
    let identity = RecordIdentity::new(
        ProviderId::new(format!("provider-{provider}"))?,
        EndpointId::new(format!("seedlink4+plaintext://{provider}.invalid:18000"))?,
        TransportSessionId::new(session)?,
        SourceIdentity::new(source, source)?,
        RecordSequence::new(seq)?,
    );
    let raw = RawTransportRecord::new(
        RawRecordMetadata::new(
            identity,
            clock(1)?.utc,
            clock(1)?.monotonic,
            EvidenceClass::SyntheticFaultInjection,
        ),
        wire,
    )?;
    let capture = CaptureWriter::new(storage.clone()).capture(&raw)?;
    Ok(
        json!({"connection":provider,"manifest_file":capture.manifest_file,"manifest_sha256":capture.manifest_sha256,"metadata_index":0,
        "processing_clock":clock((seq+60)*1_000_000_000)?}),
    )
}

fn count_fixture(root: &Path) -> Result<(Value, Arc<FilesystemCaptureStorage>), Box<dyn Error>> {
    let mut descriptor = fixture(root, 1)?;
    let xml = metadata("2000", "Authored qualified count")
        .replace("Network code=\"XF\"", "Network code=\"CI\"")
        .replace("Station code=\"REG01\"", "Station code=\"PASC\"");
    let path = root.join("named.xml");
    fs::write(&path, &xml)?;
    descriptor["metadata"][0]["path"] = json!(path);
    descriptor["metadata"][0]["sha256"] = json!(format!("{:x}", Sha256::digest(xml.as_bytes())));
    descriptor["stations"] = json!([{"network":"CI","station":"PASC","selected_connection":"a"}]);
    descriptor["connections"][0]["subscriptions"] =
        json!([{"network":"CI","station":"PASC","selectors":["00_H_H_Z.2D"]}]);
    let storage = Arc::new(FilesystemCaptureStorage::new(root.join("counts-raw"))?);
    descriptor["connections"][0]["capture_directory"] = json!(storage.root());
    Ok((descriptor, storage))
}

#[test]
fn recorded_count_assembly_compares_coverage_and_deadline_at_the_same_wait()
-> Result<(), Box<dyn Error>> {
    let dir = TempDir::new()?;
    let root = dir.path();
    let (mut descriptor, storage) = count_fixture(root)?;
    descriptor["deliveries"] = json!([original(&storage, 0, 1)?, original(&storage, 1, 2)?]);
    descriptor["finish_clock"] = json!(clock(70_000_000_000)?);
    let cut = pin(&root.join("cut.json"), &descriptor)?;
    let index_path = root.join("index.jsonl");
    index(
        &index_path,
        &[
            cut,
            json!({"record_type":"finish","processing_clock":clock(70_000_000_000)?}),
        ],
        1,
        8 * 1024 * 1024,
    )?;
    let ordinary = fs::read_to_string(&index_path)?;
    let (header, tail) = ordinary.split_once('\n').ok_or("header")?;
    let mut header: Value = serde_json::from_str(header)?;
    let mut configurations = Vec::new();
    let mut controls = Vec::new();
    for release in ["deadline", "complete_channel_or_deadline"] {
        header["qualified_vertical_counts"] =
            json!({"release":release,"maximum_wait_nanos":5_000_000_000_u64});
        fs::write(&index_path, format!("{header}\n{tail}"))?;
        let output = root.join(release);
        let summary = run_series(&index_path, &output, producer()?)?;
        let decl = &summary["qualified_vertical_counts"]["declaration"];
        assert_eq!(decl["assembly"], header["qualified_vertical_counts"]);
        configurations.push(decl["eligible_assignments"][0]["configuration_sha256"].clone());
        controls.push(summary["stations"].clone());
        let mut frames = Vec::new();
        for name in ["segment-00000000.jsonl", "finalization.jsonl"] {
            for line in rows(&output.join(name), &["qualified_vertical_count_frame"])? {
                frames.push(serde_json::from_str::<Value>(&line)?);
            }
        }
        assert_eq!(frames.len(), 2, "{frames:?}");
        for frame in &frames {
            let window = &frame["window_release"];
            let first = window["first_observed_at"]
                .as_u64()
                .ok_or("observed time")?;
            assert_eq!(window["deadline"], json!(first + 5_000_000_000));
            if release == "complete_channel_or_deadline" {
                assert_eq!(window["emission_reason"], "complete_channel_coverage");
                assert_eq!(frame["processing_clock"]["monotonic"], first);
            } else {
                assert!(matches!(
                    window["emission_reason"].as_str(),
                    Some("deadline" | "final_flush")
                ));
            }
        }
    }
    assert_eq!(controls[0], controls[1]);
    assert_ne!(configurations[0], configurations[1]);
    header["qualified_vertical_counts"]["maximum_wait_nanos"] = json!(5_000_000_001_u64);
    fs::write(&index_path, format!("{header}\n{tail}"))?;
    assert!(run_series(&index_path, &root.join("refused"), producer()?).is_err());

    header["qualified_vertical_counts"] = json!({
        "release": "precision_aligned_channel_or_deadline",
        "maximum_wait_nanos": 5_000_000_000_u64,
    });
    fs::write(&index_path, format!("{header}\n{tail}"))?;
    let unsupported = root.join("unsupported-precision-release");
    let error = run_series(&index_path, &unsupported, producer()?).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("requires verified regional working-state ingress")
    );
    assert!(!unsupported.exists());
    Ok(())
}

#[test]
fn verified_change_between_closed_captures_reaches_registered_count_reset()
-> Result<(), Box<dyn Error>> {
    let dir = TempDir::new()?;
    let root = dir.path();
    let (mut descriptor, _) = count_fixture(root)?;
    let config = br#"{"authored_fixture":true}"#;
    let profile = b"# authored vertical count fixture";
    let mut controls = Vec::new();
    for (epoch, session) in ["authored-count-first", "authored-count-second"]
        .into_iter()
        .enumerate()
    {
        let capture = root.join(format!("capture-{epoch}"));
        let storage = Arc::new(FilesystemCaptureStorage::new(capture.join("raw"))?);
        descriptor["connections"][0]["capture_directory"] = json!(storage.root());
        let delivery = original_in_session(
            &storage,
            "a",
            "HHZ",
            u8::try_from(epoch)?,
            u64::try_from(epoch)? + 1,
            session,
        )?;
        descriptor["deliveries"] = json!([delivery]);
        descriptor["finish_clock"] = json!(clock(70_000_000_000)?);
        fs::write(capture.join("regional-config.json"), config)?;
        fs::write(capture.join("station-profile-0.toml"), profile)?;
        let started = serde_json::to_vec(&json!({
            "connection":"a","provider_id":"provider-a","execution_mode":"development_regional_provider",
            "started_at":clock(0)?,"endpoint_id":"seedlink4+plaintext://a.invalid:18000",
            "subscriptions":[{"station":"CI_PASC","selectors":["00_H_H_Z.2D"]}],
            "descriptor_sha256":format!("{:x}", Sha256::digest(config)),
            "original_profile_sha256":[format!("{:x}", Sha256::digest(profile))],
            "warning_capability":false,
        }))?;
        let result = serde_json::to_vec(&json!({
            "connection":"a","failure":null,"unresolved_complete_frames":0,"original_profiles":1,
            "read_back_verified_records":1,
            "observations":{"captured_frames":1,"connection_attempts":1,"transport_failures":0},
            "acquisition":{"captured_frames":1,"reconnects_scheduled":0,"warning_capability":false},
        }))?;
        fs::write(capture.join("start.json"), &started)?;
        fs::write(capture.join("connection-result.json"), &result)?;
        let mut segment = pin(&root.join(format!("{epoch}.json")), &descriptor)?;
        segment["closed_capture_epochs"] = json!({
            "a":{"start_sha256":format!("{:x}", Sha256::digest(started)),
                 "result_sha256":format!("{:x}", Sha256::digest(result))},
        });
        controls.push(segment);
    }
    controls.push(json!({"record_type":"finish","processing_clock":clock(70_000_000_000)?}));
    let index_path = root.join("index.jsonl");
    index(&index_path, &controls, 2, 8 * 1024 * 1024)?;
    let text = fs::read_to_string(&index_path)?;
    let (header, tail) = text.split_once('\n').ok_or("header")?;
    let mut header: Value = serde_json::from_str(header)?;
    header["qualified_vertical_counts"] = json!(true);
    fs::write(&index_path, format!("{header}\n{tail}"))?;
    let output = root.join("replay");
    let report = run_series(&index_path, &output, producer()?)?;
    assert_eq!(
        report["qualified_vertical_counts"]["streams"][0]["resets"],
        1
    );
    let boundary: Vec<Value> = rows(
        &output.join("segment-00000001.jsonl"),
        &[
            "capture_epoch",
            "connection_loss",
            "qualified_vertical_count_reset",
        ],
    )?
    .iter()
    .map(|line| serde_json::from_str(line))
    .collect::<Result<_, _>>()?;
    let [epoch, loss, reset] = boundary.as_slice() else {
        return Err(format!("expected one boundary and one reset, got {boundary:?}").into());
    };
    assert_eq!(epoch["session_changed"], true);
    assert_eq!(epoch["prior_session"], "authored-count-first");
    assert_eq!(epoch["original_session"], "authored-count-second");
    assert_eq!(loss["sample_loss"], "unknown");
    assert_eq!(loss["cause"], "original_transport_session_changed");
    assert_eq!(reset["reason"], loss["cause"]);
    assert_eq!(reset["processing_clock"], loss["processing_clock"]);
    assert_eq!(reset["canonical_source"], "FDSN:CI_PASC_00_H_H_Z");
    assert!(reset["failure"].is_null());
    Ok(())
}

#[test]
fn qualified_counts_emit_independent_candidates_and_preserve_closed_input_after_loss()
-> Result<(), Box<dyn Error>> {
    let dir = TempDir::new()?;
    let root = dir.path();
    let (mut descriptor, storage) = count_fixture(root)?;
    let mut before = Vec::new();
    for sec in 0..23_u8 {
        before.push(original(&storage, sec, u64::from(sec) + 1)?);
    }
    let mut repeat = before[0].clone();
    repeat["processing_clock"] = json!(clock(61_000_000_100)?);
    before.insert(1, repeat);
    descriptor["deliveries"] = json!(before);
    descriptor["finish_clock"] = json!(clock(85_000_000_000)?);
    let mut first = pin(&root.join("count-before.json"), &descriptor)?;
    first["clock_advances"] =
        json!([{"after_delivery_count":before.len(),"processing_clock":clock(84_000_000_000)?}]);
    let mut later = vec![original(&storage, 16, 25)?];
    for sec in 25..46_u8 {
        later.push(original(&storage, sec, u64::from(sec) + 2)?);
    }
    descriptor["deliveries"] = json!(later);
    descriptor["finish_clock"] = json!(clock(120_000_000_000)?);
    let mut next = pin(&root.join("count-after.json"), &descriptor)?;
    next["lost_connections"] = json!(["a"]);
    let index_path = root.join("index.jsonl");
    index(
        &index_path,
        &[
            first,
            next,
            json!({"record_type":"finish","processing_clock":clock(120_000_000_000)?}),
        ],
        2,
        32 * 1024 * 1024,
    )?;
    let plain = root.join("ordinary");
    let base = run_series(&index_path, &plain, producer()?)?;
    let text = fs::read_to_string(&index_path)?;
    let (header, tail) = text.split_once('\n').ok_or("header")?;
    let mut header: Value = serde_json::from_str(header)?;
    header["qualified_vertical_counts"] = json!(true);
    fs::write(&index_path, format!("{header}\n{tail}"))?;
    let chosen = root.join("counts");
    let report = run_series(&index_path, &chosen, producer()?)?;
    assert_eq!(report["stations"], base["stations"]);
    let summary = &report["qualified_vertical_counts"]["streams"][0];
    assert!(summary["failure"].is_null(), "{summary}");
    assert_eq!(summary["resets"], 1);
    assert!(
        summary["valid_samples_offered"]
            .as_u64()
            .ok_or("valid samples")?
            > 2000,
        "{summary}"
    );
    let mut inputs = 0;
    let mut candidates = 0;
    let mut openings = 0;
    let mut threshold_tests = 0;
    let mut late = 0;
    let mut resets = 0;
    for file in [
        "segment-00000000.jsonl",
        "segment-00000001.jsonl",
        "finalization.jsonl",
    ] {
        assert_eq!(
            rows(
                &plain.join(file),
                &["delivery", "station_advanced", "station_finished"]
            )?,
            rows(
                &chosen.join(file),
                &["delivery", "station_advanced", "station_finished"]
            )?
        );
        for row in fs::read_to_string(chosen.join(file))?.lines() {
            let row: Value = serde_json::from_str(row)?;
            match row["record_type"].as_str() {
                Some("qualified_vertical_count_input") => {
                    inputs += 1;
                    if row["observation"]["disposition"]["disposition"] == "late" {
                        late += 1;
                    }
                }
                Some("qualified_vertical_count_reset") => {
                    resets += 1;
                    assert_eq!(row["discarded_pending_records"], 0);
                    assert_eq!(row["reason"], "declared_connection_loss");
                }
                Some("qualified_vertical_count_frame") => {
                    let frame = &row["input"];
                    assert_eq!(frame["sensitivity_applied"], false);
                    assert_eq!(frame["response_removed"], false);
                    let observed = &row["detector_observations"];
                    assert_eq!(row["valid_samples_offered"], observed["samples_observed"]);
                    let tests = observed["opening_threshold_tests"]
                        .as_u64()
                        .ok_or("opening tests")?;
                    let crosses = observed["opening_threshold_crossings"]
                        .as_u64()
                        .ok_or("opening crossings")?;
                    assert!(crosses <= tests);
                    assert_eq!(tests > 0, observed["peak_tested_ratio"].is_number());
                    assert_eq!(
                        tests > 0,
                        observed["first_test_offset_in_valid_suffix"].is_number()
                    );
                    threshold_tests += tests;
                    openings += crosses;
                    for candidate in row["candidate_products"]
                        .as_array()
                        .ok_or("candidate products")?
                    {
                        let p: eew_protocol::ProductEnvelope =
                            serde_json::from_value(candidate.clone())?;
                        p.validate()?;
                        assert_eq!(
                            p.producer.component,
                            "eew-backend/recorded-qualified-vertical"
                        );
                        assert_eq!(
                            p.producer.configuration_sha256.to_hex(),
                            report["qualified_vertical_counts"]["declaration"]["eligible_assignments"]
                                [0]["configuration_sha256"]
                        );
                        candidates += 1;
                    }
                }
                _ => {}
            }
        }
    }
    assert_eq!(inputs, 45);
    assert_eq!(late, 1);
    assert_eq!(resets, 1);
    assert_eq!(json!(candidates), summary["candidates"]);
    assert!(candidates > 0, "{summary}");
    assert!(threshold_tests > openings && openings >= candidates);
    assert!(
        rows(
            &chosen.join("segment-00000000.jsonl"),
            &["qualified_vertical_count_frame"]
        )?
        .iter()
        .map(|line| serde_json::from_str::<Value>(line))
        .collect::<Result<Vec<_>, _>>()?
        .iter()
        .any(|row| row["input"]["availability"]["reason"]["reason"]
            == "unqualified_secondary_domain"
            && row["detector_resets"]
                .as_array()
                .is_some_and(|v| !v.is_empty()))
    );
    assert_eq!(report["stations"][0]["processing"]["picks"], 0);
    Ok(())
}

#[test]
fn replacement_and_refusals_reset_only_the_count_input_they_affect() -> Result<(), Box<dyn Error>> {
    let tmp = TempDir::new()?;
    let root = tmp.path();
    let (mut descriptor, a) = count_fixture(root)?;
    let b = Arc::new(FilesystemCaptureStorage::new(root.join("second-raw"))?);
    let mut secondary = connection_json("b", b.root());
    secondary["subscriptions"] = descriptor["connections"][0]["subscriptions"].clone();
    descriptor["connections"]
        .as_array_mut()
        .ok_or("connections")?
        .push(secondary);
    let mut first = Vec::new();
    for sec in 0..4_u8 {
        let seq = u64::from(sec) + 1;
        first.push(original_on(&a, "a", "HHZ", sec, seq)?);
        first.push(original_on(&b, "b", "HHZ", sec, seq)?);
        if sec == 0 {
            let mut refused = original_on(&a, "a", "HHN", sec, 900)?;
            refused["processing_clock"] = json!(clock(61_000_000_001)?);
            first.push(refused);
        }
    }
    descriptor["deliveries"] = json!(first);
    descriptor["finish_clock"] = json!(clock(65_000_000_000)?);
    let mut segment = pin(&root.join("first.json"), &descriptor)?;
    segment["clock_advances"] =
        json!([{"after_delivery_count":first.len(),"processing_clock":clock(65_000_000_000)?}]);
    let mut second = vec![original_on(&b, "b", "HHZ", 2, 10)?];
    for sec in 5..10_u8 {
        second.push(original_on(&b, "b", "HHZ", sec, u64::from(sec) + 6)?);
    }
    descriptor["deliveries"] = json!(second);
    descriptor["finish_clock"] = json!(clock(80_000_000_000)?);
    let mut successor = pin(&root.join("second.json"), &descriptor)?;
    successor["lost_connections"] = json!(["a"]);
    successor["replacements"] = json!([{"network":"CI","station":"PASC","connection":"b"}]);
    let input = root.join("switch.jsonl");
    series_index(
        &input,
        &[
            segment,
            successor,
            json!({"record_type":"finish","processing_clock":clock(80_000_000_000)?}),
        ],
        2,
        32 * 1024 * 1024,
        true,
    )?;
    let original = fs::read_to_string(&input)?;
    let (head, tail) = original.split_once('\n').ok_or("header")?;
    let mut head: Value = serde_json::from_str(head)?;
    head["qualified_vertical_counts"] = json!(true);
    fs::write(&input, format!("{head}\n{tail}"))?;
    let out = root.join("switch");
    let summary = run_series(&input, &out, producer()?)?;
    assert!(
        rows(
            &out.join("segment-00000000.jsonl"),
            &["qualified_vertical_count_reset"]
        )?
        .is_empty(),
        "a refused horizontal packet cannot clear a verified vertical history"
    );
    let stream = &summary["qualified_vertical_counts"]["streams"][0];
    assert_eq!(stream["selected_connection"], "b");
    assert_eq!(stream["resets"], 2);
    assert!(stream["failure"].is_null());
    let changes = rows(
        &out.join("segment-00000001.jsonl"),
        &["qualified_vertical_count_reset"],
    )?;
    assert_eq!(changes.len(), 2);
    let replacement: Value = serde_json::from_str(&changes[1])?;
    assert_eq!(replacement["reason"], "confirmed_cold_replacement");
    assert_eq!(replacement["previous_connection"], "a");
    assert_eq!(replacement["selected_connection"], "b");
    assert!(
        replacement["replacement_withhold_before_utc"]
            .as_i64()
            .is_some_and(|t| t >= super::super::ORIGIN + 4_000_000_000)
    );
    // The native failover also checks a floor. Exercise the count owner's
    // own floor with real verified captures so that guard cannot mask a regression.
    let xml = fs::read_to_string(
        descriptor["metadata"][0]["path"]
            .as_str()
            .ok_or("metadata path")?,
    )?;
    let metadata = snapshot(&xml)?;
    let normalized = |index: usize,
                      storage: &FilesystemCaptureStorage,
                      delivery: &Value|
     -> Result<Arc<eew_core::NormalizedWaveformRecord>, Box<dyn Error>> {
        let connection: eewd::recorded_regional::Connection =
            serde_json::from_value(descriptor["connections"][index].clone())?;
        let verified = eew_capture::verify_manifest_file(
            storage,
            delivery["manifest_file"].as_str().ok_or("manifest")?,
        )?;
        Ok(Arc::new(
            connection
                .ingress()?
                .admit_verified(&verified, &[&metadata])?
                .record,
        ))
    };
    let reading = clock(69_000_000_000)?;
    let now = eew_core::ManualClock::new(reading.utc, reading.monotonic);
    use eew_backend::live_station::vertical_counts::{CountAssembly, CountRelease};
    let mut covered = eew_backend::live_station::vertical_counts::Station::with_assembly(
        "FDSN:CI_PASC_00_H_H_Z",
        producer()?,
        CountAssembly {
            release: CountRelease::CompleteChannelOrDeadline,
            maximum_wait_nanos: 5_000_000_000,
        },
    )?;
    covered.ingest(&normalized(0, &a, &first[first.len() - 2])?, &now)?;
    let future = clock(100_000_000_000)?;
    let future = eew_core::ManualClock::new(future.utc, future.monotonic);
    let spare = normalized(1, &b, &second[1])?;
    let refusal = covered
        .ingest(&spare, &future)
        .err()
        .ok_or("unexpected route accepted")?;
    assert!(refusal.to_string().contains("different delivery route"));
    // The refused route did not advance the selected clock. A verified cold
    // handover installs a fresh delivery owner with the existing closed floor.
    covered.advance(&now, false)?;
    covered.reset(true)?;
    assert!(covered.ingest(&spare, &now)?.observation.is_some());
    let mut owner = eew_backend::live_station::vertical_counts::Station::new(
        "FDSN:CI_PASC_00_H_H_Z",
        producer()?,
    )?;
    owner.ingest(&normalized(0, &a, &first[first.len() - 2])?, &now)?;
    owner.advance(&now, true)?;
    owner.reset(true)?;
    let old = owner.ingest(&normalized(1, &b, &second[0])?, &now)?;
    assert!(old.withheld_before.is_some() && old.observation.is_none() && old.frames.is_empty());
    let fresh = owner.ingest(&normalized(1, &b, &second[1])?, &now)?;
    assert!(fresh.withheld_before.is_none() && fresh.observation.is_some());
    let frames = rows(
        &out.join("segment-00000001.jsonl"),
        &["qualified_vertical_count_frame"],
    )?;
    assert!(!frames.is_empty());
    for line in frames {
        let row: Value = serde_json::from_str(&line)?;
        assert_eq!(row["input"]["basis"]["waveform_provider_id"], "provider-b");
        assert!(
            row["input"]["output_start_utc"]
                .as_i64()
                .ok_or("frame clock")?
                >= super::super::ORIGIN + 5_000_000_000
        );
    }
    Ok(())
}
