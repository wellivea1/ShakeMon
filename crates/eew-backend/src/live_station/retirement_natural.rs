//! Permitted retained-input check; no acquisition, tuning or phase labels.

use std::{collections::BTreeMap, error::Error, path::Path};

use eew_core::{ComponentGroupKey, DetectorInputFrame, DetectorInputPipeline, ManualClock};
use eew_domain::{MonotonicTimestamp, ServerReceiptTimestamp, UtcTimestamp};
use eew_ingest::SeedLinkStationKey;
use serde_json::json;
use sha2::{Digest, Sha256};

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
    let mut working = super::DevelopmentStationProcessor::new_with_working_retirement(producer)?;
    assert_ne!(
        working.summary().configuration_sha256,
        finite.summary().configuration_sha256
    );
    let start = UtcTimestamp::from_unix_nanos(1_800_000_000_000_000_000)?;
    assert!(working.enable_motion("authored", start).is_err());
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
    let config = super::configuration()?;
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
