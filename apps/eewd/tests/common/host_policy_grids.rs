//! Re-run the regional projector with the exact station batches and all original
//! projector clock samples; returned grids become the inputs to policy replay.
use super::*;
use eew_backend::live_station::nowcast::{MotionConfigurations, Publisher};
use eew_core::{Clock, ClockError};
use eew_domain::ContentHash;
use eew_protocol::ProductEnvelope;
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::sync::Mutex;

struct Samples(Mutex<VecDeque<ClockReading>>);
impl Clock for Samples {
    fn now(&self) -> Result<ClockReading, ClockError> {
        self.0
            .lock()
            .map_err(|_| ClockError::Poisoned)?
            .pop_front()
            .ok_or(ClockError::Overflow)
    }
}
pub(super) fn grid_rows(run: &Path, direct: &Value) -> Result<Vec<Value>, Box<dyn Error>> {
    let legacy = run.join("regional-direct-motion.jsonl");
    let journal = &direct["journal"];
    if direct.get("journal_layout").is_none() {
        return journal_rows(&legacy, journal, Some(8 * 1024 * 1024));
    }

    let directory = legacy.with_extension("journal");
    let state = &journal["segments"];
    assert_eq!(state["completed_epochs"], json!([]));
    assert_eq!(state["terminal_confirmed"], true);
    assert_eq!(state["suffix_outcome_unknown"], false);
    let mut rows = Vec::new();
    let mut stored_bytes = 0;
    let receipts = state["completed_segments"]
        .as_array()
        .ok_or("grid receipts")?;
    for (index, receipt) in receipts.iter().enumerate() {
        let name = receipt["file"].as_str().ok_or("grid segment name")?;
        let bytes = fs::read(directory.join("epoch-0000").join(name))?;
        assert_eq!(receipt["file_bytes"], bytes.len());
        assert_eq!(
            receipt["file_sha256"],
            format!("{:x}", Sha256::digest(&bytes))
        );
        let body_length: usize = serde_json::from_value(receipt["event_bytes"].clone())?;
        let (body, footer) = bytes.split_at(body_length);
        assert_eq!(
            receipt["event_bytes_sha256"],
            format!("{:x}", Sha256::digest(body))
        );
        let mut decoded = Vec::new();
        flate2::read::MultiGzDecoder::new(body).read_to_end(&mut decoded)?;
        assert_eq!(
            receipt["decoded_events"],
            json!({"bytes": decoded.len(), "sha256": format!("{:x}", Sha256::digest(&decoded))})
        );
        assert_eq!(receipt["restored_events"], receipt["decoded_events"]);
        let mut seal_bytes = Vec::new();
        flate2::read::MultiGzDecoder::new(footer).read_to_end(&mut seal_bytes)?;
        let seal: Value = serde_json::from_slice(&seal_bytes)?;
        assert_eq!(seal["record_type"], "segment_seal");
        assert_eq!(seal["ordinal"], index);
        assert_eq!(seal["first_event_ordinal"], rows.len());
        let start = rows.len();
        for line in std::str::from_utf8(&decoded)?.lines() {
            rows.push(serde_json::from_str(line)?);
        }
        assert_eq!(seal["event_count"], rows.len() - start);
        assert_eq!(seal["event_count"], receipt["event_count"]);
        stored_bytes += bytes.len();
    }
    assert_eq!(state["confirmed_event_count"], rows.len());
    let terminal = fs::read(directory.join("finalization.jsonl"))?;
    let row: Value = serde_json::from_slice(&terminal)?;
    assert_eq!(
        row["segmented_journal"]["confirmed_data_bytes"],
        stored_bytes
    );
    assert_eq!(journal["bytes_written"], stored_bytes + terminal.len());
    rows.push(row);
    Ok(rows)
}

pub(super) fn replay(
    run: &Path,
    result: &Value,
) -> Result<Vec<Vec<ProductEnvelope>>, Box<dyn Error>> {
    let mut inputs = BTreeMap::<String, VecDeque<Vec<ProductEnvelope>>>::new();
    for line in BufReader::new(fs::File::open(run.join("regional.jsonl"))?).lines() {
        let row: Value = serde_json::from_str(&line?)?;
        let Some(products) = row["products"].as_array() else {
            continue;
        };
        let motion: Vec<ProductEnvelope> = products
            .iter()
            .filter(|p| p["product_kind"] == "station_ground_motion")
            .map(|p| serde_json::from_value(p.clone()))
            .collect::<Result<_, _>>()?;
        if !motion.is_empty() {
            let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&motion)?));
            inputs.entry(hash).or_default().push_back(motion);
        }
    }
    let rows = grid_rows(run, &result["verified_direct_motion"])?;
    let header = rows.first().ok_or("grid header")?;
    let started: ClockReading = serde_json::from_value(header["started_at"].clone())?;
    let select = &header["selection"];
    let run_id = ContentHash::from_bytes(
        Sha256::digest(serde_json::to_vec(&(
            "finite-regional-direct-motion/1",
            select["authority"].as_str().ok_or("authority")?,
            started,
        ))?)
        .into(),
    );
    let bindings = if let Some(map) = header.get("station_motion_configurations") {
        MotionConfigurations::ByStation(serde_json::from_value(map.clone())?)
    } else {
        MotionConfigurations::Common(
            header["station_motion_configuration_sha256"]
                .as_str()
                .ok_or("motion identity")?
                .to_owned(),
        )
    };
    let source = inputs
        .values()
        .find_map(|batch| batch.front()?.first())
        .ok_or("first station producer")?
        .producer
        .clone();
    let config = fs::read(run.join("regional-direct-motion-config.json"))?;
    let mut publisher = Publisher::new_regional_working(
        &source,
        &config,
        run_id,
        started.utc.utc(),
        bindings,
        select["maximum_cell_comparisons"]
            .as_u64()
            .ok_or("comparison bound")?,
    )?;
    let mut changes = Vec::new();
    let mut current = BTreeMap::new();
    for row in &rows {
        match row["record_type"].as_str() {
            Some("native_direct_motion_update") => {
                let check: ClockReading =
                    serde_json::from_value(row["grid_input_check_clock"].clone())?;
                let mut take_original = |hash: &str| {
                    inputs
                        .get_mut(hash)
                        .and_then(VecDeque::pop_front)
                        .ok_or("original station batch")
                };
                let parents = match row["station_motion_input_batches"].as_array() {
                    Some(batches) => {
                        assert!((1..=64).contains(&batches.len()));
                        assert_eq!(batches[0]["offered_at"], row["station_admission_clock"]);
                        let mut parents = Vec::new();
                        for batch in batches {
                            let offered_at: ClockReading =
                                serde_json::from_value(batch["offered_at"].clone())?;
                            assert!((0..2_000_000_000).contains(
                                &(check.monotonic.nanos() - offered_at.monotonic.nanos())
                            ));
                            parents.extend(take_original(
                                batch["sha256"].as_str().ok_or("station batch digest")?,
                            )?);
                        }
                        assert_eq!(
                            row["station_motion_batch_sha256"],
                            format!("{:x}", Sha256::digest(serde_json::to_vec(&parents)?))
                        );
                        parents
                    }
                    None => match row["station_motion_batch_sha256"].as_str() {
                        Some(hash) => take_original(hash)?,
                        None => Vec::new(),
                    },
                };
                assert_eq!(parents.is_empty(), row["station_admission_clock"].is_null());
                let original: Vec<ProductEnvelope> =
                    serde_json::from_value(row["products"].clone())?;
                let mut stamps = VecDeque::from([check]);
                if let Some(active) = original.iter().find(|p| p.lifecycle.is_current()) {
                    assert!(active.payload["live_timing"].is_object());
                    let timing = &active.payload["live_timing"];
                    for (utc, mono) in [
                        ("evaluation_utc", "evaluation_monotonic"),
                        ("completed_utc", "completed_monotonic"),
                    ] {
                        stamps.push_back(ClockReading {
                            utc: serde_json::from_value(timing[utc].clone())?,
                            monotonic: serde_json::from_value(timing[mono].clone())?,
                        });
                    }
                }
                let clock = Samples(Mutex::new(stamps));
                let (measured, computed) = publisher.update_measured(&parents, &clock)?;
                assert_eq!(check, measured);
                assert!(
                    clock
                        .0
                        .into_inner()
                        .map_err(|_| "clock poisoned")?
                        .is_empty()
                );
                assert_eq!(computed, original);
                for p in &computed {
                    if p.lifecycle.is_current() {
                        current.insert(p.product_id.clone(), p.clone());
                    } else {
                        current.remove(&p.product_id);
                    }
                }
                if !computed.is_empty() {
                    changes.push(computed);
                }
            }
            Some("finalization") => {
                let at = serde_json::from_value(row["processing_clock"].clone())?;
                let terminal = publisher.withdraw_published(
                    &current.values().cloned().collect::<Vec<_>>(),
                    at,
                    "finite regional direct-motion run ended",
                )?;
                assert_eq!(serde_json::to_value(&terminal)?, row["products"]);
            }
            _ => {}
        }
    }
    assert!(inputs.values().all(VecDeque::is_empty));
    Ok(changes)
}
