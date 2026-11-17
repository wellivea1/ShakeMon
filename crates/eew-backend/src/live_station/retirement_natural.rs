//! Permitted retained-input check; no acquisition, tuning or phase labels.

use std::{collections::BTreeMap, error::Error, path::Path};

use eew_core::{ComponentGroupKey, DetectorInputFrame, DetectorInputPipeline, ManualClock};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_ingest::SeedLinkStationKey;
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
#[ignore = "permitted original development session; set EEW_REGIONAL_NATURAL_SESSION and EEW_COLD_NATURAL_RESULT; no acquisition"]
fn retained_frames_after_cold_frontier_restore_match_an_explicit_loss_reset()
-> Result<(), Box<dyn Error>> {
    let output = std::env::var("EEW_COLD_NATURAL_RESULT")?;
    let progress = |stage: &str| std::fs::write(format!("{output}.progress"), stage);
    progress("verifying original pinned natural files")?;
    let path = std::env::var("EEW_REGIONAL_NATURAL_SESSION")?;
    let mut session = crate::historical::verify_file_path(Path::new(&path))?;
    assert_ne!(
        session.descriptor().evidence_class,
        "synthetic_fault_injection"
    );
    let origin = session.descriptor().start_unix_nanos;
    let descriptor_sha256 = format!("{:x}", Sha256::digest(std::fs::read(&path)?));
    let archive = crate::read_session(&mut session)?;
    assert_eq!(archive.records_not_normalized(), 0);
    let mut selected: Vec<_> = archive
        .normalized()
        .iter()
        .filter(|record| {
            record.admitted_miniseed().start_time_utc().unix_nanos() >= origin
                && record
                    .admitted_miniseed()
                    .expected_next_sample_time_utc()
                    .unix_nanos()
                    <= origin + 120_000_000_000
        })
        .cloned()
        .collect();
    selected.sort_by(|a, b| {
        let (a, b) = (a.admitted_miniseed(), b.admitted_miniseed());
        (
            a.expected_next_sample_time_utc(),
            a.source().source().canonical(),
            a.start_time_utc(),
        )
            .cmp(&(
                b.expected_next_sample_time_utc(),
                b.source().source().canonical(),
                b.start_time_utc(),
            ))
    });
    let config = super::development_input_config()?;
    let clock = |mono: u64| -> Result<ManualClock, Box<dyn Error>> {
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                origin + i64::try_from(mono)?,
            )?),
            MonotonicTimestamp::from_nanos(mono),
        ))
    };
    let key = |record: &eew_core::NormalizedWaveformRecord| {
        let source = record.admitted_miniseed().source();
        SeedLinkStationKey::new(source.network(), source.station())
    };
    let cut = 60_000_000_000_u64;
    let mut baselines = BTreeMap::new();
    for record in &selected {
        baselines
            .entry(key(record)?)
            .or_insert_with(|| DetectorInputPipeline::new(config));
    }
    assert_eq!(baselines.len(), 6);
    progress("processing and finalizing the original prefix")?;
    let mut prefix_records = 0;
    for record in &selected {
        let mono = u64::try_from(
            record
                .admitted_miniseed()
                .expected_next_sample_time_utc()
                .unix_nanos()
                - origin,
        )?;
        if mono <= cut {
            baselines
                .get_mut(&key(record)?)
                .ok_or("prefix station")?
                .ingest(record, &clock(mono)?)?;
            prefix_records += 1;
        }
    }
    let mut stations = BTreeMap::new();
    let mut restored_frontiers = 0;
    let mut old_inputs_late = 0;
    for (station, mut baseline) in baselines {
        baseline.finish(&clock(cut)?)?;
        let closed = baseline.closed_progress()?;
        for frontier in &closed {
            let mut witnessed = false;
            for record in &selected {
                if record
                    .admitted_miniseed()
                    .expected_next_sample_time_utc()
                    .unix_nanos()
                    <= origin + i64::try_from(cut)?
                    && frontier.is_covered_by(record)?
                {
                    witnessed = true;
                    break;
                }
            }
            assert!(
                witnessed,
                "natural closed window has no original raw-coverage witness"
            );
        }
        restored_frontiers += closed.len();
        assert_eq!(
            baseline.reset_preserving_closed_progress()?,
            0,
            "finalized predecessor has no pending component records"
        );
        let mut cold = DetectorInputPipeline::new(config);
        cold.restore_closed_progress(&closed)?;
        assert_eq!(cold.closed_progress()?, baseline.closed_progress()?);
        if let Some(old) = selected.iter().find(|record| {
            let source = record.admitted_miniseed().source();
            source.network() == station.network()
                && source.station() == station.station()
                && record
                    .admitted_miniseed()
                    .expected_next_sample_time_utc()
                    .unix_nanos()
                    <= origin + 60_000_000_000
        }) {
            let expected = baseline.ingest(old, &clock(cut)?)?;
            let actual = cold.ingest(old, &clock(cut)?)?;
            assert_eq!(expected.observation(), actual.observation());
            assert!(matches!(
                actual.observation().disposition,
                eew_core::ComponentInputDisposition::Late { .. }
            ));
            assert!(expected.frames().is_empty() && actual.frames().is_empty());
            old_inputs_late += 1;
        }
        stations.insert(station, (baseline, cold));
    }
    progress("comparing all post-restore original frame arrays")?;
    let mut digest = Sha256::new();
    let mut frames = 0;
    let mut available = 0;
    let mut corrected_frames = 0;
    let mut last = cut;
    for record in &selected {
        let mono = u64::try_from(
            record
                .admitted_miniseed()
                .expected_next_sample_time_utc()
                .unix_nanos()
                - origin,
        )?;
        if mono <= cut {
            continue;
        }
        let (baseline, cold) = stations.get_mut(&key(record)?).ok_or("restored station")?;
        let expected = baseline.ingest(record, &clock(mono)?)?;
        let actual = cold.ingest(record, &clock(mono)?)?;
        assert_eq!(expected.observation(), actual.observation());
        compare_frames(
            expected.frames(),
            actual.frames(),
            &mut digest,
            &mut frames,
            &mut available,
        )?;
        corrected_frames += actual
            .frames()
            .iter()
            .filter(|frame| {
                frame
                    .response_correction()
                    .channels()
                    .iter()
                    .any(|channel| channel.corrected().is_some())
            })
            .count();
        last = mono;
    }
    for (baseline, cold) in stations.values_mut() {
        let expected = baseline.finish(&clock(last + 10_000_000_000)?)?;
        let actual = cold.finish(&clock(last + 10_000_000_000)?)?;
        compare_frames(&expected, &actual, &mut digest, &mut frames, &mut available)?;
        corrected_frames += actual
            .iter()
            .filter(|frame| {
                frame
                    .response_correction()
                    .channels()
                    .iter()
                    .any(|channel| channel.corrected().is_some())
            })
            .count();
        assert_eq!(cold.closed_progress()?, baseline.closed_progress()?);
    }
    assert!(
        frames > 0 && corrected_frames > 0,
        "natural recovery check must retain real corrected arrays"
    );
    let result = json!({"schema_version":"eew.native-cold-progress-natural-check/1","evidence_class":"historical_scientific_replay","descriptor_sha256":descriptor_sha256,"records":selected.len(),"prefix_records":prefix_records,"stations":stations.len(),"cut_seconds":60,"restored_frontiers":restored_frontiers,"original_old_inputs_late":old_inputs_late,"post_restore_frames":frames,"corrected_frames":corrected_frames,"canonical_frames":available,"frame_lineage_and_value_hashes_sha256":format!("{:x}",digest.finalize()),"literal_retained_frames_equal_to_explicit_loss_reset":true,"processing_clocks":"same authored sample-end sequence in both numerical paths; original input clocks unchanged; actual new-process clock isolation tested separately","external_provider_contacted":false,"warning_capability":false,"qualification":"cold-progress numerical preservation against an explicit loss reset; no claim of uninterrupted state, phase accuracy, source performance, live-clock replay, latency or crash-tail recovery"});
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&output)?;
    serde_json::to_writer_pretty(file, &result)?;
    progress("complete")?;
    Ok(())
}

#[test]
fn working_profile_preserves_the_legacy_hash_and_refuses_unimplemented_tracks()
-> Result<(), Box<dyn Error>> {
    let producer = eew_protocol::ProducerIdentity {
        component: "authored-retirement-profile".to_owned(),
        build: eew_protocol::BuildIdentity {
            build_id: eew_protocol::OpaqueId::new("build_id", "authored-retirement")?,
            commit_sha: "0".repeat(40),
            version: "test".to_owned(),
            target: "authored".to_owned(),
            dirty: true,
        },
        configuration_sha256: eew_protocol::Sha256Hex::parse(&"0".repeat(64))?,
    };
    let mut finite = super::DevelopmentStationProcessor::new(producer.clone())?;
    assert_eq!(
        finite.summary().configuration_sha256,
        "38dc54bd6e8e8bea0d349a6f1d4a502d0063a01d65924c3a8d96098a91faee35"
    );
    assert!(finite.invalidate_preserving_closed_progress().is_err());
    assert!(finite.restore_closed_progress(&[]).is_err());
    let mut working = super::DevelopmentStationProcessor::new_with_working_retirement(producer)?;
    assert_ne!(
        working.summary().configuration_sha256,
        finite.summary().configuration_sha256
    );
    working.restore_closed_progress(&[])?;
    let start = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
    working.enable_motion("authored", start)?;
    assert!(working.enable_direct_nowcast(b"{}").is_err());
    let source_error = working
        .enable_source(b"{}", "authored", start)
        .expect_err("no source consumer exists for this profile");
    assert!(
        source_error
            .to_string()
            .contains("no source retirement consumer")
    );
    assert_eq!(working.working_state_statistics(), (0, 0, 0, 0));
    assert!(working.summary().failure.is_none());
    Ok(())
}

fn compare_frames(
    expected: &[DetectorInputFrame],
    actual: &[DetectorInputFrame],
    digest: &mut Sha256,
    frame_count: &mut usize,
    available: &mut usize,
) -> Result<(), Box<dyn Error>> {
    assert!(
        expected == actual,
        "original detector frames differ at frame {frame_count}"
    );
    for frame in actual {
        digest.update(serde_json::to_vec(frame.summary())?);
        *frame_count += 1;
        if frame.canonical().is_some() {
            *available += 1;
            // Nested summaries carry the existing exact value hashes as well
            // as basis/masks. Full frame equality also checks retained corrected,
            // resampled and canonical values and every original record.
        }
    }
    Ok(())
}

#[test]
#[ignore = "permitted original development session; set EEW_REGIONAL_NATURAL_SESSION and EEW_WORKING_NATURAL_RESULT; no acquisition"]
fn retained_primary_frames_are_unchanged_when_working_retirement_has_no_superseded_group()
-> Result<(), Box<dyn Error>> {
    let output = std::env::var("EEW_WORKING_NATURAL_RESULT")?;
    let progress = |stage: &str| std::fs::write(format!("{output}.progress"), stage);
    progress("verifying all original pinned files")?;
    let path = std::env::var("EEW_REGIONAL_NATURAL_SESSION")?;
    let mut session = crate::historical::verify_file_path(Path::new(&path))?;
    assert_ne!(
        session.descriptor().evidence_class,
        "synthetic_fault_injection"
    );
    let origin = session.descriptor().start_unix_nanos;
    let descriptor_sha256 = format!("{:x}", Sha256::digest(std::fs::read(&path)?));
    progress("reading original normalized archive")?;
    let archive = crate::read_session(&mut session)?;
    assert_eq!(archive.records_not_normalized(), 0);
    let mut selected: Vec<_> = archive
        .normalized()
        .iter()
        .filter(|record| {
            record.admitted_miniseed().start_time_utc().unix_nanos() >= origin
                && record
                    .admitted_miniseed()
                    .expected_next_sample_time_utc()
                    .unix_nanos()
                    <= origin + 120_000_000_000
        })
        .cloned()
        .collect();
    selected.sort_by(|a, b| {
        let (a, b) = (a.admitted_miniseed(), b.admitted_miniseed());
        (
            a.expected_next_sample_time_utc(),
            a.source().source().canonical(),
            a.start_time_utc(),
        )
            .cmp(&(
                b.expected_next_sample_time_utc(),
                b.source().source().canonical(),
                b.start_time_utc(),
            ))
    });
    assert!(!selected.is_empty());
    let config = super::development_input_config()?;
    let mut stations = BTreeMap::new();
    let mut digest = Sha256::new();
    let mut frames = 0;
    let mut available = 0;
    let mut retired = 0;
    let mut last = 0;
    for (index, record) in selected.iter().enumerate() {
        if index % 100 == 0 {
            progress(&format!(
                "comparing original record {index} of {}",
                selected.len()
            ))?;
        }
        let source = record.admitted_miniseed().source();
        let key = SeedLinkStationKey::new(source.network(), source.station())?;
        let (baseline, working, current) = stations.entry(key).or_insert_with(|| {
            (
                DetectorInputPipeline::new(config),
                DetectorInputPipeline::new(config),
                None,
            )
        });
        let end = record.admitted_miniseed().expected_next_sample_time_utc();
        let mono = u64::try_from(end.unix_nanos() - origin)?;
        let now = ManualClock::new(
            ServerReceiptTimestamp::new(end),
            MonotonicTimestamp::from_nanos(mono),
        );
        let expected = baseline.ingest(record, &now)?;
        let actual = working.ingest(record, &now)?;
        assert_eq!(expected.observation(), actual.observation());
        compare_frames(
            expected.frames(),
            actual.frames(),
            &mut digest,
            &mut frames,
            &mut available,
        )?;
        let group = ComponentGroupKey::for_record(record)?;
        retired += working.retire_superseded_metadata(&group)?.len();
        *current = Some(group);
        last = mono;
    }
    assert_eq!(stations.len(), 6);
    progress("finishing and comparing original frame arrays and state")?;
    let now = ManualClock::new(
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
            origin + i64::try_from(last + 10_000_000_000)?,
        )?),
        MonotonicTimestamp::from_nanos(last + 10_000_000_000),
    );
    for (baseline, working, current) in stations.values_mut() {
        let expected = baseline.finish(&now)?;
        let actual = working.finish(&now)?;
        compare_frames(&expected, &actual, &mut digest, &mut frames, &mut available)?;
        if let Some(current) = current {
            retired += working.retire_superseded_metadata(current)?.len();
        }
        assert_eq!(baseline.statistics(), working.statistics());
    }
    assert!(
        available > 0,
        "the original natural prefix must carry real canonical frames"
    );
    assert_eq!(
        retired, 0,
        "this test checks preservation of healthy unchanged-metadata state"
    );
    let result = json!({"schema_version":"eew.native-working-state-natural-check/1","evidence_class":"historical_scientific_replay","descriptor_sha256":descriptor_sha256,"records":selected.len(),"stations":stations.len(),"frames":frames,"canonical_frames":available,"frame_lineage_and_value_hashes_sha256":format!("{:x}",digest.finalize()),"literal_all_retained_frame_values_and_original_records_equal":true,"retirement_operations":retired,"processing_clocks":"authored sample-end order; original input clocks retained","external_provider_contacted":false,"warning_capability":false,"qualification":"unchanged-metadata natural-prefix numerical preservation only; authored tests separately exercise retirement and replay/loss edges; no phase accuracy, source, live latency or restart qualification"});
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&output)?;
    serde_json::to_writer_pretty(file, &result)?;
    progress("complete")?;
    Ok(())
}

#[test]
#[ignore = "original development archive; set EEW_REGIONAL_NATURAL_SESSION and EEW_WORKING_MOTION_RESULT"]
fn working_motion_matches_finite_measurements_and_lineage_on_original_records()
-> Result<(), Box<dyn Error>> {
    use super::DevelopmentStationProcessor;
    use eew_protocol::{
        BuildIdentity, Lifecycle, OpaqueId, ProducerIdentity, ProductKind, Sha256Hex,
    };
    let path = std::env::var("EEW_REGIONAL_NATURAL_SESSION")?;
    let output = std::env::var("EEW_WORKING_MOTION_RESULT")?;
    let descriptor = format!("{:x}", Sha256::digest(std::fs::read(&path)?));
    let mut session = crate::historical::verify_file_path(Path::new(&path))?;
    assert_ne!(
        session.descriptor().evidence_class,
        "synthetic_fault_injection"
    );
    let origin = session.descriptor().start_unix_nanos;
    let start = UtcTimestamp::from_unix_nanos(origin)?;
    let archive = crate::read_session(&mut session)?;
    let mut selected: Vec<_> = archive
        .normalized()
        .iter()
        .filter(|record| {
            let admitted = record.admitted_miniseed();
            admitted.start_time_utc().unix_nanos() >= origin
                && admitted.expected_next_sample_time_utc().unix_nanos() <= origin + 45_000_000_000
        })
        .collect();
    selected.sort_by_cached_key(|r| {
        (
            r.admitted_miniseed().expected_next_sample_time_utc(),
            r.summary().canonical_source,
        )
    });
    let make_clock = |elapsed: i64| -> Result<ManualClock, Box<dyn Error>> {
        // Authored 20x delivery schedule for conformance with original sample times.
        let elapsed = elapsed / 20;
        Ok(ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(
                origin + 60_000_000_000 + elapsed,
            )?),
            MonotonicTimestamp::from_nanos(u64::try_from(elapsed)?),
        ))
    };
    let producer = ProducerIdentity {
        component: "retained.stations".to_owned(),
        build: BuildIdentity {
            build_id: OpaqueId::new("build_id", "working.motion")?,
            commit_sha: "0".repeat(40),
            version: "check".to_owned(),
            target: "local".to_owned(),
            dirty: true,
        },
        configuration_sha256: Sha256Hex::parse(&"0".repeat(64))?,
    };
    let mut stations = BTreeMap::new();
    let mut comparisons = 0;
    let mut available = [0; 2];
    let mut digest = Sha256::new();
    let mut compare = |expected: Vec<eew_protocol::ProductEnvelope>,
                       actual: Vec<eew_protocol::ProductEnvelope>|
     -> Result<(), Box<dyn Error>> {
        let motion = |products: Vec<eew_protocol::ProductEnvelope>| {
            products
                .into_iter()
                .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
                .collect::<Vec<_>>()
        };
        let expected = motion(expected);
        let actual = motion(actual);
        assert_eq!(expected.len(), actual.len());
        for (expected, actual) in expected.into_iter().zip(actual) {
            assert_eq!(expected.lifecycle, actual.lifecycle);
            assert_eq!(expected.revision, actual.revision);
            assert_eq!(expected.created_utc, actual.created_utc);
            assert_eq!(expected.expiry_utc, actual.expiry_utc);
            assert_eq!(expected.lineage, actual.lineage);
            assert_ne!(expected.product_id, actual.product_id);
            let mut reference = expected.payload;
            let mut observed = actual.payload;
            for field in ["observation_id", "pipeline_configuration_sha256"] {
                assert_ne!(
                    reference
                        .as_object_mut()
                        .ok_or("finite motion object")?
                        .remove(field),
                    observed
                        .as_object_mut()
                        .ok_or("working motion object")?
                        .remove(field)
                );
            }
            assert_eq!(reference, observed);
            if actual.lifecycle == Lifecycle::Active {
                comparisons += 1;
                available[0] += usize::from(observed["pga"]["peaks"].is_object());
                available[1] += usize::from(observed["pgv"]["peaks"].is_object());
                digest.update(serde_json::to_vec(&observed)?);
            }
        }
        Ok(())
    };
    for r in &selected {
        let admitted = r.admitted_miniseed();
        let source = admitted.source();
        let key = SeedLinkStationKey::new(source.network(), source.station())?;
        let (finite, working) = match stations.entry(key) {
            std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::btree_map::Entry::Vacant(e) => {
                let mut finite = DevelopmentStationProcessor::new(producer.clone())?;
                let mut working =
                    DevelopmentStationProcessor::new_with_working_retirement(producer.clone())?;
                finite.enable_motion("retained.motion", start)?;
                working.enable_motion("retained.motion", start)?;
                e.insert((finite, working))
            }
        };
        let clock = make_clock(admitted.expected_next_sample_time_utc().unix_nanos() - origin)?;
        compare(finite.ingest(r, &clock)?, working.ingest(r, &clock)?)?;
    }
    let now = make_clock(60_000_000_000)?;
    for (finite, working) in stations.values_mut() {
        compare(finite.finish(&now)?, working.finish(&now)?)?;
    }
    assert_eq!(stations.len(), 6);
    assert!(
        available.iter().all(|n| *n > 0),
        "available counts {available:?}"
    );
    let file = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(output)?;
    serde_json::to_writer_pretty(
        file,
        &json!({"source_descriptor_sha256":descriptor,"stations":stations.len(),"records":selected.len(),"motion_windows":comparisons,"pga_available":available[0],"pgv_available":available[1],"comparable_motion_payloads_sha256":format!("{:x}",digest.finalize()),"evidence_class":"historical_scientific_replay","clock_boundary":"authored 20x delivery progression beginning 60 s after the archive origin; original sample and transport times retained","comparison":"Equal complete payload except explicitly distinct observation ID and station pipeline configuration identity. Same source lineage, publication/expiry times, revision and lifecycle.","provider_contacted":false,"warning_capability":false}),
    )?;
    Ok(())
}
