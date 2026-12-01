#[path = "recorded_pinned_reset.rs"]
mod pinned_reset;
#[path = "recorded_pooled_refusal.rs"]
mod pooled_refusal;
#[path = "recorded_policy_receiver.rs"]
mod recorded_policy_receiver;
#[path = "recorded_counts.rs"]
mod registered_counts;
use std::{
    error::Error,
    fs,
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use eewd::recorded_regional::{run_selected, run_series};
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::regional_fixture::{frame_at, source_config};
use super::{
    CHANNELS, FilesystemCaptureStorage, RECORDED_REGIONAL_SCHEMA, STATIONS, TempDir, capture,
    capture_at, clock, connection_json, metadata, producer, snapshot,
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
    series_index(path, controls, segments, bytes, false)
}

fn series_index(
    path: &Path,
    controls: &[Value],
    segments: u64,
    bytes: u64,
    allow_cold_failover: bool,
) -> Result<(), Box<dyn Error>> {
    let header = json!({
        "record_type": "header", "schema_version": "eew.recorded-regional-series/1",
        "maximum_segments": segments, "maximum_output_bytes": bytes, "minimum_free_bytes": 0,
        "allow_cold_failover": allow_cold_failover,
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

fn write_source_index(
    baseline: &Path,
    selected: &Path,
    source: &Path,
    hash: &str,
    work_budget: Option<&str>,
) -> Result<(), Box<dyn Error>> {
    let original = fs::read_to_string(baseline)?;
    let (header, tail) = original.split_once('\n').ok_or("index header")?;
    let mut header: Value = serde_json::from_str(header)?;
    header["native_source"] =
        json!({"path":source,"sha256":hash,"authority":"authored.recorded.regional.source"});
    if let Some(work_budget) = work_budget {
        header["native_source_work_budget"] = json!(work_budget);
    }
    fs::write(selected, format!("{header}\n{tail}"))?;
    Ok(())
}

fn select_motion(base: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let original = fs::read_to_string(base)?;
    let (header, tail) = original.split_once('\n').ok_or("index header")?;
    let mut header: Value = serde_json::from_str(header)?;
    header["native_station_motion"] = json!({"authority":"authored.recorded.regional.motion"});
    fs::write(output, format!("{header}\n{tail}"))?;
    Ok(())
}

#[test]
fn closed_capture_epochs_reset_only_the_connection_that_changed_sessions()
-> Result<(), Box<dyn Error>> {
    closed_capture_epoch_case(ClosedCaptureBoundary::BetweenRuns)
}

#[test]
fn closed_capture_reconnect_resets_the_route_at_its_first_successor_receipt()
-> Result<(), Box<dyn Error>> {
    closed_capture_epoch_case(ClosedCaptureBoundary::SuccessorReceipt)
}

#[test]
fn closed_capture_loss_journal_resets_at_the_original_host_observation()
-> Result<(), Box<dyn Error>> {
    closed_capture_epoch_case(ClosedCaptureBoundary::ObservedJournal)
}

#[test]
fn closed_segmented_capture_loss_journal_preserves_logical_loss_rows() -> Result<(), Box<dyn Error>>
{
    closed_capture_epoch_case(ClosedCaptureBoundary::ObservedSegmentedJournal)
}

#[derive(Clone, Copy, PartialEq)]
enum ClosedCaptureBoundary {
    BetweenRuns,
    SuccessorReceipt,
    ObservedJournal,
    ObservedSegmentedJournal,
    OriginalReceiptPolicy,
}

#[test]
fn observed_policy_requires_verified_original_receipt_and_finish_clocks()
-> Result<(), Box<dyn Error>> {
    closed_capture_epoch_case(ClosedCaptureBoundary::OriginalReceiptPolicy)
}

const GZIP_JOURNAL_SCHEMA: &str = "eew.development-regional.journal-segment/2";

fn gzip_loss_layout() -> Value {
    json!({
        "schema_version":GZIP_JOURNAL_SCHEMA,
        "directory":"regional.journal", "location":"primary_run_directory",
        "data_segment_bytes":8 * 1024, "maximum_data_segments":63,
        "aggregate_byte_limit":64 * 1024 * 1024,
        "terminal_file":"finalization.jsonl", "terminal_reserve_bytes":8 * 1024 * 1024,
        "encoding":"gzip", "maximum_decoded_event_bytes":256 * 1024 * 1024,
    })
}

fn json_line(row: &Value) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut bytes = serde_json::to_vec(row)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn gzip_member(output: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Box<dyn Error>> {
    let mut encoder = GzEncoder::new(output, Compression::fast());
    encoder.write_all(bytes)?;
    encoder.finish()?;
    Ok(())
}

// Minimal released /2 layout for the closed loss fixture. Each event and seal
// is a separate gzip member, and seal rows do not advance the logical ordinal.
fn write_gzip_loss_journal(
    root: &Path,
    events: &[Value; 3],
    mut terminal: Value,
) -> Result<Value, Box<dyn Error>> {
    let directory = root.join("regional.journal");
    fs::create_dir(&directory)?;
    let mut receipts = Vec::new();
    let mut first_event = 0;
    let mut stored_total = 0;
    for (ordinal, rows) in [&events[..2], &events[2..]].into_iter().enumerate() {
        let mut stored = Vec::new();
        let mut decoded = Vec::new();
        for row in rows {
            let bytes = json_line(row)?;
            gzip_member(&mut stored, &bytes)?;
            decoded.extend(bytes);
        }
        let mut receipt = json!({
            "ordinal":ordinal, "first_event_ordinal":first_event,
            "event_count":rows.len(), "event_bytes":stored.len(),
            "event_bytes_sha256":format!("{:x}", Sha256::digest(&stored)),
            "decoded_events":{"bytes":decoded.len(),"sha256":format!("{:x}", Sha256::digest(&decoded))},
        });
        let mut seal = receipt.clone();
        seal["record_type"] = json!("segment_seal");
        seal["schema_version"] = json!(GZIP_JOURNAL_SCHEMA);
        gzip_member(&mut stored, &json_line(&seal)?)?;
        let file = format!("segment-{ordinal:08}.jsonl.gz");
        fs::write(directory.join(&file), &stored)?;
        receipt["file"] = json!(file);
        receipt["file_bytes"] = json!(stored.len());
        receipt["file_sha256"] = json!(format!("{:x}", Sha256::digest(&stored)));
        receipts.push(receipt);
        stored_total += stored.len();
        first_event += rows.len();
    }
    terminal["segmented_journal"] = json!({
        "schema_version":GZIP_JOURNAL_SCHEMA, "completed_segments":receipts.len(),
        "confirmed_event_count":events.len(), "confirmed_data_bytes":stored_total,
        "writer_failure":null, "authority_failure_at_seal":null,
        "discarded_queued_events":0, "suffix_outcome_unknown":false,
    });
    let terminal = json_line(&terminal)?;
    fs::write(directory.join("finalization.jsonl"), &terminal)?;
    let bytes_written = stored_total + terminal.len();
    Ok(json!({
        "failure":null, "bytes_written":bytes_written, "lines_written":events.len() + 1,
        "segments":{"completed_segments":receipts, "confirmed_bytes":bytes_written,
            "confirmed_event_count":events.len(), "terminal_confirmed":true,
            "discarded_queued_events":0, "suffix_outcome_unknown":false},
    }))
}

fn closed_capture_epoch_case(boundary: ClosedCaptureBoundary) -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let reconnect_within_root = boundary != ClosedCaptureBoundary::BetweenRuns;
    let original_policy = boundary == ClosedCaptureBoundary::OriginalReceiptPolicy;
    let segmented = original_policy || boundary == ClosedCaptureBoundary::ObservedSegmentedJournal;
    let observed_loss = segmented || boundary == ClosedCaptureBoundary::ObservedJournal;
    let config = if segmented {
        serde_json::to_vec(&json!({
            "schema_version":"eew.development-regional/1", "format":"mini_seed2",
            "connections":[], "stations":[], "metadata":[],
            "metadata_rights_reference":"authored fixture", "station_queue_capacity":2,
            "verified_journal_encoding":"gzip",
        }))?
    } else {
        br#"{"authored_fixture":true}"#.to_vec()
    };
    let descriptor_sha256 = format!("{:x}", Sha256::digest(&config));
    let xml = metadata("2000", "Authored closed capture epochs");
    let xml_path = temp.path().join("original.xml");
    fs::write(&xml_path, &xml)?;
    let mut segments = Vec::new();
    let epoch_count: u32 = if original_policy { 1 } else { 2 };
    for epoch in 0..epoch_count {
        let observed_journal = observed_loss && epoch == 0;
        let mut connections = Vec::new();
        let mut stations = Vec::new();
        let mut deliveries = Vec::new();
        let mut pins = json!({});
        let mut connection_results = Vec::new();
        for (id, station, session) in [
            (
                "a",
                STATIONS[0],
                if epoch == 0 {
                    "a-first"
                } else if reconnect_within_root {
                    "a-middle"
                } else {
                    "a-second"
                },
            ),
            (
                "b",
                STATIONS[1],
                if observed_loss && epoch == 1 {
                    "b-successor"
                } else {
                    "b-unchanged"
                },
            ),
        ] {
            let reconnect = reconnect_within_root && id == "a" && epoch == 0;
            let transport_failure = reconnect || (observed_journal && id == "b");
            let root = temp.path().join(format!("{id}-{epoch}"));
            fs::create_dir(&root)?;
            let storage = Arc::new(FilesystemCaptureStorage::new(root.join("raw"))?);
            let mut definition = connection_json(id, storage.root());
            definition["subscriptions"]
                .as_array_mut()
                .ok_or("subscriptions")?
                .retain(|subscription| subscription["station"] == station);
            let selectors = definition["subscriptions"][0]["selectors"].clone();
            connections.push(definition);
            stations.push(json!({"network":"XF","station":station,"selected_connection":id}));
            for second in epoch * 3..(epoch + 1) * 3 {
                for (channel_index, channel) in CHANNELS.iter().enumerate() {
                    let sequence = u64::from(second) * 3 + u64::try_from(channel_index)? + 1;
                    let receipt_nanos = if observed_loss {
                        sequence * 10 + if id == "b" { 5 } else { 0 }
                    } else {
                        sequence
                    };
                    let packet = capture_at(
                        &storage,
                        id,
                        station,
                        sequence,
                        frame_at(station, channel, second, sequence, 0)?,
                        if reconnect && second >= 2 {
                            "a-middle"
                        } else {
                            session
                        },
                        receipt_nanos,
                    )?;
                    let processing = if observed_journal {
                        clock(receipt_nanos)?
                    } else {
                        clock(u64::from(second) * 1_000_000_000 + 10)?
                    };
                    deliveries.push(json!({
                        "connection":id, "manifest_file":packet.receipt().manifest_file,
                        "manifest_sha256":packet.receipt().manifest_sha256, "metadata_index":0,
                        "processing_clock":processing,
                    }));
                }
            }
            let profile = b"# authored capture fixture";
            fs::write(root.join("regional-config.json"), &config)?;
            fs::write(root.join("station-profile-0.toml"), profile)?;
            let started = serde_json::to_vec(&json!({
                "connection":id, "provider_id":format!("provider-{id}"),
                "execution_mode":"development_regional_provider", "started_at":clock(u64::from(epoch))?,
                "endpoint_id":format!("seedlink4+plaintext://{id}.invalid:18000"),
                "subscriptions":[{"station":format!("XF_{station}"),"selectors":selectors}],
                "descriptor_sha256":descriptor_sha256,
                "original_profile_sha256":[format!("{:x}", Sha256::digest(profile))], "warning_capability":false,
            }))?;
            let closed_result = json!({
                "connection":id, "failure":null, "unresolved_complete_frames":0, "original_profiles":1,
                "read_back_verified_records":9,
                "observations":{"captured_frames":9,"connection_attempts":1 + u64::from(reconnect),
                    "transport_failures":u64::from(transport_failure)},
                "acquisition":{"captured_frames":9,"warning_capability":false,
                    "reconnects_scheduled":u64::from(reconnect)},
            });
            let closed = serde_json::to_vec(&closed_result)?;
            fs::write(root.join("start.json"), &started)?;
            fs::write(root.join("connection-result.json"), &closed)?;
            pins[id] = json!({
                "start_sha256":format!("{:x}", Sha256::digest(started)),
                "result_sha256":format!("{:x}", Sha256::digest(closed)),
            });
            connection_results.push(closed_result);
        }
        deliveries.sort_by_key(|row| row["processing_clock"]["monotonic"].as_u64());
        let descriptor = json!({
            "schema_version":RECORDED_REGIONAL_SCHEMA, "connections":connections, "stations":stations,
            "metadata":[{"path":xml_path,"sha256":format!("{:x}", Sha256::digest(xml.as_bytes())),
                "provider_id":"metadata","endpoint_id":"metadata-endpoint","session_id":"metadata-session",
                "retrieved_at":clock(0)?.utc,"source_url":"https://metadata.invalid/station.xml",
                "parser_identity":snapshot(&xml)?.provenance().parser_identity()}],
            "deliveries":deliveries,"finish_clock":clock(10_000_000_000)?,
        });
        let mut segment = pin(&temp.path().join(format!("{epoch}.json")), &descriptor)?;
        segment["closed_capture_epochs"] = pins;
        if observed_journal {
            let regional_root = temp.path().join("a-0");
            let mut events = [
                json!({"record_type":"header","warning_capability":false,
                    "started_at":clock(0)?,"descriptor_sha256":descriptor_sha256}),
                json!({"record_type":"capture_event","connection":"a",
                    "capture_event":{"event":"transport_failure","session_id":"a-first"},
                    "loss_observed_at":clock(63)?,"sample_loss":"unknown"}),
                json!({"record_type":"capture_event","connection":"b",
                    "capture_event":{"event":"transport_failure","session_id":"b-unchanged"},
                    "loss_observed_at":clock(96)?,"sample_loss":"unknown"}),
            ];
            let terminal = json!({"record_type":"finalization","warning_capability":false,
                "completed_at":clock(100)?,"authority_failure":null,"stations":stations});
            let mut regional_result = json!({
                "status":"stopped", "execution_mode":"development_regional_provider",
                "warning_capability":false,"authority_failure":null,"started_at":clock(0)?,
                "completed_at":clock(100)?,"descriptor_sha256":descriptor_sha256,
                "connections":connection_results,"stations":stations,
            });
            if segmented {
                let layout = gzip_loss_layout();
                events[0]["segmented_journal"] = layout.clone();
                regional_result["segmented_journal"] = layout;
                regional_result["journal"] =
                    write_gzip_loss_journal(&regional_root, &events, terminal)?;
            } else {
                let mut journal = Vec::new();
                for row in events.iter().chain(std::iter::once(&terminal)) {
                    journal.extend(json_line(row)?);
                }
                fs::write(regional_root.join("regional.jsonl"), &journal)?;
                regional_result["journal"] = json!({
                    "failure":null, "bytes_written":journal.len(), "lines_written":4,
                    "sha256":format!("{:x}", Sha256::digest(&journal)),
                });
            }
            let regional_result = serde_json::to_vec(&regional_result)?;
            let path = regional_root.join("result.json");
            fs::write(&path, &regional_result)?;
            segment["observed_loss_journal"] =
                json!({"result":path,"sha256":format!("{:x}", Sha256::digest(&regional_result))});
        }
        segments.push(segment);
    }
    if original_policy {
        return check_original_receipt_policy(temp.path(), &segments[0]);
    }
    segments.push(json!({"record_type":"finish","processing_clock":clock(10_000_000_000)?}));
    let recorded = temp.path().join("epochs.jsonl");
    index(&recorded, &segments, 2, 64 * 1024 * 1024)?;
    let output = temp.path().join("epochs");
    let result = run_series(&recorded, &output, producer()?)?;
    assert_eq!(result["deliveries"], 36);
    assert_eq!(result["refused"], 0);
    if reconnect_within_root {
        let first: Vec<Value> = rows(
            &output.join("segment-00000000.jsonl"),
            &["capture_epoch", "connection_loss", "delivery"],
        )?
        .iter()
        .map(|line| serde_json::from_str(line))
        .collect::<Result<_, _>>()?;
        assert_eq!(first[0]["original_session"], "a-first");
        assert_eq!(first[0]["last_original_session"], "a-middle");
        assert_eq!(first[0]["original_session_count"], 2);
        let losses = first
            .iter()
            .enumerate()
            .filter(|(_, row)| row["record_type"] == "connection_loss")
            .collect::<Vec<_>>();
        let (at, loss) = *losses.first().ok_or("missing original reconnect")?;
        if observed_loss {
            let headers = rows(&output.join("segment-00000000.jsonl"), &["segment_header"])?;
            assert_eq!(headers.len(), 1);
            let header: Value = serde_json::from_str(&headers[0])?;
            assert_eq!(
                header["observed_loss_journal"]["run_result_sha256"],
                segments[0]["observed_loss_journal"]["sha256"]
            );
            assert_eq!(losses.len(), 2);
            assert_eq!(loss["boundary_basis"], "original_host_loss_observation");
            assert_eq!(loss["original_journal_line"], 2);
            assert_eq!(loss["processing_clock"], serde_json::to_value(clock(63)?)?);
            assert_eq!(loss["connection"], "a");
            assert_eq!(loss["sample_loss"], "unknown");
            assert_eq!(first[at - 1]["normalization"]["transport_sequence"], 6);
            assert_eq!(first[at - 1]["connection"], "a");
            assert_eq!(first[at + 1]["connection"], "b");
            assert_eq!(first[at + 1]["disposition"], "processed");
            assert_eq!(first[at + 2]["connection"], "a");
            assert_eq!(first[at + 2]["normalization"]["transport_sequence"], 7);
            let receipt = clock(70)?;
            assert_eq!(
                first[at + 2]["processing_clock"],
                serde_json::to_value(receipt)?
            );
            assert_eq!(
                first[at + 2]["normalization"]["transport_arrival_utc"],
                serde_json::to_value(receipt.utc)?
            );
            assert_eq!(
                first[at + 2]["normalization"]["transport_arrival_monotonic"],
                70
            );
            assert_eq!(
                loss["original_receipt_boundary"],
                json!({
                    "prior_session":"a-first", "original_session":"a-middle",
                    "prior_receipt_monotonic":60, "next_receipt_monotonic":70,
                })
            );
            assert_eq!(
                loss["affected_stations"],
                json!([{"network":"XF","station":STATIONS[0]}])
            );
            let (end, terminal) = losses[1];
            assert_eq!(end + 1, first.len());
            assert_eq!(terminal["connection"], "b");
            assert_eq!(terminal["original_journal_line"], 3);
            assert_eq!(
                terminal["processing_clock"],
                serde_json::to_value(clock(96)?)?
            );
            assert_eq!(terminal["cause"], "original_transport_session_ended");
            assert_eq!(terminal["sample_loss"], "unknown");
            assert_eq!(
                terminal["affected_stations"],
                json!([{"network":"XF","station":STATIONS[1]}])
            );
            assert_eq!(
                terminal["original_receipt_boundary"],
                json!({
                    "prior_session":"b-unchanged", "prior_receipt_monotonic":95,
                })
            );
            assert!(rows(&output.join("segment-00000001.jsonl"), &["connection_loss"])?.is_empty());
            let refused = temp.path().join("altered-journal");
            let reason = if segmented {
                let journal_path = temp
                    .path()
                    .join("a-0/regional.journal/segment-00000001.jsonl.gz");
                let mut stored = fs::read(&journal_path)?;
                assert_eq!(&stored[..2], &[0x1f, 0x8b]);
                // Alter the OS byte of the first gzip member without changing its
                // decoded row or its length. The stored body digest must refuse it.
                stored[9] ^= 1;
                fs::write(journal_path, stored)?;
                "segment body identity differs"
            } else {
                let journal_path = temp.path().join("a-0/regional.jsonl");
                let journal = fs::read_to_string(&journal_path)?;
                let forged = journal.replace("\"monotonic\":63", "\"monotonic\":64");
                assert_ne!(journal, forged);
                fs::write(journal_path, forged)?;
                "journal digest or counts differ"
            };
            assert!(
                run_series(&recorded, &refused, producer()?)
                    .is_err_and(|error| format!("{error:#}").contains(reason))
            );
            assert!(!refused.join("segment-00000000.jsonl").exists());
            assert!(!refused.join("finalization.jsonl").exists());
            return Ok(());
        }
        assert_eq!(losses.len(), 1);
        assert_eq!(at, 14);
        assert_eq!(loss["connection"], "a");
        assert_eq!(loss["sample_loss"], "unknown");
        assert_eq!(loss["processing_clock"]["monotonic"], 2_000_000_010_u64);
        assert_eq!(
            loss["boundary_basis"],
            "first_verified_receipt_in_new_session"
        );
        assert_eq!(
            loss["original_receipt_boundary"],
            json!({
                "prior_session":"a-first","original_session":"a-middle",
                "prior_receipt_monotonic":6,"next_receipt_monotonic":7,
            })
        );
        assert_eq!(
            loss["affected_stations"],
            json!([{"network":"XF","station":STATIONS[0]}])
        );
        assert_eq!(first[at - 1]["connection"], "b");
        assert_eq!(first[at + 1]["connection"], "a");
        assert_eq!(first[at + 1]["normalization"]["transport_sequence"], 7);
        assert!(rows(&output.join("segment-00000001.jsonl"), &["connection_loss"])?.is_empty());

        let summary_path = temp.path().join("a-0/connection-result.json");
        let mut summary: Value = serde_json::from_slice(&fs::read(&summary_path)?)?;
        summary["acquisition"]["reconnects_scheduled"] = json!(0);
        let summary = serde_json::to_vec(&summary)?;
        fs::write(summary_path, &summary)?;
        segments[0]["closed_capture_epochs"]["a"]["result_sha256"] =
            json!(format!("{:x}", Sha256::digest(&summary)));
        index(&recorded, &segments, 2, 64 * 1024 * 1024)?;
        let refused = temp.path().join("unaccounted");
        assert!(
            run_series(&recorded, &refused, producer()?)
                .is_err_and(|error| error.to_string().contains("pinned reconnect accounting"))
        );
        assert!(!refused.join("segment-00000000.jsonl").exists());
        assert!(!refused.join("finalization.jsonl").exists());
        return Ok(());
    }
    let observed: Vec<Value> = rows(
        &output.join("segment-00000001.jsonl"),
        &["capture_epoch", "connection_loss"],
    )?
    .iter()
    .map(|line| serde_json::from_str(line))
    .collect::<Result<_, _>>()?;
    assert_eq!(observed.len(), 3);
    assert_eq!(observed[0]["session_changed"], true);
    assert_eq!(observed[0]["prior_session"], "a-first");
    assert_eq!(observed[0]["original_session"], "a-second");
    assert_eq!(observed[1]["session_changed"], false);
    assert_eq!(observed[2]["connection"], "a");
    assert_eq!(observed[2]["cause"], "original_transport_session_changed");
    assert_eq!(
        observed[2]["affected_stations"],
        json!([{"network":"XF","station":STATIONS[0]}])
    );

    segments[1]["closed_capture_epochs"]["a"]["start_sha256"] = json!("0".repeat(64));
    index(&recorded, &segments, 2, 64 * 1024 * 1024)?;
    let refused = temp.path().join("refused");
    assert!(
        run_series(&recorded, &refused, producer()?)
            .is_err_and(|error| error.to_string().contains("start or result SHA-256"))
    );
    assert!(!refused.join("segment-00000001.jsonl").exists());
    assert!(!refused.join("finalization.jsonl").exists());
    Ok(())
}

#[test]
fn recorded_direct_projection_closes_current_grids_without_stopping_station_motion()
-> Result<(), Box<dyn Error>> {
    recorded_direct_case(None)
}

#[test]
fn authored_recorded_clocks_cannot_publish_prospective_station_motion() -> Result<(), Box<dyn Error>>
{
    use eew_capture::{CaptureWriter, verify_manifest_file};
    use eew_domain::{EvidenceClass, RawRecordMetadata, RawTransportRecord};

    let temp = TempDir::new()?;
    let root = temp.path();
    let mut descriptor = fixture(root, 24)?;
    let original = FilesystemCaptureStorage::new(root.join("raw"))?;
    let tagged = Arc::new(FilesystemCaptureStorage::new(root.join("tagged"))?);
    descriptor["connections"][0]["capture_directory"] = json!(tagged.root());
    let writer = CaptureWriter::new(tagged);
    let deliveries = descriptor["deliveries"]
        .as_array_mut()
        .ok_or("deliveries")?;
    for delivery in deliveries {
        let fixture = verify_manifest_file(
            &original,
            delivery["manifest_file"].as_str().ok_or("manifest file")?,
        )?;
        let raw = fixture.record();
        let input = raw.metadata();
        // Authored fixture exercises the input label and preserves sample/receipt clocks.
        let stand_in = RawTransportRecord::new(
            RawRecordMetadata::new(
                input.identity().clone(),
                input.arrival_utc(),
                input.arrival_monotonic(),
                EvidenceClass::Prospective,
            ),
            raw.payload().to_vec(),
        )?;
        let receipt = writer.capture(&stand_in)?;
        delivery["manifest_file"] = json!(receipt.manifest_file);
        delivery["manifest_sha256"] = json!(receipt.manifest_sha256);
    }
    let segment = pin(&root.join("descriptor.json"), &descriptor)?;
    let plain_index = root.join("plain.jsonl");
    let finish = json!({"record_type":"finish","processing_clock":descriptor["finish_clock"]});
    index(&plain_index, &[segment, finish], 1, 16_777_216)?;
    let motion_index = root.join("motion.jsonl");
    select_motion(&plain_index, &motion_index)?;
    let output = root.join("results");
    let result = run_series(&motion_index, &output, producer()?)?;
    assert_eq!(result["execution_mode"], "recorded_replay");
    assert_eq!(result["evidence_class"], "historical_scientific_replay");
    assert_eq!(result["prospective_metrics_eligible"], false);
    assert_eq!(result["complete_exposure"], false);
    let mut motion = 0;
    for row in rows(&output.join("segment-00000000.jsonl"), &["delivery"])? {
        let row: Value = serde_json::from_str(&row)?;
        assert_eq!(row["normalization"]["evidence_class"], "prospective");
        for product in row["products"].as_array().ok_or("native products")? {
            if product["product_kind"] == "station_ground_motion" {
                assert_eq!(
                    product["payload"]["evidence_class"],
                    "historical_scientific_replay"
                );
                assert_eq!(
                    product["payload"]["original_input_evidence_classes"],
                    json!(vec!["prospective"; 3])
                );
                motion += 1;
            }
        }
    }
    assert!(motion > 0);
    Ok(())
}

#[test]
#[ignore = "separate signed test receiver: set EEW_TEST_SHADOW_RECEIVER to an eewctl binary built from this source"]
fn signed_receiver_observes_original_issue_update_cancel_and_expiry() -> Result<(), Box<dyn Error>>
{
    let bin = std::env::var_os("EEW_TEST_SHADOW_RECEIVER").ok_or("missing receiver binary")?;
    recorded_direct_case(Some(Path::new(&bin)))
}

fn recorded_direct_configuration(root: &Path) -> Result<(PathBuf, String), Box<dyn Error>> {
    let cfg = root.join("direct-config.json");
    let contents = serde_json::to_vec_pretty(&json!({
        "grid":{"grid_id":"authored-observed-grid","crs":"EPSG:4326",
                "min_latitude_deg":33.95,"max_latitude_deg":34.05,"min_longitude_deg":-118.05,
                "max_longitude_deg":-117.95,"rows":3,"columns":3},
        "radius_km":25.0,"decay_exponent":1.0,"extrapolation_radius_km":12.0,
        "maximum_data_age_nanos":30_000_000_000_u64
    }))?;
    fs::write(&cfg, &contents)?;
    Ok((cfg, format!("{:x}", Sha256::digest(&contents))))
}

fn recorded_policy_selection(root: &Path, name: &str, lease: u64) -> Result<Value, Box<dyn Error>> {
    use eew_protocol::{MONITORED_SITE_STATE_SCHEMA, ProtocolTimestamp};

    let time = ProtocolTimestamp::from_utc(clock(0)?.utc.utc());
    let config = serde_json::to_vec(&json!({
        "site":{
            "schema_version":MONITORED_SITE_STATE_SCHEMA, "site_id":"authored.target", "revision":1,
            "label":"Private authored target", "latitude_degrees":34.0, "longitude_degrees":-118.0,
            "horizontal_uncertainty_metres":0.0, "location_source":"manual", "acquired_utc":time,
            "persistence":"session_only", "privacy":"private_local_exact", "active":true,
            "local_decision_profile_id":"authored.peak", "created_utc":time, "updated_utc":time,
        },
        "policy":{"profiles":[{
            "policy_id":"authored.peak", "policy_class":"human", "measure":"pga",
            "rule":{"kind":"observed_finite_window"},
            "levels":[{"ordinal":1,"issue_score":0.000001,"retain_score":0.0000008}],
            "maximum_lease_nanos":lease,
        }]},
        "evidence_class":"synthetic_fault_injection",
    }))?;
    let path = root.join(format!("{name}-config.json"));
    fs::write(&path, &config)?;
    Ok(json!({
        "path":path, "sha256":format!("{:x}", Sha256::digest(&config)),
        "authority":"authored.regional.policy",
    }))
}

fn check_original_receipt_policy(root: &Path, segment: &Value) -> Result<(), Box<dyn Error>> {
    let (direct, direct_sha256) = recorded_direct_configuration(root)?;
    let mut policy = recorded_policy_selection(root, "original-receipt-policy", 3_000_000_000)?;
    policy["clock_basis"] = json!("original_receipt");
    let run = &segment["observed_loss_journal"];
    let result_path = run["result"].as_str().ok_or("pinned run result")?;
    let stopped: Value = serde_json::from_slice(&fs::read(result_path)?)?;
    let original_finish = stopped["completed_at"].clone();
    let run_case = |name: &str, segment: &Value, finish: Value| -> Result<Value, Box<dyn Error>> {
        let path = root.join(format!("{name}.jsonl"));
        index(
            &path,
            &[
                segment.clone(),
                json!({"record_type":"finish","processing_clock":finish}),
            ],
            1,
            64 * 1024 * 1024,
        )?;
        let original = fs::read_to_string(&path)?;
        let (header, tail) = original.split_once('\n').ok_or("index header")?;
        let mut header: Value = serde_json::from_str(header)?;
        header["native_station_motion"] = json!({"authority":"authored.recorded.regional.motion"});
        header["native_direct_motion"] = json!({
            "path":direct, "sha256":direct_sha256, "authority":"authored.recorded.direct",
            "maximum_cell_comparisons":100_000,
        });
        header["native_observed_policy"] = policy.clone();
        fs::write(&path, format!("{header}\n{tail}"))?;
        Ok(run_series(&path, &root.join(name), producer()?)?)
    };

    let accepted = run_case("original", segment, original_finish.clone())?;
    assert_eq!(accepted["deliveries"], 18);
    assert_eq!(accepted["refused"], 0);
    let declaration = &accepted["native_observed_policy"]["declaration"];
    assert_eq!(declaration["clock_basis"], "original_receipt");
    assert_eq!(declaration["original_run_result_sha256"], run["sha256"]);
    assert_eq!(
        accepted["native_observed_policy"]["warning_capability"],
        false
    );
    let journal = root.join("original/segment-00000000.jsonl");
    let deliveries: Vec<Value> = rows(&journal, &["delivery"])?
        .iter()
        .map(|line| serde_json::from_str(line))
        .collect::<Result<_, _>>()?;
    assert_eq!(deliveries.len(), 18);
    for delivery in deliveries {
        assert_eq!(
            delivery["processing_clock"]["utc"],
            delivery["normalization"]["transport_arrival_utc"],
        );
        assert_eq!(
            delivery["processing_clock"]["monotonic"],
            delivery["normalization"]["transport_arrival_monotonic"],
        );
    }

    let losses = rows(&journal, &["connection_loss"])?;
    assert_eq!(losses.len(), 2);
    for (line, expected) in losses.iter().zip([63, 96]) {
        let loss: Value = serde_json::from_str(line)?;
        assert_eq!(loss["boundary_basis"], "original_host_loss_observation");
        assert_eq!(
            loss["processing_clock"],
            serde_json::to_value(clock(expected)?)?
        );
    }
    let finished = rows(
        &root.join("original/finalization.jsonl"),
        &["station_finished"],
    )?;
    assert_eq!(finished.len(), 2);
    for line in finished {
        let row: Value = serde_json::from_str(&line)?;
        assert_eq!(row["processing_clock"], original_finish);
    }

    let mut no_loss = segment.clone();
    no_loss
        .as_object_mut()
        .ok_or("segment")?
        .remove("observed_loss_journal");
    let mut no_epoch = segment.clone();
    no_epoch
        .as_object_mut()
        .ok_or("segment")?
        .remove("closed_capture_epochs");
    let mut authored = segment.clone();
    authored["clock_advances"] = json!([{"after_delivery_count":1,"processing_clock":clock(11)?}]);
    let mut skew = original_finish.clone();
    skew["utc"] = json!(clock(101)?.utc);

    let descriptor_path = segment["path"].as_str().ok_or("pinned descriptor path")?;
    let mut descriptor: Value = serde_json::from_slice(&fs::read(descriptor_path)?)?;
    descriptor["deliveries"][0]["processing_clock"]["utc"] = json!(clock(11)?.utc);
    let altered = pin(&root.join("altered-receipt.json"), &descriptor)?;
    let mut wrong_receipt = segment.clone();
    wrong_receipt["path"] = altered["path"].clone();
    wrong_receipt["sha256"] = altered["sha256"].clone();

    for (name, input, finish, reason) in [
        (
            "no-loss-pin",
            &no_loss,
            original_finish.clone(),
            "requires a verified observed loss journal in every segment",
        ),
        (
            "no-capture-pins",
            &no_epoch,
            original_finish.clone(),
            "observed loss journal requires closed capture epoch pins",
        ),
        (
            "authored-advance",
            &authored,
            original_finish.clone(),
            "cannot use authored loss, replacement or clock advances",
        ),
        (
            "wrong-receipt",
            &wrong_receipt,
            original_finish,
            "requires the original receipt reading for every delivery",
        ),
        (
            "wrong-finish",
            segment,
            skew,
            "finish must match the stopped run clock",
        ),
    ] {
        let error = run_case(name, input, finish)
            .err()
            .ok_or("invalid original receipt case was accepted")?;
        assert!(format!("{error:#}").contains(reason), "{name}: {error:#}");
        assert!(!root.join(name).join("finalization.jsonl").exists());
    }
    Ok(())
}

fn recorded_direct_case(receiver: Option<&Path>) -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let mut first = fixture(root, 24)?;
    let all = first["deliveries"].as_array().ok_or("deliveries")?.clone();
    first["deliveries"] = json!(&all[..63]);
    let mut second = first.clone();
    second["deliveries"] = json!(&all[63..]);
    let one = pin(&root.join("before.json"), &first)?;
    let mut two = pin(&root.join("after.json"), &second)?;
    two["lost_connections"] = json!(["a"]);
    let plain_index = root.join("plain.jsonl");
    let finish = json!({"record_type":"finish","processing_clock":second["finish_clock"]});
    index(&plain_index, &[one, two, finish], 2, 16_777_216)?;
    let motion_index = root.join("motion.jsonl");
    select_motion(&plain_index, &motion_index)?;

    let (cfg, sha) = recorded_direct_configuration(root)?;
    let selected = |base: &Path, path: &Path, limit: u64| -> Result<(), Box<dyn Error>> {
        let original = fs::read_to_string(base)?;
        let (header, tail) = original.split_once('\n').ok_or("index header")?;
        let mut header: Value = serde_json::from_str(header)?;
        header["native_direct_motion"] = json!({
            "path":cfg,"sha256":sha,"authority":"authored.recorded.direct","maximum_cell_comparisons":limit,
        });
        fs::write(path, format!("{header}\n{tail}"))?;
        Ok(())
    };
    let invalid_index = root.join("invalid.jsonl");
    selected(&plain_index, &invalid_index, 100_000)?;
    let invalid = root.join("invalid");
    let refused = run_series(&invalid_index, &invalid, producer()?)
        .err()
        .ok_or("a direct projection without original motion must be refused")?;
    assert!(
        refused
            .to_string()
            .contains("requires selected station motion")
    );
    assert!(!invalid.exists());

    let output = root.join("base");
    let base = run_series(&motion_index, &output, producer()?)?;
    let first_data = "segment-00000000.jsonl";
    let later_data = "segment-00000001.jsonl";
    for (name, maximum, pressure) in [("complete", 100_000, false), ("pressured", 180, true)] {
        let path = root.join(format!("{name}.jsonl"));
        selected(&motion_index, &path, maximum)?;
        let observed = root.join(name);
        let result = run_series(&path, &observed, producer()?)?;
        assert_eq!(result["stations"], base["stations"]);
        assert_eq!(result["cursors"], base["cursors"]);
        for file in [first_data, later_data, "finalization.jsonl"] {
            let kinds = ["delivery", "connection_loss", "station_finished"];
            assert_eq!(
                rows(&output.join(file), &kinds)?,
                rows(&observed.join(file), &kinds)?
            );
        }
        let summary = &result["native_direct_motion"];
        assert_eq!(summary["declaration"]["original_config_sha256"], sha);
        assert_eq!(summary["declaration"]["maximum_cell_comparisons"], maximum);
        assert!(
            summary["processing"]["pga_supported_cells"]
                .as_u64()
                .is_some_and(|n| n > 0),
            "{summary:#}"
        );
        let kinds = ["connection_loss", "native_direct_motion_update", "delivery"];
        let first = rows(&observed.join(first_data), &kinds)?;
        let later = rows(&observed.join(later_data), &kinds)?;
        let mut heads = std::collections::BTreeMap::new();
        let mut failures = 0;
        let mut saw_loss = false;
        for row in first.into_iter().chain(later) {
            let row: Value = serde_json::from_str(&row)?;
            if row["record_type"] == "connection_loss" {
                saw_loss = true;
            }
            if row["record_type"] != "native_direct_motion_update" {
                continue;
            }
            let failure = row["projection_failure"].as_str();
            failures += usize::from(failure.is_some());
            assert!(failure.is_none() || !saw_loss);
            for item in row["products"].as_array().ok_or("direct products")? {
                let product: eew_protocol::ProductEnvelope = serde_json::from_value(item.clone())?;
                product.validate()?;
                assert_eq!(
                    product.product_kind,
                    eew_protocol::ProductKind::GroundMotionGrid
                );
                assert_eq!(product.payload["warning_capability"], false);
                if product.lifecycle.is_current() {
                    assert!(failure.is_none());
                    heads.insert(product.product_id, product.revision);
                } else {
                    assert!(
                        product.revision
                            > heads
                                .remove(&product.product_id)
                                .ok_or("original direct head")?
                    );
                }
            }
            if failure.is_some() {
                assert!(heads.is_empty());
            }
        }
        assert_eq!(failures, usize::from(pressure));
        if pressure {
            assert_eq!(summary["failure"], "run comparison capacity");
        } else {
            assert!(summary["failure"].is_null());
            let aftermath = rows(&observed.join(later_data), &kinds)?;
            let loss: Value = serde_json::from_str(&aftermath[0])?;
            let terminal: Value = serde_json::from_str(&aftermath[1])?;
            assert_eq!(loss["record_type"], "connection_loss");
            assert_eq!(terminal["record_type"], "native_direct_motion_update");
            assert_eq!(terminal["processing_clock"], loss["processing_clock"]);
            assert!(terminal["products"].as_array().is_some_and(|products| {
                !products.is_empty()
                    && products
                        .iter()
                        .all(|product| product["lifecycle"] == "expired")
            }));
        }
    }
    check_recorded_observed_policy(root, receiver)?;
    Ok(())
}

fn check_recorded_observed_policy(
    root: &Path,
    receiver: Option<&Path>,
) -> Result<(), Box<dyn Error>> {
    use eew_backend::site::policy::{
        EVALUATIONS_SCHEMA, EvaluationHistory, PREVIEW_SCHEMA, PolicyPreview,
    };
    use eew_core::{DecisionAction, DecisionLifecycleState};
    use eew_protocol::{ProductEnvelope, ProductKind};

    let original = fs::read_to_string(root.join("complete.jsonl"))?;
    let (header, tail) = original.split_once('\n').ok_or("index header")?;
    for (name, lease) in [
        ("policy-loss", 3_000_000_000_u64),
        ("policy-expiry", 100_000_000),
    ] {
        let mut header: Value = serde_json::from_str(header)?;
        header["native_observed_policy"] = recorded_policy_selection(root, name, lease)?;
        let index = root.join(format!("{name}.jsonl"));
        let explicit_advance = name == "policy-expiry";
        let mut part_bytes = None;
        if explicit_advance {
            let (first, rest) = tail.split_once('\n').ok_or("first segment")?;
            let mut first: Value = serde_json::from_str(first)?;
            first["clock_advances"] = json!([{
                "after_delivery_count":63, "processing_clock":clock(20_200_000_010)?,
            }]);
            let legacy = root.join("legacy-expiry.jsonl");
            fs::write(&legacy, format!("{header}\n{first}\n{rest}"))?;
            let legacy_output = root.join("legacy-expiry");
            run_series(&legacy, &legacy_output, producer()?)?;
            let mut longest = 0;
            for file in ["segment-00000000.jsonl", "segment-00000001.jsonl"] {
                let text = fs::read_to_string(legacy_output.join(file))?;
                longest = longest.max(text.lines().map(str::len).max().ok_or("empty segment")?);
            }
            let maximum_file_bytes = longest + 1024;
            part_bytes = Some(maximum_file_bytes);
            header["segment_output_parts"] =
                json!({"maximum_files":64, "maximum_file_bytes":maximum_file_bytes});
            fs::write(&index, format!("{header}\n{first}\n{rest}"))?;
        } else {
            fs::write(&index, format!("{header}\n{tail}"))?;
        }
        let out = root.join(name);
        let result = run_series(&index, &out, producer()?)?;
        let mut names = fs::read_dir(&out)?
            .map(|entry| {
                entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| std::io::Error::other("journal name"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        names.sort();
        assert_eq!(names.remove(0), "finalization.jsonl");
        if let Some(maximum_file_bytes) = part_bytes {
            assert!(names.len() > 2);
            let hashes = names
                .iter()
                .map(|name| {
                    let bytes = fs::read(out.join(name))?;
                    assert!(bytes.len() <= maximum_file_bytes && bytes.ends_with(b"\n"));
                    Ok(format!("{:x}", Sha256::digest(bytes)))
                })
                .collect::<Result<Vec<_>, std::io::Error>>()?;
            assert_eq!(result["segment_output_part_sha256"], json!(hashes));
            assert_eq!(result["segments"], 2);
        } else {
            assert_eq!(names, ["segment-00000000.jsonl", "segment-00000001.jsonl"]);
        }
        names.push("finalization.jsonl".into());
        let files = names.iter().map(String::as_str).collect::<Vec<_>>();
        if explicit_advance {
            let payload_rows =
                |path: &Path, files: &[&str]| -> Result<Vec<String>, Box<dyn Error>> {
                    let mut result = Vec::new();
                    for file in files {
                        let text = fs::read_to_string(path.join(file))?;
                        for line in text.lines() {
                            let row: Value = serde_json::from_str(line)?;
                            if row["record_type"] != "segment_header"
                                && row["record_type"] != "finalization"
                            {
                                result.push(line.to_owned());
                            }
                        }
                    }
                    Ok(result)
                };
            assert_eq!(
                payload_rows(&out, &files)?,
                payload_rows(
                    &root.join("legacy-expiry"),
                    &[
                        "segment-00000000.jsonl",
                        "segment-00000001.jsonl",
                        "finalization.jsonl",
                    ]
                )?,
            );
        }
        if let Some(receiver) = receiver {
            recorded_policy_receiver::check(
                receiver,
                &out,
                &files,
                if name == "policy-loss" {
                    "cancel"
                } else {
                    "expire"
                },
            )?;
        }

        assert_eq!(
            result["native_observed_policy"]["warning_capability"],
            false
        );

        let mut final_preview = None;
        let mut withdrawal = None;
        let mut advanced_expiry = false;
        let mut loss = None;
        let mut advance = None;
        for file in files {
            let unchanged = [
                "delivery",
                "connection_loss",
                "native_direct_motion_update",
                "station_finished",
            ];
            if !explicit_advance {
                assert_eq!(
                    rows(&root.join("complete").join(file), &unchanged)?,
                    rows(&out.join(file), &unchanged)?,
                );
            }
            for row in rows(
                &out.join(file),
                &[
                    "connection_loss",
                    "native_observed_policy_update",
                    "delivery",
                    "clock_advanced",
                ],
            )? {
                let row: Value = serde_json::from_str(&row)?;
                if row["record_type"] == "connection_loss" {
                    loss = Some(row["processing_clock"].clone());
                }
                if row["record_type"] == "delivery" {
                    loss = None;
                    advance = None;
                }
                if row["record_type"] == "clock_advanced" {
                    advance = Some(row["processing_clock"].clone());
                }
                if row["record_type"] != "native_observed_policy_update" {
                    continue;
                }
                let products: Vec<ProductEnvelope> =
                    serde_json::from_value(row["products"].clone())?;
                let preview = products
                    .iter()
                    .find(|p| p.payload_schema_version == PREVIEW_SCHEMA)
                    .ok_or("policy preview")?;
                assert_eq!(preview.product_kind, ProductKind::ExperimentalDecision);
                let preview: PolicyPreview = serde_json::from_value(preview.payload.clone())?;
                let custody = products
                    .iter()
                    .find(|p| p.payload_schema_version == EVALUATIONS_SCHEMA)
                    .ok_or("policy evaluation custody")?;
                let custody = EvaluationHistory::from_envelope(custody, &preview)?;
                assert!(custody.missing_evaluation_sha256.is_empty());
                assert!(!preview.warning_capability && !preview.protective_action_capability);
                assert!(
                    preview.rows.iter().all(|r| r.evaluation.parent_schema
                        == eew_backend::live_station::nowcast::SCHEMA)
                );
                if loss.as_ref() == Some(&row["processing_clock"]) {
                    withdrawal = preview
                        .history
                        .last()
                        .filter(|r| {
                            r.action == DecisionAction::Cancel
                                && r.generated_at_monotonic.nanos()
                                    == preview.evaluated_replay_nanos
                        })
                        .cloned();
                }
                if advance.as_ref() == Some(&row["processing_clock"]) {
                    advanced_expiry |= preview.history.last().is_some_and(|revision| {
                        revision.action == DecisionAction::Expire
                            && revision.generated_at_monotonic.nanos() == 20_100_000_010
                    });
                }
                final_preview = Some(preview);
            }
        }
        let preview = final_preview.ok_or("policy finalization")?;
        let owner = preview.recorded_owner()?.ok_or("policy owner")?;
        assert!(
            owner
                .records()
                .all(|r| r.state != DecisionLifecycleState::Active)
        );
        let issued = preview
            .history
            .iter()
            .find(|r| r.action == DecisionAction::Issue)
            .ok_or("positive observed-motion issue")?;
        assert!(issued.basis.event_refs.is_empty());
        assert_eq!(issued.basis.evidence_refs.len(), 2);
        if name == "policy-loss" {
            assert!(
                preview
                    .history
                    .iter()
                    .any(|r| r.action == DecisionAction::Update)
            );
            assert!(
                withdrawal.is_some(),
                "loss must close the current decision before later raw"
            );
        } else {
            let expired = preview
                .history
                .iter()
                .find(|r| r.action == DecisionAction::Expire)
                .ok_or("short lease expiry")?;
            assert_eq!(expired.generated_at_monotonic, issued.expires_at_monotonic);
            assert_eq!(expired.identity.decision_id, issued.identity.decision_id);
            assert!(
                advanced_expiry,
                "clock advance must expose expiry before any later raw"
            );
        }
    }
    Ok(())
}

fn recorded_source_loss_inputs(root: &Path) -> Result<(PathBuf, Value), Box<dyn Error>> {
    let mut first = fixture(root, 29)?;
    let raw = Arc::new(FilesystemCaptureStorage::open_existing(root.join("raw"))?);
    first["connections"] = json!([connection_json("a", raw.root())]);
    first["stations"] = json!(
        STATIONS
            .iter()
            .map(|station| json!({"network":"XF","station":station,"selected_connection":"a"}))
            .collect::<Vec<_>>()
    );
    let mut all = first["deliveries"]
        .as_array()
        .ok_or("first station deliveries")?
        .clone();
    for station in &STATIONS[1..] {
        all.extend(station_deliveries(&raw, "a", station, 0..29, 0)?);
    }
    all.sort_by_key(delivery_clock);
    let cut = all.partition_point(|delivery| {
        delivery_clock(delivery).is_some_and(|clock| clock < 25_000_000_000)
    });
    first["deliveries"] = json!(&all[..cut]);
    let mut second = first.clone();
    second["deliveries"] = json!(&all[cut..]);
    let one = pin(&root.join("before-loss.json"), &first)?;
    let mut two = pin(&root.join("after-loss.json"), &second)?;
    two["lost_connections"] = json!(["a"]);
    let terminal = json!({"record_type":"finish","processing_clock":second["finish_clock"]});
    let plain = root.join("plain.jsonl");
    index(&plain, &[one, two, terminal], 2, 32 * 1024 * 1024)?;
    Ok((plain, first))
}

fn revalidated_recorded_source_config() -> Value {
    let mut config = source_config();
    config["source"]["fitting"]["additional_depths_km"] = json!([5.0, 20.0]);
    config["source"]["fitting"]["search_strategy"] = json!("revalidate_previous_fits_v1");
    config
}

fn limited_recorded_source_index(root: &Path, plain: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let mut limited_config = source_config();
    limited_config["source"]["maximum_total_evaluations"] = json!(1);
    let limited_source = root.join("limited-source.json");
    let limited_bytes = serde_json::to_vec(&limited_config)?;
    fs::write(&limited_source, &limited_bytes)?;
    let limited_index = root.join("limited.jsonl");
    write_source_index(
        plain,
        &limited_index,
        &limited_source,
        &format!("{:x}", Sha256::digest(&limited_bytes)),
        None,
    )?;
    Ok(limited_index)
}

#[test]
fn recorded_native_source_uses_original_picks_and_withdraws_at_the_declared_loss()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let (plain, _before_loss) = recorded_source_loss_inputs(root)?;

    let source_ref = root.join("original-source.json");
    let declared_source = revalidated_recorded_source_config();
    let source_bytes = serde_json::to_vec_pretty(&declared_source)?;
    fs::write(&source_ref, &source_bytes)?;
    let sha = format!("{:x}", Sha256::digest(&source_bytes));
    let source_index = root.join("with-source.jsonl");
    write_source_index(&plain, &source_index, &source_ref, &sha, None)?;
    let invalid = root.join("invalid-source.jsonl");
    write_source_index(&plain, &invalid, &source_ref, &"0".repeat(64), None)?;
    let invalid_output = root.join("invalid");
    let refusal = run_series(&invalid, &invalid_output, producer()?)
        .expect_err("mismatched original configuration cannot initialize source work");
    assert!(refusal.to_string().contains("configuration SHA-256"));
    assert!(!invalid_output.exists());

    let plain_output = root.join("plain");
    let source_output = root.join("selected");
    let base = run_series(&plain, &plain_output, producer()?)?;
    let result = run_series(&source_index, &source_output, producer()?)?;
    let rolling_index = root.join("with-regional-source.jsonl");
    write_source_index(
        &plain,
        &rolling_index,
        &source_ref,
        &sha,
        Some("regional_observation_window"),
    )?;
    let rolling_output = root.join("regional-source");
    let rolling = run_series(&rolling_index, &rolling_output, producer()?)?;
    let rolling_header: Value = serde_json::from_str(
        &rows(
            &rolling_output.join("segment-00000000.jsonl"),
            &["segment_header"],
        )?[0],
    )?;
    assert_eq!(
        rolling_header["native_source"]["work_budget"],
        "regional_observation_window"
    );
    assert_eq!(rolling["stations"], base["stations"]);
    assert_eq!(rolling["cursors"], base["cursors"]);
    assert_eq!(rolling["native_source"]["original_config_sha256"], sha);
    assert_ne!(
        rolling["native_source"]["configuration_sha256"],
        result["native_source"]["configuration_sha256"]
    );
    assert_eq!(
        rolling["native_source"]["source"]["births"],
        result["native_source"]["source"]["births"]
    );
    assert_eq!(rolling["native_source"]["active_hypotheses"], 0);
    let limited_index = limited_recorded_source_index(root, &plain)?;
    let limited_output = root.join("limited");
    let limited = run_series(&limited_index, &limited_output, producer()?)?;
    assert_eq!(limited["native_source"]["source"]["enabled"], false);
    assert_eq!(
        limited["native_source"]["onsets"]["scientific_path_available"],
        false
    );
    assert_eq!(limited["stations"], base["stations"]);
    assert_eq!(limited["cursors"], base["cursors"]);
    assert!(base.get("native_source").is_none());
    assert_eq!(result["stations"], base["stations"]);
    assert_eq!(result["cursors"], base["cursors"]);
    let science = &result["native_source"];
    assert_eq!(science["original_config_sha256"], sha);
    assert_eq!(
        science["config"]["source"]["fitting"]["additional_depths_km"],
        json!([5.0, 20.0])
    );
    assert_eq!(
        science["config"]["source"]["fitting"]["search_strategy"],
        "revalidate_previous_fits_v1"
    );
    assert!(
        science["source"]["qualification"]
            .as_str()
            .is_some_and(|text| {
                text.contains("bounded discrete depth search with uncalibrated depth")
            })
    );
    assert_eq!(science["registered_epochs"], 18);
    assert!(
        science["onsets"]["picks_observed"]
            .as_u64()
            .is_some_and(|count| count >= 4),
        "{science:#}"
    );
    assert!(
        science["source"]["births"]
            .as_u64()
            .is_some_and(|count| count > 0),
        "{science:#}"
    );
    assert_eq!(science["active_hypotheses"], 0);

    for name in [
        "segment-00000000.jsonl",
        "segment-00000001.jsonl",
        "finalization.jsonl",
    ] {
        let kinds = ["delivery", "station_finished", "metadata_group_retired"];
        assert_eq!(
            rows(&plain_output.join(name), &kinds)?,
            rows(&source_output.join(name), &kinds)?
        );
        assert_eq!(
            rows(&plain_output.join(name), &kinds)?,
            rows(&limited_output.join(name), &kinds)?
        );
    }
    let active = rows(
        &source_output.join("segment-00000000.jsonl"),
        &["native_source_update"],
    )?
    .iter()
    .map(|row| serde_json::from_str::<Value>(row))
    .collect::<Result<Vec<_>, _>>()?;
    let outputs = active
        .iter()
        .filter_map(|row| row["products"].as_array())
        .flatten()
        .collect::<Vec<_>>();
    assert!(
        outputs
            .iter()
            .any(|item| item["product_kind"] == "source_revision"
                && item["lifecycle"] == "active"
                && item["payload"]["qualification"]
                    .as_str()
                    .is_some_and(|text| {
                        text.contains("bounded discrete depth search with uncalibrated depth")
                    })),
        "{active:#?}"
    );
    let mut heads = std::collections::BTreeMap::new();
    for item in outputs {
        let product: eew_protocol::ProductEnvelope = serde_json::from_value(item.clone())?;
        product.validate()?;
        if product.lifecycle.is_current() {
            heads.insert(product.product_id, product.revision);
        } else {
            heads.remove(&product.product_id);
        }
    }
    let after = rows(
        &source_output.join("segment-00000001.jsonl"),
        &["connection_loss", "native_source_update", "delivery"],
    )?;
    let loss_row: Value = serde_json::from_str(&after[0])?;
    let update: Value = serde_json::from_str(&after[1])?;
    assert_eq!(loss_row["record_type"], "connection_loss");
    assert_eq!(update["record_type"], "native_source_update");
    assert_eq!(update["withdrawal_trigger"], "selected_connection_loss");
    assert_eq!(update["withdrawal_stations"], loss_row["affected_stations"]);
    let affected = update["withdrawal_stations"]
        .as_array()
        .ok_or("source loss stations")?;
    assert!(!affected.is_empty());
    assert_eq!(update["processing_clock"], loss_row["processing_clock"]);
    assert!(update["products"].as_array().is_some_and(|products| {
        !products.is_empty()
            && products
                .iter()
                .all(|item| item["lifecycle"] == "expired" || item["lifecycle"] == "cancelled")
    }));
    assert_eq!(update["warning_capability"], false);
    for body in update["products"]
        .as_array()
        .ok_or("withdrawn source products")?
    {
        let product: eew_protocol::ProductEnvelope = serde_json::from_value(body.clone())?;
        product.validate()?;
        if product.product_kind == eew_protocol::ProductKind::EventHypothesis
            && product.lifecycle == eew_protocol::Lifecycle::Cancelled
        {
            assert!(
                product.payload["input_provenance"]
                    .as_array()
                    .is_some_and(|inputs| {
                        inputs.iter().any(|input| {
                            affected.iter().any(|station| {
                                input["stream"]["network"] == station["network"]
                                    && input["stream"]["station"] == station["station"]
                            })
                        })
                    })
            );
        }
        assert!(
            product.revision
                > heads
                    .remove(&product.product_id)
                    .ok_or("missing original source head")?
        );
    }
    assert!(heads.is_empty());
    let failures = rows(
        &limited_output.join("segment-00000000.jsonl"),
        &["native_source_update"],
    )?;
    assert!(
        failures
            .iter()
            .map(|row| serde_json::from_str::<Value>(row))
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .any(|row| row["source_failure"]
                .as_str()
                .is_some_and(|error| error.contains("capacity")))
    );
    Ok(())
}

#[test]
fn recorded_source_work_limits_preserve_motion_and_resume_at_declared_clock()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let (plain, first) = recorded_source_loss_inputs(root)?;
    let limited_index = limited_recorded_source_index(root, &plain)?;
    let motion_index = root.join("motion-only.jsonl");
    let combined_index = root.join("motion-and-limited-source.jsonl");
    select_motion(&plain, &motion_index)?;
    select_motion(&limited_index, &combined_index)?;
    let motion_output = root.join("motion-only");
    let combined_output = root.join("motion-and-limited-source");
    let motion = run_series(&motion_index, &motion_output, producer()?)?;
    let combined = run_series(&combined_index, &combined_output, producer()?)?;
    assert_eq!(combined["native_source"]["source"]["enabled"], false);
    assert_eq!(motion["stations"], combined["stations"]);
    assert!(
        motion["stations"].as_array().is_some_and(|stations| {
            stations.iter().all(|station| {
                station["motion"]["pga_available"]
                    .as_u64()
                    .is_some_and(|n| n > 0)
                    && station["motion"].get("failure").is_none()
            })
        }),
        "{:#}",
        motion["stations"]
    );
    for name in [
        "segment-00000000.jsonl",
        "segment-00000001.jsonl",
        "finalization.jsonl",
    ] {
        let kinds = [
            "delivery",
            "connection_loss",
            "station_advanced",
            "station_finished",
        ];
        assert_eq!(
            rows(&motion_output.join(name), &kinds)?,
            rows(&combined_output.join(name), &kinds)?
        );
    }
    let boundary = rows(
        &combined_output.join("segment-00000001.jsonl"),
        &["connection_loss", "delivery"],
    )?;
    let loss: Value = serde_json::from_str(&boundary[0])?;
    assert_eq!(loss["record_type"], "connection_loss");
    let products = loss["terminal_motion_products"]
        .as_array()
        .ok_or("motion withdrawals")?;
    assert!(!products.is_empty());
    for body in products {
        let product: eew_protocol::ProductEnvelope = serde_json::from_value(body.clone())?;
        product.validate()?;
        assert_eq!(
            product.product_kind,
            eew_protocol::ProductKind::StationGroundMotion
        );
        assert!(!product.lifecycle.is_current());
    }
    let mut declared_source = revalidated_recorded_source_config();
    declared_source["source"]["maximum_updates"] = json!(1);
    let budget_config = root.join("bounded-source.json");
    let budget_bytes = serde_json::to_vec(&declared_source)?;
    fs::write(&budget_config, &budget_bytes)?;
    let mut bounded_segment = first;
    bounded_segment["finish_clock"] = json!(clock(61_000_000_000)?);
    let advance = clock(60_000_000_000)?;
    let deliveries = bounded_segment["deliveries"]
        .as_array()
        .ok_or("deliveries")?
        .len();
    let mut bounded_input = pin(&root.join("bounded-segment.json"), &bounded_segment)?;
    bounded_input["clock_advances"] = json!([{
        "after_delivery_count": deliveries,
        "processing_clock": advance,
    }]);
    let controls = [
        bounded_input,
        json!({"record_type": "finish", "processing_clock": bounded_segment["finish_clock"]}),
    ];
    let bounded_index = root.join("bounded.jsonl");
    index(&bounded_index, &controls, 1, 32 * 1024 * 1024)?;
    let recovery_index = root.join("bounded-with-source.jsonl");
    write_source_index(
        &bounded_index,
        &recovery_index,
        &budget_config,
        &format!("{:x}", Sha256::digest(&budget_bytes)),
        Some("regional_observation_window"),
    )?;
    let recovery_output = root.join("bounded-source");
    let recovery = run_series(&recovery_index, &recovery_output, producer()?)?;
    let mut transitions = Vec::new();
    for row in rows(
        &recovery_output.join("segment-00000000.jsonl"),
        &["native_source_update"],
    )? {
        let row: Value = serde_json::from_str(&row)?;
        assert!(row["source_failure"].is_null(), "{row:#}");
        if row.get("source_fit_work").is_some() {
            transitions.push(row);
        }
    }
    assert_eq!(transitions.len(), 2, "{transitions:#?}");
    assert_eq!(transitions[0]["source_fit_work"]["state"], "deferred");
    assert_eq!(transitions[0]["source_fit_work"]["limit"], "updates");
    assert_eq!(transitions[1]["source_fit_work"]["state"], "resumed");
    assert_eq!(transitions[1]["processing_clock"], json!(advance));
    assert_eq!(transitions[1]["after_delivery_count"], deliveries);
    assert_eq!(recovery["deliveries"], deliveries);
    assert_eq!(
        recovery["native_source"]["onsets"]["scientific_path_available"],
        true
    );
    Ok(())
}

#[test]
fn declared_triplet_keeps_auxiliary_channels_out_of_the_motion_owner() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let root = temp.path();
    let mut descriptor = fixture(root, 24)?;
    let storage = Arc::new(FilesystemCaptureStorage::new(root.join("raw"))?);
    let station = STATIONS[0];
    let auxiliary_channels = [
        "HHA", "HHB", "HHC", "HHD", "HHF", "HHG", "HHH", "HHI", "HHJ", "HHK", "HHL", "HHM", "HHO",
        "HHP",
    ];
    let xml_path = PathBuf::from(
        descriptor["metadata"][0]["path"]
            .as_str()
            .ok_or("metadata")?,
    );
    let xml = fs::read_to_string(&xml_path)?;
    let (prefix, channels) = xml
        .split_once("<Channel code=\"HHZ\"")
        .ok_or("vertical channel")?;
    let (vertical, remaining) = channels
        .split_once("</Channel>")
        .ok_or("vertical channel end")?;
    let mut xml = format!("{prefix}<Channel code=\"HHZ\"{vertical}</Channel>");
    let mut auxiliary = Vec::new();
    let selectors = descriptor["connections"][0]["subscriptions"][0]["selectors"]
        .as_array_mut()
        .ok_or("selectors")?;
    for (index, channel) in auxiliary_channels.into_iter().enumerate() {
        xml.push_str(&format!("<Channel code=\"{channel}\"{vertical}</Channel>"));
        selectors.push(json!(format!("00_H_H_{}.3D", &channel[2..])));
        let sequence = 73 + u64::try_from(index)?;
        let original = capture(
            &storage,
            "a",
            station,
            sequence,
            frame_at(station, channel, 23, sequence, 0)?,
            "authored-recorded-series",
        )?;
        auxiliary.push(json!({
            "connection": "a",
            "manifest_file": original.receipt().manifest_file,
            "manifest_sha256": original.receipt().manifest_sha256,
            "metadata_index": 0,
            "processing_clock": clock(24_000_000_010)?,
        }));
    }
    xml.push_str(remaining);
    fs::write(xml_path, &xml)?;
    descriptor["metadata"][0]["sha256"] = json!(format!("{:x}", Sha256::digest(xml.as_bytes())));
    let mut continuation = station_deliveries(&storage, "a", station, 24..30, 14)?;
    let deliveries = descriptor["deliveries"]
        .as_array_mut()
        .ok_or("deliveries")?;
    for (index, delivery) in deliveries.iter_mut().chain(&mut continuation).enumerate() {
        let completed_record_second = u64::try_from(index / CHANNELS.len() + 1)?;
        delivery["processing_clock"] = json!(clock(completed_record_second * 1_000_000_000 + 10)?);
    }

    let mut motion = Vec::new();
    let mut frames = Vec::new();
    for (name, extra) in [
        ("triplet", &[][..]),
        ("triplet-with-auxiliary", auxiliary.as_slice()),
    ] {
        let mut input = descriptor.clone();
        input["deliveries"]
            .as_array_mut()
            .ok_or("deliveries")?
            .extend(extra.iter().chain(&continuation).cloned());
        let segment = pin(&root.join(format!("{name}.json")), &input)?;
        let index_path = root.join(format!("{name}.jsonl"));
        index(
            &index_path,
            &[
                segment,
                json!({"record_type":"finish","processing_clock": input["finish_clock"]}),
            ],
            1,
            64 * 1024 * 1024,
        )?;
        let contents = fs::read_to_string(&index_path)?;
        let (header, tail) = contents.split_once('\n').ok_or("series header")?;
        let mut header: Value = serde_json::from_str(header)?;
        header["native_station_diagnostics"] = json!(true);
        header["native_station_motion"] = json!({"authority":"authored.triplet.channel-isolation"});
        header["native_station_assembly"] = json!({
            "release":"complete_triplet_or_deadline","maximum_wait_nanos":5_000_000_000_u64,
            "triplets":[["FDSN:XF_REG01_00_H_H_Z","FDSN:XF_REG01_00_H_H_N","FDSN:XF_REG01_00_H_H_E"]]
        });
        fs::write(&index_path, format!("{header}\n{tail}"))?;
        let output = root.join(name);
        let result = run_series(&index_path, &output, producer()?)?;
        let summary = &result["stations"][0];
        assert!(summary["runtime_failure"].is_null(), "{summary}");
        assert_eq!(result["refused"], 0);
        for measure in ["pga_available", "pgv_available", "expiry_products"] {
            assert!(
                summary["motion"][measure]
                    .as_u64()
                    .is_some_and(|count| count > 0),
                "{summary}"
            );
        }
        let mut accepted_auxiliary = Vec::new();
        let mut products = Vec::new();
        let mut observed_frames = Vec::new();
        for file in ["segment-00000000.jsonl", "finalization.jsonl"] {
            for line in rows(
                &output.join(file),
                &["delivery", "station_finished", "station_frame_observed"],
            )? {
                let row: Value = serde_json::from_str(&line)?;
                if row["input_observation"]["disposition"]["disposition"]
                    == "outside_declared_triplet"
                {
                    accepted_auxiliary.push(row["capture"]["manifest_sha256"].clone());
                }
                if row["record_type"] == "station_frame_observed" {
                    observed_frames.push(row["observation"].clone());
                }
                if let Some(batch) = row["products"].as_array() {
                    products.extend(
                        batch
                            .iter()
                            .filter(|product| product["product_kind"] == "station_ground_motion")
                            .cloned(),
                    );
                }
            }
        }
        let expected: Vec<_> = extra
            .iter()
            .map(|row| row["manifest_sha256"].clone())
            .collect();
        assert_eq!(accepted_auxiliary, expected);
        motion.push(products);
        frames.push(observed_frames);
    }
    assert_eq!(motion[0], motion[1]);
    assert_eq!(frames[0], frames[1]);
    Ok(())
}

#[test]
fn declared_triplet_withdraws_current_motion_only_for_a_forward_selected_epoch_refusal()
-> Result<(), Box<dyn Error>> {
    check_selected_epoch_refusal(75)
}

#[test]
fn declared_triplet_withdraws_current_motion_at_an_explicit_sequence_reset_refusal()
-> Result<(), Box<dyn Error>> {
    check_selected_epoch_refusal(0)
}

fn check_selected_epoch_refusal(selected_refusal_sequence: u64) -> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let mut descriptor = fixture(root, 24)?;
    let station = STATIONS[0];
    let storage = Arc::new(FilesystemCaptureStorage::new(root.join("raw"))?);
    descriptor["connections"][0]["subscriptions"][0]["selectors"]
        .as_array_mut()
        .ok_or("selectors")?
        .push(json!("00_H_N_Z.3D"));

    let original = metadata("2000", "Missing selected response epoch");
    let (before, north) = original
        .split_once(r#"<Channel code="HHN""#)
        .ok_or("north channel")?;
    let (_, after) = north.split_once("</Channel>").ok_or("north end")?;
    let missing = format!("{before}{after}");
    let path = root.join("without-north.xml");
    fs::write(&path, &missing)?;
    let mut snapshot = descriptor["metadata"][0].clone();
    snapshot["path"] = json!(path);
    snapshot["sha256"] = json!(format!("{:x}", Sha256::digest(missing.as_bytes())));
    descriptor["metadata"]
        .as_array_mut()
        .ok_or("metadata snapshots")?
        .push(snapshot);

    let deliveries = descriptor["deliveries"]
        .as_array_mut()
        .ok_or("deliveries")?;
    for (index, delivery) in deliveries.iter_mut().enumerate() {
        let record_end = u64::try_from(index / CHANNELS.len() + 1)? * 1_000_000_000;
        delivery["processing_clock"] = json!(clock(record_end + 10)?);
    }
    let mut replayed = Vec::new();
    if selected_refusal_sequence == 0 {
        replayed.extend(deliveries.iter().rev().take(2).cloned());
        for (index, delivery) in replayed.iter_mut().enumerate() {
            delivery["processing_clock"] = json!(clock(24_000_000_076 + u64::try_from(index)?)?);
        }
    }
    let mut refusals = Vec::new();
    for (seconds, channel, sequence, metadata_index, cut_offset) in [
        (24, "HNZ", 73, 0, 73),
        (22, "HHN", 74, 1, 74),
        (24, "HHN", selected_refusal_sequence, 1, 75),
    ] {
        let original = capture(
            &storage,
            "a",
            station,
            sequence,
            frame_at(station, channel, seconds, sequence, 0)?,
            "authored-recorded-series",
        )?;
        let cut = clock(24_000_000_000 + cut_offset)?;
        refusals.push((original.receipt().record_id.clone(), cut));
        deliveries.push(json!({
            "connection": "a",
            "manifest_file": original.receipt().manifest_file,
            "manifest_sha256": original.receipt().manifest_sha256,
            "metadata_index": metadata_index,
            "processing_clock": cut,
        }));
    }
    deliveries.extend(replayed.iter().cloned());
    let mut continuation = station_deliveries(&storage, "a", station, 25..30, 0)?;
    for (index, delivery) in continuation.iter_mut().enumerate() {
        let record_end = 26 + u64::try_from(index / CHANNELS.len())?;
        delivery["processing_clock"] = json!(clock(record_end * 1_000_000_000 + 10)?);
    }
    deliveries.extend(continuation);
    descriptor["finish_clock"] = json!(clock(40_000_000_000)?);

    let segment = pin(&root.join("selected-epoch.json"), &descriptor)?;
    let index_path = root.join("selected-epoch.jsonl");
    index(
        &index_path,
        &[
            segment,
            json!({"record_type":"finish", "processing_clock":descriptor["finish_clock"]}),
        ],
        1,
        64 * 1024 * 1024,
    )?;
    let contents = fs::read_to_string(&index_path)?;
    let (header, tail) = contents.split_once('\n').ok_or("series header")?;
    let mut header: Value = serde_json::from_str(header)?;
    header["native_station_motion"] = json!({"authority":"authored.selected.epoch"});
    header["native_station_assembly"] = json!({
        "release":"complete_triplet_or_deadline",
        "maximum_wait_nanos":5_000_000_000_u64,
        "triplets":[["FDSN:XF_REG01_00_H_H_Z","FDSN:XF_REG01_00_H_H_N","FDSN:XF_REG01_00_H_H_E"]],
    });
    let (direct, direct_sha256) = recorded_direct_configuration(root)?;
    header["native_direct_motion"] = json!({
        "path":direct, "sha256":direct_sha256, "authority":"authored.selected.direct",
        "maximum_cell_comparisons":100_000,
    });
    header["native_observed_policy"] =
        recorded_policy_selection(root, "selected-epoch-policy", 3_000_000_000)?;
    fs::write(&index_path, format!("{header}\n{tail}"))?;

    let output = root.join("result");
    let result = run_series(&index_path, &output, producer()?)?;
    assert_eq!(result["refused"], 3);
    let retained: Vec<Value> = fs::read_to_string(output.join("segment-00000000.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let refused: Vec<_> = retained
        .iter()
        .enumerate()
        .filter(|(_, row)| row["record_type"] == "delivery_refused")
        .collect();
    assert_eq!(refused.len(), 3);
    for ((_, row), (record_id, cut)) in refused.iter().zip(&refusals) {
        assert_eq!(row["capture"]["record_id"], *record_id);
        assert_eq!(row["processing_clock"], json!(cut));
    }
    for (_, row) in &refused[..2] {
        assert!(row["terminal_motion_products"].is_null(), "{row:#}");
    }
    let (cut_index, cut) = refused[2];
    assert_eq!(cut["scope"], "declared_station_epoch_refused");
    let expected_refusal =
        format!("no StationXML epoch covers waveform FDSN:XF_{station}_00_H_H_N");
    assert!(
        cut["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains(&expected_refusal))
    );
    if selected_refusal_sequence == 0 {
        let reoffers: Vec<_> = retained[cut_index + 1..]
            .iter()
            .filter(|row| row["record_type"] == "delivery")
            .take(replayed.len())
            .collect();
        assert_eq!(reoffers.len(), 2);
        assert_eq!(result["transport_overlaps_withheld"], 2);
        assert_eq!(
            reoffers[0]["sequence"],
            json!({"kind":"duplicate","sequence":72})
        );
        assert_eq!(
            reoffers[1]["sequence"],
            json!({"kind":"reordered","highest_seen":72,"current":71})
        );
        for (row, original) in reoffers.into_iter().zip(&replayed) {
            assert_eq!(
                row["capture"]["manifest_sha256"],
                original["manifest_sha256"]
            );
            assert_eq!(row["processing_clock"], original["processing_clock"]);
            assert_eq!(row["transport_overlap_withheld"], true);
            assert!(row["products"].is_null());
        }
    }
    let prior = retained[..cut_index]
        .iter()
        .flat_map(|row| row["products"].as_array().into_iter().flatten())
        .rfind(|p| p["product_kind"] == "station_ground_motion" && p["lifecycle"] == "active")
        .ok_or_else(|| {
            format!(
                "current motion before the selected epoch refusal: {:#}",
                result["stations"]
            )
        })?;
    assert!(prior["payload"]["pgv"]["peaks"].is_object());
    let terminal = cut["terminal_motion_products"]
        .as_array()
        .and_then(|products| {
            products
                .iter()
                .find(|p| p["product_id"] == prior["product_id"])
        })
        .ok_or("selected epoch refusal did not withdraw the current station motion")?;
    assert_eq!(terminal["lifecycle"], "expired");
    assert_eq!(
        terminal["revision"].as_u64(),
        prior["revision"].as_u64().map(|value| value + 1)
    );
    assert_eq!(terminal["payload"], prior["payload"]);
    let on_cut = |kind: &str| {
        retained[cut_index + 1..]
            .iter()
            .take_while(|row| row["record_type"] != "delivery")
            .find(|row| {
                row["record_type"] == kind && row["processing_clock"] == cut["processing_clock"]
            })
    };
    let direct = on_cut("native_direct_motion_update").ok_or("same-cut grid withdrawal")?;
    assert!(
        direct["products"]
            .as_array()
            .is_some_and(|products| products.iter().any(|p| {
                p["product_kind"] == "ground_motion_grid" && p["lifecycle"] == "expired"
            })),
        "{direct:#}"
    );
    let policy = on_cut("native_observed_policy_update").ok_or("same-cut site withdrawal")?;
    let policy_products = policy["products"].as_array().ok_or("site products")?;
    assert!(
        policy_products
            .iter()
            .any(|product| product["product_kind"] == "site_impact"
                && product["payload"]["state"] == "no_current_inputs")
    );
    let preview = policy_products
        .iter()
        .find(|product| {
            product["payload_schema_version"] == eew_backend::site::policy::PREVIEW_SCHEMA
        })
        .ok_or("recorded preview")?;
    let preview: eew_backend::site::policy::PolicyPreview =
        serde_json::from_value(preview["payload"].clone())?;
    assert!(!preview.warning_capability && !preview.protective_action_capability);
    assert!(preview.history.last().is_some_and(|revision| {
        revision.action == eew_core::DecisionAction::Cancel
            && Some(revision.generated_at_monotonic.nanos())
                == cut["processing_clock"]["monotonic"].as_u64()
    }));
    let recovered = retained[cut_index + 1..]
        .iter()
        .flat_map(|row| row["products"].as_array().into_iter().flatten())
        .find(|p| {
            p["product_kind"] == "station_ground_motion"
                && p["lifecycle"] == "active"
                && p["payload"]["pgv"]["peaks"].is_object()
        })
        .ok_or_else(|| {
            format!("a fresh selected triplet did not recover physical values: {result:#}")
        })?;
    assert_ne!(recovered["product_id"], terminal["product_id"]);
    Ok(())
}

#[test]
fn declared_physical_triplet_uses_the_normal_station_at_each_release() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let root = temp.path();
    let cfg = fixture(root, 12)?;
    let input = pin(&root.join("physical.json"), &cfg)?;
    let path = root.join("index.jsonl");
    index(
        &path,
        &[
            input,
            json!({"record_type":"finish","processing_clock":cfg["finish_clock"]}),
        ],
        1,
        64 * 1024 * 1024,
    )?;
    let contents = fs::read_to_string(&path)?;
    let (header, tail) = contents.split_once('\n').ok_or("series header")?;
    let mut header: Value = serde_json::from_str(header)?;
    header["native_station_diagnostics"] = json!(true);
    let mut hashes = Vec::new();
    let mut numerical = Vec::new();
    for release in ["deadline", "complete_triplet_or_deadline"] {
        header["native_station_assembly"] = json!({"release":release,"maximum_wait_nanos":5_000_000_000_u64,
            "triplets":[["FDSN:XF_REG01_00_H_H_Z","FDSN:XF_REG01_00_H_H_N","FDSN:XF_REG01_00_H_H_E"]]});
        fs::write(&path, format!("{header}\n{tail}"))?;
        let out = root.join(release);
        let result = run_series(&path, &out, producer()?)?;
        assert_eq!(
            result["native_station_assembly"],
            header["native_station_assembly"]
        );
        let proc = &result["stations"][0]["processing"];
        assert!(proc["failure"].is_null());
        assert_eq!(proc["records_consumed"], 36);
        hashes.push(proc["configuration_sha256"].clone());
        let mut trace = Vec::new();
        let mut complete = 0;
        for file in ["segment-00000000.jsonl", "finalization.jsonl"] {
            for line in rows(&out.join(file), &["station_frame_observed"])? {
                let row: Value = serde_json::from_str(&line)?;
                let frame = &row["observation"];
                let win = &frame["components"];
                assert_eq!(
                    win["assembler_identity"],
                    "eew-core/bounded-declared-triplet-window/1"
                );
                let stage = &frame["physical_stages"];
                assert!(stage["response_corrected_channels"].is_number());
                trace.push((
                    win["window_timing_basis"]["window_index"].clone(),
                    frame["valid_samples_offered"].clone(),
                    stage.clone(),
                ));
                if win["emission_reason"] == "complete_triplet_coverage" {
                    complete += 1;
                    assert_eq!(win["component_count"], 3);
                }
            }
        }
        assert!(!trace.is_empty());
        assert_eq!(complete > 0, release == "complete_triplet_or_deadline");
        numerical.push(trace);
    }
    assert_ne!(hashes[0], hashes[1]);
    assert_eq!(numerical[0], numerical[1]);
    header["native_station_assembly"]["detector"] = json!("baer_kradolfer");
    fs::write(&path, format!("{header}\n{tail}"))?;
    let out = root.join("baer");
    let result = run_series(&path, &out, producer()?)?;
    assert_eq!(
        result["native_station_assembly"],
        header["native_station_assembly"]
    );
    let processing = &result["stations"][0]["processing"];
    assert!(processing["failure"].is_null());
    assert_eq!(processing["records_consumed"], 36);
    assert_ne!(processing["configuration_sha256"], hashes[1]);
    let mut alternate_frames = Vec::new();
    for file in ["segment-00000000.jsonl", "finalization.jsonl"] {
        for line in rows(&out.join(file), &["station_frame_observed"])? {
            let row: Value = serde_json::from_str(&line)?;
            let frame = &row["observation"];
            alternate_frames.push((
                frame["components"]["window_timing_basis"]["window_index"].clone(),
                frame["valid_samples_offered"].clone(),
                frame["physical_stages"].clone(),
            ));
        }
    }
    assert_eq!(alternate_frames, numerical[1]);
    let alternate_hash = processing["configuration_sha256"].clone();
    header["native_station_assembly"]["phase_history_window_nanos"] = json!(60_000_000_000_u64);
    fs::write(&path, format!("{header}\n{tail}"))?;
    let report = run_series(&path, &root.join("baer-phase-window"), producer()?)?;
    assert_eq!(
        report["native_station_assembly"],
        header["native_station_assembly"]
    );
    assert_eq!(report["stations"][0]["processing"]["records_consumed"], 36);
    assert_ne!(
        report["stations"][0]["processing"]["configuration_sha256"],
        alternate_hash
    );
    let bounded_hash = report["stations"][0]["processing"]["configuration_sha256"].clone();
    header["native_station_assembly"]["refinement_window"] = json!("crossing_aligned");
    fs::write(&path, format!("{header}\n{tail}"))?;
    let aligned = run_series(&path, &root.join("aligned-refinement"), producer()?)?;
    assert_eq!(
        aligned["native_station_assembly"],
        header["native_station_assembly"]
    );
    assert_eq!(aligned["stations"][0]["processing"]["records_consumed"], 36);
    assert_ne!(
        aligned["stations"][0]["processing"]["configuration_sha256"],
        bounded_hash
    );
    header["native_station_assembly"]["phase_energy_window"] = json!("crossing_aligned");
    fs::write(&path, format!("{header}\n{tail}"))?;
    let aligned_energy = run_series(&path, &root.join("aligned-phase-energy"), producer()?)?;
    assert_eq!(
        aligned_energy["native_station_assembly"],
        header["native_station_assembly"]
    );
    assert_eq!(
        aligned_energy["stations"][0]["processing"]["records_consumed"],
        36
    );
    assert_ne!(
        aligned_energy["stations"][0]["processing"]["configuration_sha256"],
        aligned["stations"][0]["processing"]["configuration_sha256"]
    );
    header["native_station_assembly"]["phase_polarization_at_refinement_end"] = json!(true);
    fs::write(&path, format!("{header}\n{tail}"))?;
    let aligned_polarization = run_series(&path, &root.join("aligned-polarization"), producer()?)?;
    assert_eq!(
        aligned_polarization["native_station_assembly"],
        header["native_station_assembly"]
    );
    assert_ne!(
        aligned_polarization["stations"][0]["processing"]["configuration_sha256"],
        aligned_energy["stations"][0]["processing"]["configuration_sha256"]
    );
    header["native_station_assembly"]["secondary_s_during_trigger"] = json!(true);
    fs::write(&path, format!("{header}\n{tail}"))?;
    let secondary_s = run_series(&path, &root.join("secondary-s"), producer()?)?;
    assert_eq!(
        secondary_s["native_station_assembly"],
        header["native_station_assembly"]
    );
    assert_eq!(
        secondary_s["stations"][0]["processing"]["records_consumed"],
        36
    );
    assert_eq!(secondary_s["warning_capability"], false);
    assert_ne!(
        secondary_s["stations"][0]["processing"]["configuration_sha256"],
        aligned_polarization["stations"][0]["processing"]["configuration_sha256"]
    );
    let mut no_episode = header.clone();
    no_episode["native_station_assembly"]
        .as_object_mut()
        .ok_or("native station assembly")?
        .remove("phase_history_window_nanos");
    fs::write(&path, format!("{no_episode}\n{tail}"))?;
    assert!(run_series(&path, &root.join("secondary-s-no-episode"), producer()?).is_err());
    header["native_station_assembly"]
        .as_object_mut()
        .ok_or("native station assembly")?
        .remove("secondary_s_during_trigger");
    header["native_station_assembly"]
        .as_object_mut()
        .ok_or("native station assembly")?
        .remove("phase_polarization_at_refinement_end");
    header["native_station_assembly"]
        .as_object_mut()
        .ok_or("native station assembly")?
        .remove("refinement_window");
    fs::write(&path, format!("{header}\n{tail}"))?;
    assert!(
        run_series(
            &path,
            &root.join("phase-energy-without-alignment"),
            producer()?
        )
        .is_err()
    );
    header["native_station_assembly"]
        .as_object_mut()
        .ok_or("native station assembly")?
        .remove("phase_energy_window");
    header["native_station_assembly"]["phase_history_window_nanos"] = json!(0);
    fs::write(&path, format!("{header}\n{tail}"))?;
    assert!(run_series(&path, &root.join("zero-phase-window"), producer()?).is_err());
    header["native_station_assembly"]
        .as_object_mut()
        .ok_or("native station assembly")?
        .remove("phase_history_window_nanos");
    header["native_station_assembly"]["detector"] = json!("unregistered");
    fs::write(&path, format!("{header}\n{tail}"))?;
    assert!(run_series(&path, &root.join("bad-detector"), producer()?).is_err());
    header["native_station_assembly"]
        .as_object_mut()
        .ok_or("native station assembly")?
        .remove("detector");
    let original_sources = header["native_station_assembly"]["triplets"][0].clone();
    for (name, regularized) in [
        ("compensated_anchor_v5", false),
        ("nyquist_regularized_v6", true),
    ] {
        header["native_station_assembly"]["triplets"][0] =
            json!({"sources":original_sources,"response_profile":name});
        fs::write(&path, format!("{header}\n{tail}"))?;
        let out = root.join(name);
        let report = run_series(&path, &out, producer()?)?;
        let processing = &report["stations"][0]["processing"];
        assert!(processing["failure"].is_null());
        assert_eq!(processing["configuration_sha256"] != hashes[1], regularized);
        let mut observed = 0;
        for file in ["segment-00000000.jsonl", "finalization.jsonl"] {
            for line in rows(&out.join(file), &["station_frame_observed"])? {
                let r: Value = serde_json::from_str(&line)?;
                for ch in r["observation"]["physical_stages"]["channels"]
                    .as_array()
                    .ok_or("physical channels")?
                {
                    assert_eq!(ch.get("regularized_response").is_some(), regularized);
                    if regularized {
                        assert_eq!(
                            ch["regularized_response"]["correction_identity"],
                            "eew-core/causal-sensitivity-anchored-pz-correction/6"
                        );
                    }
                    observed += 1;
                }
            }
        }
        assert!(observed > 0);
    }
    header["native_station_assembly"]["triplets"][0]["response_profile"] = json!("unregistered");
    fs::write(&path, format!("{header}\n{tail}"))?;
    assert!(run_series(&path, &root.join("bad-profile"), producer()?).is_err());
    header["native_station_assembly"]["triplets"][0] = original_sources;
    header["native_station_assembly"]["triplets"][0][2] = json!("FDSN:XF_REG02_00_H_H_E");
    fs::write(&path, format!("{header}\n{tail}"))?;
    assert!(run_series(&path, &root.join("wrong-station"), producer()?).is_err());
    Ok(())
}

#[test]
fn recorded_displacement_startup_is_explicit_and_has_its_own_method_identity()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let config = fixture(root, 12)?;
    let segment = pin(&root.join("physical.json"), &config)?;
    let path = root.join("index.jsonl");
    index(
        &path,
        &[
            segment,
            json!({"record_type":"finish","processing_clock":config["finish_clock"]}),
        ],
        1,
        64 * 1024 * 1024,
    )?;
    let contents = fs::read_to_string(&path)?;
    let (header, tail) = contents.split_once('\n').ok_or("series header")?;
    let mut header: Value = serde_json::from_str(header)?;
    header["native_station_diagnostics"] = json!(true);
    header["native_station_assembly"] = json!({
        "release": "complete_triplet_or_deadline",
        "maximum_wait_nanos": 5_000_000_000_u64,
        "triplets":[["FDSN:XF_REG01_00_H_H_Z","FDSN:XF_REG01_00_H_H_N","FDSN:XF_REG01_00_H_H_E"]]
    });
    header["native_station_displacement_startup"] = json!("response_qualified");
    fs::write(&path, format!("{header}\n{tail}"))?;
    assert!(run_series(&path, &root.join("missing-displacement"), producer()?).is_err());
    header["native_station_displacement"] = json!(true);
    let qualified_dir = root.join("qualified");
    fs::write(&path, format!("{header}\n{tail}"))?;
    let qualified = run_series(&path, &qualified_dir, producer()?)?;
    header
        .as_object_mut()
        .ok_or("header object")?
        .remove("native_station_displacement_startup");
    let fixed_dir = root.join("fixed");
    fs::write(&path, format!("{header}\n{tail}"))?;
    let fixed = run_series(&path, &fixed_dir, producer()?)?;
    assert_eq!(qualified["stations"], fixed["stations"]);
    let method = |directory: &Path| -> Result<Value, Box<dyn Error>> {
        let line = rows(
            &directory.join("segment-00000000.jsonl"),
            &["segment_header"],
        )?
        .into_iter()
        .next()
        .ok_or("segment header")?;
        Ok(serde_json::from_str::<Value>(&line)?["native_station_displacement"].clone())
    };
    let fixed_method = method(&fixed_dir)?;
    let qualified_method = method(&qualified_dir)?;
    assert_eq!(
        fixed_method["method"],
        eew_core::DisplacementStartup::Fixed.identity()
    );
    assert_eq!(
        fixed_method["warmup_nanos"],
        eew_core::DEVELOPMENT_DISPLACEMENT_WARMUP_NANOS
    );
    assert_eq!(
        qualified_method["method"],
        eew_core::DisplacementStartup::ResponseQualified.identity()
    );
    assert_eq!(qualified_method["startup"], "response_qualified");
    assert_eq!(
        qualified_method["maximum_warmup_nanos"],
        fixed_method["warmup_nanos"]
    );
    Ok(())
}

#[test]
fn selected_native_diagnostics_link_actual_frames_without_changing_original_products()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let cfg = fixture(root, 12)?;
    let input = pin(&root.join("native-input.json"), &cfg)?;
    let finish = json!({"record_type":"finish","processing_clock":cfg["finish_clock"]});
    let baseline_index = root.join("baseline.jsonl");
    index(&baseline_index, &[input, finish], 1, 64 * 1024 * 1024)?;

    let baseline_text = fs::read_to_string(&baseline_index)?;
    let (header, tail) = baseline_text.split_once('\n').ok_or("series header")?;
    let mut header: Value = serde_json::from_str(header)?;
    header["native_station_diagnostics"] = json!(true);
    let selected_index = root.join("observed.jsonl");
    fs::write(&selected_index, format!("{header}\n{tail}"))?;

    let baseline_output = root.join("baseline");
    let observed_output = root.join("observed");
    let baseline = run_series(&baseline_index, &baseline_output, producer()?)?;
    let observed = run_series(&selected_index, &observed_output, producer()?)?;
    assert_eq!(baseline["stations"], observed["stations"]);
    assert_eq!(baseline["cursors"], observed["cursors"]);
    assert!(baseline.get("native_station_diagnostics").is_none());
    assert_eq!(observed["native_station_diagnostics"], true);
    let mut observed_frames = Vec::new();
    for file in ["segment-00000000.jsonl", "finalization.jsonl"] {
        let baseline_file = baseline_output.join(file);
        let observed_file = observed_output.join(file);
        let kinds = ["delivery", "metadata_group_retired", "station_finished"];
        assert_eq!(rows(&baseline_file, &kinds)?, rows(&observed_file, &kinds)?);
        let kind = ["station_frame_observed"];
        assert!(rows(&baseline_file, &kind)?.is_empty());
        for line in rows(&observed_file, &kind)? {
            observed_frames.push(serde_json::from_str::<Value>(&line)?);
        }
    }
    assert_eq!(
        observed_frames.len(),
        usize::try_from(
            observed["stations"][0]["processing"]["frames_consumed"]
                .as_u64()
                .ok_or("frame count")?
        )?
    );
    assert!(observed_frames.iter().all(|row| {
        let observation = &row["observation"];
        observation["components"]["group"]["station"] == STATIONS[0]
            && observation["station_frame_diagnostics"]["schema_version"]
                == "eew.station-frame-diagnostics/1"
            && observation["detector_input"]["warning_capability"] == false
            && observation["detector_input"]["processing_completed_at_monotonic"]
                == row["processing_clock"]["monotonic"]
    }));
    assert!(observed_frames.iter().any(|row| {
        let observation = &row["observation"];
        observation["station_frame_diagnostics"]["method_ranges"]
            .as_array()
            .is_some_and(|ranges| !ranges.is_empty())
            && observation["canonical_validity"].is_object()
            && observation["valid_samples_offered"]
                .as_u64()
                .is_some_and(|samples| samples > 0)
    }));
    Ok(())
}

#[test]
fn authored_clock_advance_releases_a_quiet_station_before_later_packets_across_cuts()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let mut descriptor = fixture(root, 3)?;
    let deliveries = descriptor["deliveries"]
        .as_array_mut()
        .ok_or("deliveries")?;
    for delayed in &mut deliveries[1..3] {
        delayed["processing_clock"] = json!(clock(400_000_000)?);
    }
    let early = clock(100_000_000)?;
    let due = clock(250_000_010)?;
    let schedule = json!([
        {"after_delivery_count":1, "processing_clock": early},
        {"after_delivery_count":1, "processing_clock": due},
    ]);
    let mut whole = pin(&root.join("whole.json"), &descriptor)?;
    whole["clock_advances"] = schedule.clone();
    let finish = json!({"record_type":"finish", "processing_clock":descriptor["finish_clock"]});
    let whole_index = root.join("whole.jsonl");
    index(&whole_index, &[whole.clone(), finish.clone()], 1, 1_000_000)?;

    let mut initial = descriptor.clone();
    initial["deliveries"] = json!([descriptor["deliveries"][0]]);
    let mut first = pin(&root.join("first.json"), &initial)?;
    first["clock_advances"] = schedule;
    let mut remainder = descriptor.clone();
    remainder["deliveries"] = json!(&descriptor["deliveries"].as_array().ok_or("deliveries")?[1..]);
    let rest = pin(&root.join("rest.json"), &remainder)?;
    let split_index = root.join("split.jsonl");
    index(&split_index, &[first, rest, finish.clone()], 2, 1_000_000)?;

    let single_output = root.join("single");
    let split_output = root.join("split");
    let single = run_series(&whole_index, &single_output, producer()?)?;
    let split = run_series(&split_index, &split_output, producer()?)?;
    assert_eq!(single["stations"], split["stations"]);
    let types = ["delivery", "clock_advanced", "station_advanced"];
    let expected = rows(&single_output.join("segment-00000000.jsonl"), &types)?;
    let mut observed = rows(&split_output.join("segment-00000000.jsonl"), &types)?;
    observed.extend(rows(&split_output.join("segment-00000001.jsonl"), &types)?);
    assert_eq!(observed, expected);
    let events = observed
        .iter()
        .map(|row| serde_json::from_str::<Value>(row))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(events[0]["record_type"], "delivery");
    assert_eq!(events[1]["record_type"], "clock_advanced");
    assert_eq!(events[1]["processing_clock"], json!(early));
    assert_eq!(events[2]["record_type"], "clock_advanced");
    assert_eq!(events[2]["processing_clock"], json!(due));
    assert_eq!(events[3]["record_type"], "station_advanced");
    assert_eq!(events[3]["processing_clock"], json!(due));
    assert_eq!(events[3]["frames_consumed"], 1);
    assert_eq!(events[3]["station"], STATIONS[0]);
    assert_eq!(events[4]["record_type"], "delivery");
    assert_eq!(events[4]["index"], 1);

    for (label, count, invalid_clock) in [
        ("invalid-count", 10, due),
        ("regressed", 1, clock(9)?),
        ("overtakes-delivery", 1, clock(500_000_000)?),
    ] {
        let mut invalid = whole.clone();
        invalid["clock_advances"] = json!([{
            "after_delivery_count":count, "processing_clock":invalid_clock,
        }]);
        let invalid_index = root.join(format!("{label}.jsonl"));
        let invalid_output = root.join(label);
        index(&invalid_index, &[invalid, finish.clone()], 1, 1_000_000)?;
        let failure = run_series(&invalid_index, &invalid_output, producer()?)
            .expect_err("invalid authored boundary cannot be promoted");
        assert!(failure.to_string().contains("count") || failure.to_string().contains("clock"));
        assert!(!invalid_output.join("segment-00000000.jsonl").exists());
        assert!(!invalid_output.join("finalization.jsonl").exists());
    }
    Ok(())
}

#[test]
fn cold_failover_requires_current_overlap_and_never_reopens_closed_physical_time()
-> Result<(), Box<dyn Error>> {
    let temp = TempDir::new()?;
    let root = temp.path();
    let mut first = fixture(root, 4)?;
    let a = Arc::new(FilesystemCaptureStorage::open_existing(root.join("raw"))?);
    let b = Arc::new(FilesystemCaptureStorage::new(root.join("replacement-raw"))?);
    let c = Arc::new(FilesystemCaptureStorage::new(root.join("healthy-raw"))?);
    for (id, storage, station_index) in [("b", &b, 0), ("c", &c, 1)] {
        let mut profile = connection_json(id, storage.root());
        profile["subscriptions"] = json!([profile["subscriptions"][station_index]]);
        first["connections"]
            .as_array_mut()
            .ok_or("connections")?
            .push(profile);
    }
    first["stations"]
        .as_array_mut()
        .ok_or("stations")?
        .push(json!({"network":"XF","station":STATIONS[1],"selected_connection":"c"}));
    let alternative = station_deliveries(&b, "b", STATIONS[0], 0..4, 0)?;
    let initial = first["deliveries"]
        .as_array_mut()
        .ok_or("initial deliveries")?;
    initial.extend(alternative.iter().cloned());
    initial.extend(station_deliveries(&c, "c", STATIONS[1], 0..4, 0)?);
    initial.sort_by_key(delivery_clock);
    let first_pin = pin(&root.join("first.json"), &first)?;

    let mut second = first.clone();
    let mut replacement = vec![captured_delivery(
        &b,
        "b",
        13,
        0,
        4_000_000_010,
        0,
        "authored-recorded-series",
    )?];
    replacement.push(captured_delivery(
        &b,
        "b",
        14,
        4,
        4_000_000_010,
        0,
        "unproved-relay-session",
    )?);
    let replacement_xml = metadata("2000", "Unproved replacement snapshot");
    let replacement_path = root.join("unproved-epoch.xml");
    fs::write(&replacement_path, &replacement_xml)?;
    let mut second_epoch_pin = second["metadata"][0].clone();
    second_epoch_pin["path"] = json!(replacement_path);
    second_epoch_pin["sha256"] = json!(format!("{:x}", Sha256::digest(replacement_xml.as_bytes())));
    second["metadata"]
        .as_array_mut()
        .ok_or("metadata")?
        .push(second_epoch_pin);
    let mut unproved_epoch =
        captured_delivery(&b, "b", 15, 4, 4_000_000_010, 0, "authored-recorded-series")?;
    unproved_epoch["metadata_index"] = json!(1);
    replacement.push(unproved_epoch);
    replacement.extend(station_deliveries(&b, "b", STATIONS[0], 4..7, 3)?);
    replacement.extend(station_deliveries(&a, "a", STATIONS[0], 6..7, 0)?);
    replacement.extend(station_deliveries(&c, "c", STATIONS[1], 4..7, 0)?);
    replacement.sort_by_key(delivery_clock);
    second["deliveries"] = json!(replacement);
    let second_pin = pin(&root.join("second.json"), &second)?;
    let mut switch_to_b = second_pin.clone();
    switch_to_b["lost_connections"] = json!(["a"]);
    switch_to_b["replacements"] = json!([{"network":"XF","station":STATIONS[0],"connection":"b"}]);

    let mut third = first.clone();
    let mut original_again = vec![captured_delivery(
        &a,
        "a",
        22,
        4,
        7_000_000_010,
        0,
        "authored-recorded-series",
    )?];
    original_again.extend(station_deliveries(&a, "a", STATIONS[0], 7..9, 1)?);
    original_again.extend(station_deliveries(&c, "c", STATIONS[1], 7..9, 0)?);
    original_again.sort_by_key(delivery_clock);
    third["deliveries"] = json!(original_again);
    let third_pin = pin(&root.join("third.json"), &third)?;
    let mut switch_to_a = third_pin.clone();
    switch_to_a["lost_connections"] = json!(["b"]);
    switch_to_a["replacements"] = json!([{"network":"XF","station":STATIONS[0],"connection":"a"}]);
    let finish = json!({"record_type":"finish","processing_clock":first["finish_clock"]});

    let baseline_index = root.join("baseline.jsonl");
    series_index(
        &baseline_index,
        &[first_pin.clone(), second_pin, third_pin, finish.clone()],
        3,
        1_000_000,
        true,
    )?;
    let baseline_output = root.join("baseline");
    let baseline = run_series(&baseline_index, &baseline_output, producer()?)?;

    let path = root.join("failover.jsonl");
    series_index(
        &path,
        &[first_pin, switch_to_b.clone(), switch_to_a, finish.clone()],
        3,
        1_000_000,
        true,
    )?;
    let output = root.join("failover");
    let result = run_series(&path, &output, producer()?)?;
    assert_eq!(result["stations"][0]["selected_connection"], "a");
    assert_eq!(result["stations"][0]["processing"]["continuity_resets"], 2);
    assert_eq!(result["stations"][1], baseline["stations"][1]);
    for (index, from, to, stale_sequence, first_fresh_sequence) in
        [(1, "a", "b", 13, 16), (2, "b", "a", 22, 23)]
    {
        let name = format!("segment-{index:08}.jsonl");
        let segment = output.join(&name);
        let changes = rows(&segment, &["connection_replacement"])?;
        assert_eq!(changes.len(), 1);
        let event: Value = serde_json::from_str(&changes[0])?;
        assert_eq!(event["status"], "selected");
        assert_eq!(event["previous_connection"], from);
        assert_eq!(event["replacement_connection"], to);
        let proofs = event["channel_proofs"]
            .as_array()
            .ok_or("proved channels")?;
        assert_eq!(proofs.len(), 3);
        for proof in proofs {
            assert_eq!(
                proof["selected"]["sample_bits_sha256"],
                proof["replacement"]["sample_bits_sha256"]
            );
            assert_eq!(proof["replacement"]["provider"], format!("provider-{to}"));
            assert_eq!(
                proof["replacement"]["transport_session"],
                "authored-recorded-series"
            );
        }
        let routed = rows(&segment, &["delivery"])?
            .iter()
            .map(|line| serde_json::from_str::<Value>(line))
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            routed[0]["normalization"]["transport_sequence"],
            stale_sequence
        );
        assert_eq!(
            routed[0]["failover_withheld"]["reason"],
            "overlaps_closed_physical_progress"
        );
        assert_eq!(routed[0]["products"], Value::Null);
        if index == 1 {
            for (row, sequence) in routed[1..3].iter().zip([14, 15]) {
                assert_eq!(row["normalization"]["transport_sequence"], sequence);
                assert_eq!(
                    row["failover_withheld"]["reason"],
                    "replacement_session_or_epoch_unproved"
                );
                assert_eq!(row["products"], Value::Null);
            }
        }
        assert!(routed.iter().any(|event| event["connection"] == to
            && event["normalization"]["transport_sequence"] == first_fresh_sequence
            && event["disposition"] == "processed"));
        let healthy_rows = |path: &Path| -> Result<Vec<String>, Box<dyn Error>> {
            Ok(rows(path, &["delivery"])?
                .into_iter()
                .filter(|line| line.contains(r#""connection":"c""#))
                .collect())
        };
        assert_eq!(
            healthy_rows(&segment)?,
            healthy_rows(&baseline_output.join(&name))?
        );
    }

    let conflict = captured_delivery(
        &b,
        "b",
        13,
        3,
        3_000_000_011,
        17,
        "conflicting-authored-relay",
    )?;
    let matching_after_conflict =
        captured_delivery(&b, "b", 14, 3, 3_000_000_012, 0, "later-matching-relay")?;
    for (label, evidence, expected) in [
        (
            "conflict",
            Some(conflict),
            "replacement_occurrence_conflicts",
        ),
        ("superseded", None, "replacement_overlap_superseded"),
    ] {
        let mut preflight = first.clone();
        let initial = preflight["deliveries"].as_array_mut().ok_or("deliveries")?;
        if let Some(evidence) = evidence {
            initial.push(evidence);
            initial.push(matching_after_conflict.clone());
        } else {
            let last = alternative.last().ok_or("last alternative")?;
            initial.retain(|delivery| delivery != last);
        }
        let initial_pin = pin(&root.join(format!("{label}.json")), &preflight)?;
        let path = root.join(format!("{label}.jsonl"));
        let output = root.join(label);
        series_index(
            &path,
            &[initial_pin, switch_to_b.clone(), finish.clone()],
            2,
            1_000_000,
            true,
        )?;
        let status = run_series(&path, &output, producer()?)?;
        assert_eq!(status["stations"][0]["selected_connection"], "a");
        let events = rows(
            &output.join("segment-00000001.jsonl"),
            &["connection_replacement"],
        )?;
        let event: Value = serde_json::from_str(&events[0])?;
        assert_eq!(event["status"], "withheld");
        assert_eq!(event["reason"], expected);
    }
    Ok(())
}

fn delivery_clock(delivery: &Value) -> Option<u64> {
    delivery["processing_clock"]["monotonic"].as_u64()
}

fn captured_delivery(
    storage: &Arc<FilesystemCaptureStorage>,
    connection: &str,
    sequence: u64,
    sample_second: u32,
    arrival: u64,
    change: i32,
    session: &str,
) -> Result<Value, Box<dyn Error>> {
    let input = capture(
        storage,
        connection,
        STATIONS[0],
        sequence,
        frame_at(STATIONS[0], CHANNELS[0], sample_second, sequence, change)?,
        session,
    )?;
    Ok(json!({
        "connection":connection, "manifest_file":input.receipt().manifest_file,
        "manifest_sha256":input.receipt().manifest_sha256, "metadata_index":0,
        "processing_clock":clock(arrival)?,
    }))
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
fn daemon_consumes_a_paced_series_pipe_and_requires_a_terminal_row() -> Result<(), Box<dyn Error>> {
    use std::{
        io::{self, Write},
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };

    struct Daemon(Child);
    impl Drop for Daemon {
        fn drop(&mut self) {
            drop(self.0.kill());
            drop(self.0.wait());
        }
    }

    fn until<T>(mut probe: impl FnMut() -> io::Result<Option<T>>) -> Result<T, Box<dyn Error>> {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Some(value) = probe()? {
                return Ok(value);
            }
            thread::sleep(Duration::from_millis(15));
        }
        Err("paced recorded series daemon deadline".into())
    }

    let temporary = TempDir::new()?;
    let root = temporary.path();
    let whole = fixture(root, 3)?;
    let deliveries = whole["deliveries"].as_array().ok_or("deliveries")?;
    let mut first = whole.clone();
    first["deliveries"] = json!(deliveries[..1]);
    let mut second = whole.clone();
    second["deliveries"] = json!(deliveries[1..]);
    let index_path = root.join("index.jsonl");
    index(
        &index_path,
        &[
            pin(&root.join("first.json"), &first)?,
            pin(&root.join("second.json"), &second)?,
            json!({"record_type":"finish","processing_clock":whole["finish_clock"]}),
        ],
        2,
        8 * 1024 * 1024,
    )?;
    let original = fs::read(&index_path)?;
    let lines: Vec<_> = original.split_inclusive(|byte| *byte == b'\n').collect();
    assert_eq!(lines.len(), 4);

    let daemon = |input: &Path, output: &Path| -> io::Result<Daemon> {
        let mut command = Command::new(env!("CARGO_BIN_EXE_eewd"));
        command
            .arg("--recorded-regional")
            .arg(input)
            .args(["--recorded-regional-series", "--recorded-regional-output"])
            .arg(output)
            .env("RUST_LOG", "error")
            .stdin(Stdio::piped())
            .stdout(fs::File::create_new(output.with_extension("stdout.txt"))?)
            .stderr(fs::File::create_new(output.with_extension("stderr.txt"))?);
        Ok(Daemon(command.spawn()?))
    };
    let pipe_output = root.join("paced");
    let mut child = daemon(Path::new("-"), &pipe_output)?;
    let mut pipe = child.0.stdin.take().ok_or("series pipe")?;
    pipe.write_all(lines[0])?;
    pipe.write_all(lines[1])?;
    pipe.flush()?;
    let first_output = pipe_output.join("segment-00000000.jsonl");
    let first_bytes = until(|| match fs::read(&first_output) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    })?;
    assert!(child.0.try_wait()?.is_none());
    assert!(!pipe_output.join("segment-00000001.jsonl").exists());
    assert!(!pipe_output.join("finalization.jsonl").exists());
    let midpoint = lines[2].len() / 2;
    pipe.write_all(&lines[2][..midpoint])?;
    pipe.flush()?;
    pipe.write_all(&lines[2][midpoint..])?;
    pipe.write_all(lines[3])?;
    pipe.flush()?;
    until(|| {
        Ok(pipe_output
            .join("segment-00000001.jsonl")
            .exists()
            .then_some(()))
    })?;
    assert!(child.0.try_wait()?.is_none());
    assert!(!pipe_output.join("finalization.jsonl").exists());
    drop(pipe);
    let paced = until(|| child.0.try_wait())?;
    assert!(
        paced.success(),
        "{}",
        fs::read_to_string(pipe_output.with_extension("stderr.txt"))?
    );
    let file_output = root.join("file");
    let mut by_file = daemon(&index_path, &file_output)?;
    assert!(
        until(|| by_file.0.try_wait())?.success(),
        "{}",
        fs::read_to_string(file_output.with_extension("stderr.txt"))?
    );
    assert_eq!(
        fs::read(pipe_output.with_extension("stdout.txt"))?,
        fs::read(file_output.with_extension("stdout.txt"))?,
    );
    assert_eq!(first_bytes, fs::read(&first_output)?);
    for file in [
        "segment-00000000.jsonl",
        "segment-00000001.jsonl",
        "finalization.jsonl",
    ] {
        assert_eq!(
            fs::read(pipe_output.join(file))?,
            fs::read(file_output.join(file))?,
            "{file}"
        );
    }

    let partial_output = root.join("partial");
    let mut incomplete = daemon(Path::new("-"), &partial_output)?;
    let mut pipe = incomplete.0.stdin.take().ok_or("incomplete series pipe")?;
    pipe.write_all(lines[0])?;
    pipe.write_all(lines[1])?;
    drop(pipe);
    assert!(!until(|| incomplete.0.try_wait())?.success());
    let refusal = fs::read_to_string(partial_output.with_extension("stdout.txt"))?;
    assert!(refusal.contains("without an explicit finish"), "{refusal}");
    assert_eq!(
        fs::read(partial_output.join("segment-00000000.jsonl"))?,
        first_bytes
    );
    assert!(!partial_output.join("finalization.jsonl").exists());

    let changed_output = root.join("changed-stationxml");
    let mut changed = daemon(Path::new("-"), &changed_output)?;
    let mut pipe = changed.0.stdin.take().ok_or("changed metadata pipe")?;
    pipe.write_all(lines[0])?;
    pipe.write_all(lines[1])?;
    pipe.flush()?;
    let unchanged_segment = changed_output.join("segment-00000000.jsonl");
    until(|| Ok(unchanged_segment.is_file().then_some(())))?;
    let metadata_path = whole["metadata"][0]["path"]
        .as_str()
        .ok_or("metadata path")?;
    let original_xml = fs::read_to_string(metadata_path)?;
    let changed_xml = original_xml.replace("Authored", "Modified");
    assert_ne!(changed_xml, original_xml);
    assert_eq!(changed_xml.len(), original_xml.len());
    fs::write(metadata_path, changed_xml)?;
    pipe.write_all(lines[2])?;
    drop(pipe);
    assert!(!until(|| changed.0.try_wait())?.success());
    let refusal = fs::read_to_string(changed_output.with_extension("stdout.txt"))?;
    assert!(refusal.contains("metadata SHA-256 mismatch"), "{refusal}");
    assert_eq!(fs::read(unchanged_segment)?, first_bytes);
    assert!(!changed_output.join("segment-00000001.jsonl").exists());
    assert!(!changed_output.join("finalization.jsonl").exists());
    Ok(())
}

#[test]
fn repeated_stationxml_bytes_keep_each_declared_retrieval_provenance() -> Result<(), Box<dyn Error>>
{
    let temp = TempDir::new()?;
    let root = temp.path();
    let mut first = fixture(root, 3)?;
    let deliveries = first["deliveries"].as_array().ok_or("deliveries")?.clone();
    let mut second = first.clone();
    first["deliveries"] = json!(deliveries[..1]);
    second["deliveries"] = json!(deliveries[1..]);
    second["metadata"][0]["session_id"] = json!("second-metadata-session");
    second["metadata"][0]["retrieved_at"] = json!(clock(10_000)?.utc);
    let path = root.join("index.jsonl");
    index(
        &path,
        &[
            pin(&root.join("first.json"), &first)?,
            pin(&root.join("second.json"), &second)?,
            json!({"record_type":"finish","processing_clock":second["finish_clock"]}),
        ],
        2,
        8 * 1024 * 1024,
    )?;
    let output = root.join("series");
    let result = run_series(&path, &output, producer()?)?;
    assert_eq!(result["refused"], 0);
    for (ordinal, descriptor) in [(0, first), (1, second)] {
        let file = output.join(format!("segment-{ordinal:08}.jsonl"));
        for line in rows(&file, &["delivery"])? {
            let record: Value = serde_json::from_str(&line)?;
            assert_eq!(
                record["normalization"]["metadata_session_id"],
                descriptor["metadata"][0]["session_id"]
            );
            assert_eq!(
                record["normalization"]["metadata_retrieved_utc"],
                descriptor["metadata"][0]["retrieved_at"]
            );
        }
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
fn series_processes_more_than_4096_unique_records_across_six_stations() -> Result<(), Box<dyn Error>>
{
    let fixture_root = TempDir::new()?;
    let root = fixture_root.path();
    const SECONDS: u32 = 230;
    let mut whole = fixture(root, SECONDS)?;
    let a = Arc::new(FilesystemCaptureStorage::open_existing(root.join("raw"))?);
    let b = Arc::new(FilesystemCaptureStorage::new(root.join("second-raw"))?);
    let mut selected_a = connection_json("a", a.root());
    selected_a["subscriptions"]
        .as_array_mut()
        .ok_or("subscriptions")?
        .truncate(3);
    let mut selected_b = connection_json("b", b.root());
    selected_b["subscriptions"]
        .as_array_mut()
        .ok_or("subscriptions")?
        .drain(1..3);
    whole["connections"] = json!([selected_a, selected_b]);
    whole["stations"] = json!(STATIONS.iter().enumerate().map(|(index, station)| {
        json!({"network":"XF","station":station,"selected_connection":if index < 3 {"a"} else {"b"}})
    }).collect::<Vec<_>>());
    let mut deliveries: Vec<Value> = serde_json::from_value(whole["deliveries"].take())?;
    for (offset, station) in STATIONS[1..].iter().enumerate() {
        let (connection, storage) = if offset < 2 { ("a", &a) } else { ("b", &b) };
        deliveries.extend(station_deliveries(
            storage,
            connection,
            station,
            0..SECONDS,
            0,
        )?);
    }
    deliveries.extend(station_deliveries(&b, "b", STATIONS[0], 0..4, 0)?);
    deliveries.sort_by_key(delivery_clock);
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
    assert_eq!(summary["deliveries"], 4_153);
    assert_eq!(summary["transport_overlaps_withheld"], 1);
    assert_eq!(summary["equivalent_redundant"], 12);
    assert_eq!(summary["refused"], 0);
    let stations = summary["stations"].as_array().ok_or("stations")?;
    assert_eq!(stations.len(), STATIONS.len());
    for station in stations {
        let processing = &station["processing"];
        assert_eq!(processing["records_consumed"], 690);
        assert_eq!(processing["continuity_resets"], 0);
        assert!(
            processing["frames_available"]
                .as_u64()
                .ok_or("available frames")?
                > 200
        );
        assert!(processing["candidates"].as_u64().ok_or("candidates")? > 0);
    }
    Ok(())
}

#[test]
#[ignore = "explicit authored conformance at the regional station and multi-segment bounds"]
#[expect(
    clippy::print_stdout,
    reason = "the opt-in run reports counted engineering evidence"
)]
fn recorded_series_scales_to_all_supported_physical_stations() -> Result<(), Box<dyn Error>> {
    use eewd::regional_station::MAX_REGIONAL_STATIONS;

    const SECONDS: u32 = 24;
    const SEGMENT_DELIVERIES: usize = 960;
    let temp = TempDir::new()?;
    let root = temp.path();
    let a = Arc::new(FilesystemCaptureStorage::new(root.join("raw-a"))?);
    let b = Arc::new(FilesystemCaptureStorage::new(root.join("raw-b"))?);
    let owners = (1..=MAX_REGIONAL_STATIONS)
        .map(|number| format!("REG{number:02}"))
        .collect::<Vec<_>>();
    let xml = super::regional_fixture::metadata_for_stations(
        "2000",
        "Authored regional capacity fixture",
        owners
            .iter()
            .map(|station| (station.as_str(), (34.0, -118.0))),
    );
    let xml_path = root.join("pinned-stations.xml");
    fs::write(&xml_path, &xml)?;
    let half = owners.len() / 2;
    let connections = [("a", &a, &owners[..half]), ("b", &b, &owners[half..])];
    let mut topology = Vec::new();
    let mut stations = Vec::new();
    let mut deliveries = Vec::new();
    for (connection, storage, selected) in connections {
        let mut descriptor = connection_json(connection, storage.root());
        descriptor["subscriptions"] = json!(
            selected
                .iter()
                .map(|station| json!({
                    "network":"XF","station":station,
                    "selectors":["00_H_H_Z.3D", "00_H_H_N.3D", "00_H_H_E.3D"],
                }))
                .collect::<Vec<_>>()
        );
        topology.push(descriptor);
        for station in selected {
            stations
                .push(json!({"network":"XF","station":station,"selected_connection":connection}));
            deliveries.extend(station_deliveries(
                storage,
                connection,
                station,
                0..SECONDS,
                0,
            )?);
        }
    }
    deliveries.sort_by_key(delivery_clock);
    let finish = clock((u64::from(SECONDS) + 10) * 1_000_000_000)?;
    let mut segment = json!({
        "schema_version":RECORDED_REGIONAL_SCHEMA, "connections":topology, "stations":stations,
        "metadata":[{
            "path":xml_path, "sha256":format!("{:x}", Sha256::digest(xml.as_bytes())),
            "provider_id":"metadata","endpoint_id":"metadata-endpoint","session_id":"metadata-session",
            "retrieved_at":clock(0)?.utc,"source_url":"https://metadata.invalid/station.xml",
            "parser_identity":snapshot(&xml)?.provenance().parser_identity(),
        }],
        "finish_clock":finish,
    });
    let mut controls = Vec::new();
    for (ordinal, chunk) in deliveries.chunks(SEGMENT_DELIVERIES).enumerate() {
        segment["deliveries"] = json!(chunk);
        controls.push(pin(
            &root.join(format!("scale-{ordinal:02}.json")),
            &segment,
        )?);
    }
    let count = controls.len();
    controls.push(json!({"record_type":"finish","processing_clock":finish}));
    let path = root.join("scale.jsonl");
    index(&path, &controls, count.try_into()?, 64 * 1024 * 1024)?;
    let began = std::time::Instant::now();
    let summary = run_series(&path, &root.join("series"), producer()?)?;
    assert_eq!(summary["segments"], count);
    assert_eq!(summary["deliveries"], deliveries.len());
    assert!(deliveries.len() > 4096);
    assert_eq!(summary["refused"], 0);
    assert_eq!(summary["transport_overlaps_withheld"], 0);
    assert_eq!(summary["equivalent_redundant"], 0);
    let stations = summary["stations"].as_array().ok_or("station summaries")?;
    assert_eq!(stations.len(), owners.len());
    let mut frames = 0;
    for station in stations {
        let processing = &station["processing"];
        assert_eq!(processing["records_consumed"], SECONDS * 3);
        assert_eq!(processing["continuity_resets"], 0);
        assert!(station["runtime_failure"].is_null());
        let count = processing["frames_available"]
            .as_u64()
            .ok_or("available frames")?;
        assert!(count >= 20);
        frames += count;
    }
    let cursors = summary["cursors"].as_array().ok_or("provider cursors")?;
    assert_eq!(cursors.len(), owners.len());
    assert!(
        cursors
            .iter()
            .all(|entry| entry["durable_resume_sequence"] == SECONDS * 3)
    );
    println!(
        "{}",
        json!({
            "authored_stations":owners.len(),"declared_providers":2,
            "original_authored_records":deliveries.len(),"sealed_data_segments":count,
            "native_frames":frames,"processing_wall_ms":began.elapsed().as_millis(),
            "segment_output_bytes":summary["segment_output_bytes"],
            "provider_contacted":false,"warning_capability":false,
        })
    );
    Ok(())
}
