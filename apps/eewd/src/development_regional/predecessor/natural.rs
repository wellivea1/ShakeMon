//! Natural-record interval conformance only. The cut is authored; it is not a
//! claim of confirmed processing, scientific replay, transport or latency.

use std::{collections::BTreeSet, path::Path};

use anyhow::{Context, Result, ensure};
use eew_core::ComponentGroupKey;
use eew_domain::UtcTimestamp;
use serde_json::json;
use sha2::{Digest, Sha256};

#[test]
#[ignore = "permitted retained development input; set EEW_REGIONAL_NATURAL_SESSION and EEW_CHECKPOINT_NATURAL_RESULT; no acquisition"]
fn original_natural_intervals_preserve_confirmed_old_and_future_input_around_unknown_cuts()
-> Result<()> {
    let descriptor = std::env::var("EEW_REGIONAL_NATURAL_SESSION")?;
    let output = std::env::var("EEW_CHECKPOINT_NATURAL_RESULT")?;
    let mut session = eew_backend::historical::verify_file_path(Path::new(&descriptor))?;
    ensure!(
        session.descriptor().evidence_class != "synthetic_fault_injection",
        "natural development input required"
    );
    let origin = session.descriptor().start_unix_nanos;
    let confirmed = UtcTimestamp::from_unix_nanos(
        origin
            .checked_add(60_000_000_000)
            .context("authored cut overflow")?,
    )?;
    let archive = eew_backend::read_session(&mut session)?;
    ensure!(
        archive.records_not_normalized() == 0 && archive.records_beyond_detection_limit() == 0,
        "natural archive preparation incomplete"
    );
    let mut records: Vec<_> = archive
        .normalized()
        .iter()
        .filter(|record| {
            let input = record.admitted_miniseed();
            input.start_time_utc().unix_nanos() >= origin
                && input.expected_next_sample_time_utc().unix_nanos() <= origin + 120_000_000_000
        })
        .collect();
    records.sort_by_key(|record| {
        (
            record.admitted_miniseed().expected_next_sample_time_utc(),
            record.admitted_miniseed().source().source().canonical(),
            record.admitted_miniseed().start_time_utc(),
        )
    });
    let mut cuts = Vec::<(ComponentGroupKey, UtcTimestamp)>::new();
    for record in &records {
        let group = ComponentGroupKey::for_record(record)?;
        if record.admitted_miniseed().expected_next_sample_time_utc() > confirmed
            && !cuts
                .iter()
                .any(|(instrument, _)| instrument.same_delivery_instrument(&group))
        {
            let end = record
                .admitted_miniseed()
                .expected_next_sample_time_utc()
                .unix_nanos();
            let rounded = end
                .checked_add(999_999_999)
                .context("authored interval overflow")?
                .div_euclid(1_000_000_000)
                * 1_000_000_000;
            cuts.push((group, UtcTimestamp::from_unix_nanos(rounded)?));
        }
    }
    ensure!(
        cuts.len() == 6,
        "expected original six-instrument development prefix"
    );
    let mut old = 0_usize;
    let mut withheld = 0_usize;
    let mut later = 0_usize;
    let mut crossing_cut = 0_usize;
    let mut stations = BTreeSet::new();
    let mut input_identity = Sha256::new();
    let mut retained_identity = Sha256::new();
    for record in &records {
        let group = ComponentGroupKey::for_record(record)?;
        let input = record.admitted_miniseed();
        stations.insert((group.network().to_owned(), group.station().to_owned()));
        let (_, before) = cuts
            .iter()
            .find(|(instrument, _)| instrument.same_delivery_instrument(&group))
            .context("natural instrument cut")?;
        // Independent interval oracle: wholly confirmed input and packets starting
        // at/after the authored cutoff are retained. Every crossing packet is lost
        // as a whole, with original samples, clocks and identities unmodified.
        let keep =
            input.expected_next_sample_time_utc() <= confirmed || input.start_time_utc() >= *before;
        let actual = super::overlaps_unknown_input(&group, *before, Some(confirmed), record)?;
        ensure!(
            actual != keep,
            "natural interval admission differs from the interval oracle"
        );
        for (other, _) in &cuts {
            if !other.same_delivery_instrument(&group) {
                ensure!(
                    !super::overlaps_unknown_input(other, *before, Some(confirmed), record)?,
                    "another natural station acquired this instrument's unknown cutoff"
                );
            }
        }
        let summary = serde_json::to_vec(&record.summary())?;
        input_identity.update(&summary);
        if actual {
            withheld += 1;
            crossing_cut += usize::from(input.start_time_utc() < confirmed);
        } else {
            retained_identity.update(&summary);
            if input.expected_next_sample_time_utc() <= confirmed {
                old += 1;
            } else {
                later += 1;
            }
        }
    }
    ensure!(
        old > 0 && withheld > 0 && later > 0,
        "natural input must exercise each admission boundary"
    );
    let result = json!({"schema_version":"eew.checkpoint-natural-interval-check/1","evidence_class":"component_only",
        "input_class":"original retained natural development archive","descriptor_sha256":format!("{:x}",Sha256::digest(std::fs::read(descriptor)?)),
        "records":records.len(),"stations":stations.len(),"instrument_cuts":cuts.len(),"authored_confirmed_before_utc":confirmed,
        "confirmed_old_packets_retained":old,"unknown_packets_wholly_withheld":withheld,"packets_crossing_authored_confirmed_cut":crossing_cut,
        "later_packets_retained":later,"original_normalization_summaries_sha256":format!("{:x}",input_identity.finalize()),
        "retained_normalization_summaries_sha256":format!("{:x}",retained_identity.finalize()),"interval_oracle_equal":true,
        "external_provider_contacted":false,"warning_capability":false,
        "qualification":"natural original sample-interval admission conformance against an authored UTC cut only; raw witness recovery and new clocks are separate authored TCP checks; no native frame, phase, replay-completeness, source or latency claim"});
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?;
    serde_json::to_writer_pretty(file, &result)?;
    Ok(())
}
