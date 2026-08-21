//! Evidence that one admitted record is one allocation, however many windows
//! it reaches.
//!
//! ADR-0034 describes a component slice as a semantic reference into an
//! immutable record. The implementation held the record by value instead, so a
//! record covering eight one-second windows existed eight times — decoded and
//! physical sample buffers included — and channel grouping and representative
//! selection copied it again. Configured caps bounded the total, so nothing
//! failed; the representation was simply not the one the decision describes,
//! and the coverage-watermark stager retains windows longer, which multiplies
//! exactly this.
//!
//! These tests check the property directly, by pointer identity rather than by
//! measuring memory: a measurement would be a threshold someone later relaxes,
//! and `Arc::ptr_eq` is either true or it is not.

use std::{collections::BTreeSet, error::Error, sync::Arc};

use eew_domain::MonotonicTimestamp;
use eew_ingest::AdmittedStationXmlSnapshot;

use crate::{
    AssembledComponentWindow, ComponentAssembler, ComponentAssemblyConfig,
    NormalizedWaveformRecord,
    chain_invariance_tests::{CHANNELS, normalized_record, snapshot},
};

/// A deterministic ramp, so a record's samples are distinguishable.
fn samples(first: usize, count: usize) -> Result<Vec<i32>, Box<dyn Error>> {
    (0..count)
        .map(|offset| Ok(i32::try_from(first.checked_add(offset).ok_or("overflow")?)?))
        .collect()
}

fn config() -> Result<ComponentAssemblyConfig, Box<dyn Error>> {
    Ok(ComponentAssemblyConfig::new(
        250_000_000,
        64,
        256,
        64,
        32,
        128,
        512,
    )?)
}

fn record(
    metadata: &AdmittedStationXmlSnapshot,
    channel: &str,
    first_sample_index: usize,
    count: usize,
    sequence: u64,
) -> Result<Arc<NormalizedWaveformRecord>, Box<dyn Error>> {
    normalized_record(
        metadata,
        "OWN01",
        channel,
        first_sample_index,
        &samples(first_sample_index, count)?,
        sequence,
        "session-own",
    )
}

/// Every backing allocation a window can reach, by pointer.
fn backing_pointers(window: &AssembledComponentWindow) -> BTreeSet<usize> {
    let mut pointers = BTreeSet::new();
    for slice in window.slices() {
        pointers.insert(Arc::as_ptr(slice.shared_record()) as usize);
    }
    for channel in window.channels() {
        for slice in channel.slices() {
            pointers.insert(Arc::as_ptr(slice.shared_record()) as usize);
        }
    }
    for record in window.records() {
        pointers.insert(Arc::as_ptr(record) as usize);
    }
    for record in window.representative_records() {
        pointers.insert(Arc::as_ptr(record) as usize);
    }
    pointers
}

#[test]
fn one_record_covering_many_windows_has_one_backing_allocation() -> Result<(), Box<dyn Error>> {
    // The defect, stated as a property. Eight seconds of samples at 100 Hz fan
    // out across eight windows; the record behind them is one object.
    let metadata = snapshot("OWN01")?;
    let long = record(&metadata, "HHZ", 0, 800, 1)?;
    let expected = Arc::as_ptr(&long) as usize;

    let mut assembler = ComponentAssembler::new(config()?);
    assembler.ingest(&long, MonotonicTimestamp::from_nanos(0))?;

    let statistics = assembler.statistics();
    assert_eq!(statistics.pending_windows, 8, "premise: eight windows");
    assert_eq!(
        statistics.pending_records, 1,
        "one record fanned out into eight separate allocations"
    );
    assert_eq!(
        statistics.pending_slice_references, 8,
        "premise: the record is referenced once per window"
    );
    // The samples are counted once, not once per reference.
    assert_eq!(statistics.retained_record_samples, 800);

    let emitted = assembler.finish()?;
    assert_eq!(emitted.len(), 8);
    for window in &emitted {
        let pointers = backing_pointers(window);
        assert_eq!(
            pointers,
            BTreeSet::from([expected]),
            "a window reached a record other than the one that was admitted"
        );
    }
    Ok(())
}

#[test]
fn several_records_covering_one_window_have_one_allocation_each() -> Result<(), Box<dyn Error>> {
    // The mirror case. Three components, each reached through a record
    // boundary inside the window: six contributions, six backing records, and
    // no copies.
    let metadata = snapshot("OWN01")?;
    let mut admitted = Vec::new();
    let mut sequence = 1;
    for channel in CHANNELS {
        // A record boundary inside the window: two records per channel, six in
        // total, all reaching the same one-second interval.
        admitted.push(record(&metadata, channel, 0, 60, sequence)?);
        sequence += 1;
        admitted.push(record(&metadata, channel, 60, 40, sequence)?);
        sequence += 1;
    }
    let expected: BTreeSet<usize> = admitted
        .iter()
        .map(|record| Arc::as_ptr(record) as usize)
        .collect();

    let mut assembler = ComponentAssembler::new(config()?);
    for record in &admitted {
        assembler.ingest(record, MonotonicTimestamp::from_nanos(0))?;
    }

    let statistics = assembler.statistics();
    assert_eq!(statistics.pending_windows, 1);
    assert_eq!(statistics.pending_records, 6);
    assert_eq!(statistics.pending_slice_references, 6);
    assert_eq!(statistics.retained_record_samples, 300);

    let mut emitted = assembler.finish()?;
    assert_eq!(emitted.len(), 1);
    let window = emitted.remove(0);
    assert_eq!(backing_pointers(&window), expected);
    Ok(())
}

#[test]
fn every_view_of_a_window_shares_the_same_allocations() -> Result<(), Box<dyn Error>> {
    // Flat slices, channel slices, contributors and representatives are four
    // views of one set of records. If any of them copied, this would be four
    // sets of pointers rather than one.
    let metadata = snapshot("OWN01")?;
    let mut assembler = ComponentAssembler::new(config()?);
    let mut sequence = 1;
    let mut admitted = Vec::new();
    for channel in CHANNELS {
        let first = record(&metadata, channel, 0, 60, sequence)?;
        sequence += 1;
        let second = record(&metadata, channel, 60, 40, sequence)?;
        sequence += 1;
        assembler.ingest(&first, MonotonicTimestamp::from_nanos(0))?;
        assembler.ingest(&second, MonotonicTimestamp::from_nanos(0))?;
        admitted.push(first);
        admitted.push(second);
    }
    let mut emitted = assembler.finish()?;
    assert_eq!(emitted.len(), 1);
    let window = emitted.remove(0);

    let flat: BTreeSet<usize> = window
        .slices()
        .iter()
        .map(|slice| Arc::as_ptr(slice.shared_record()) as usize)
        .collect();
    let by_channel: BTreeSet<usize> = window
        .channels()
        .iter()
        .flat_map(|channel| channel.slices())
        .map(|slice| Arc::as_ptr(slice.shared_record()) as usize)
        .collect();
    let contributors: BTreeSet<usize> = window
        .records()
        .iter()
        .map(|record| Arc::as_ptr(record) as usize)
        .collect();
    let representatives: BTreeSet<usize> = window
        .representative_records()
        .iter()
        .map(|record| Arc::as_ptr(record) as usize)
        .collect();
    let admitted_pointers: BTreeSet<usize> = admitted
        .iter()
        .map(|record| Arc::as_ptr(record) as usize)
        .collect();

    assert_eq!(flat, admitted_pointers);
    assert_eq!(by_channel, admitted_pointers);
    assert_eq!(contributors, admitted_pointers);
    assert!(
        representatives.is_subset(&admitted_pointers),
        "a representative is one of the contributors, not a copy of one"
    );
    Ok(())
}

#[test]
fn every_unique_contributor_is_returned_once_in_a_deterministic_order() -> Result<(), Box<dyn Error>>
{
    // The API correction. `records()` promised every contributing record and
    // returned one representative per channel, so a channel reached through two
    // records reported one and a consumer counting evidence undercounted it.
    let metadata = snapshot("OWN01")?;
    let mut assembler = ComponentAssembler::new(config()?);
    let mut sequence = 1;
    for channel in CHANNELS {
        for (first, count) in [(0_usize, 40_usize), (40, 30), (70, 30)] {
            let record = record(&metadata, channel, first, count, sequence)?;
            sequence += 1;
            assembler.ingest(&record, MonotonicTimestamp::from_nanos(0))?;
        }
    }
    let mut emitted = assembler.finish()?;
    assert_eq!(emitted.len(), 1);
    let window = emitted.remove(0);

    // Nine records reached one window: three channels, three records each.
    assert_eq!(window.records().len(), 9);
    assert_eq!(window.representative_records().len(), 3);

    let identifiers: Vec<&str> = window
        .records()
        .iter()
        .map(|record| record.capture().record_id.as_str())
        .collect();
    let unique: BTreeSet<&str> = identifiers.iter().copied().collect();
    assert_eq!(unique.len(), identifiers.len(), "a contributor repeated");

    // Canonical source, then capture record id. Stable across runs, and stable
    // against the order the records happened to arrive in.
    let mut sorted = window
        .records()
        .iter()
        .map(|record| {
            (
                record
                    .admitted_miniseed()
                    .source()
                    .source()
                    .canonical()
                    .to_owned(),
                record.capture().record_id.clone(),
            )
        })
        .collect::<Vec<_>>();
    let observed = sorted.clone();
    sorted.sort();
    assert_eq!(observed, sorted, "contributors were not in canonical order");
    Ok(())
}

#[test]
fn a_backing_record_is_released_when_the_last_dependent_window_is_dropped()
-> Result<(), Box<dyn Error>> {
    // Shared ownership only helps if it also ends. A handle the assembler never
    // releases is a leak with a nicer name.
    let metadata = snapshot("OWN01")?;
    let long = record(&metadata, "HHZ", 0, 300, 1)?;
    assert_eq!(Arc::strong_count(&long), 1);

    let mut assembler = ComponentAssembler::new(config()?);
    assembler.ingest(&long, MonotonicTimestamp::from_nanos(0))?;
    assert!(
        Arc::strong_count(&long) > 1,
        "the assembler retained nothing"
    );

    let emitted = assembler.finish()?;
    assert_eq!(emitted.len(), 3);
    drop(assembler);
    assert!(
        Arc::strong_count(&long) > 1,
        "the emitted windows must still hold the evidence"
    );

    drop(emitted);
    assert_eq!(
        Arc::strong_count(&long),
        1,
        "a window was dropped and the record it referenced was not released"
    );
    Ok(())
}

#[test]
fn maximum_legal_fan_out_does_not_multiply_the_sample_buffers() -> Result<(), Box<dyn Error>> {
    // The bound that matters. At the configured fan-out limit the old
    // representation held one copy of the decoded samples per covered window;
    // the accounting now shows one per record regardless of fan-out.
    let metadata = snapshot("OWN01")?;
    let configured = config()?;
    let windows = configured.max_windows_per_record().min(60);
    let count = windows.checked_mul(100).ok_or("sample count overflow")?;
    let wide = record(&metadata, "HHZ", 0, count, 1)?;

    let mut assembler = ComponentAssembler::new(configured);
    assembler.ingest(&wide, MonotonicTimestamp::from_nanos(0))?;

    let statistics = assembler.statistics();
    assert_eq!(statistics.pending_windows, windows);
    assert_eq!(statistics.pending_slice_references, windows);
    assert_eq!(
        statistics.pending_records, 1,
        "fan-out multiplied the backing records"
    );
    assert_eq!(
        statistics.retained_record_samples, count,
        "fan-out multiplied the retained samples"
    );
    assert_eq!(
        statistics.estimated_retained_sample_bytes,
        count.saturating_mul(8)
    );
    Ok(())
}

#[test]
fn retained_state_stays_inside_the_configured_caps() -> Result<(), Box<dyn Error>> {
    // Bounded state is not new; reporting what is retained is. These are the
    // numbers a reader needs in order to tell "bounded" from "small".
    let metadata = snapshot("OWN01")?;
    let configured = config()?;
    let mut assembler = ComponentAssembler::new(configured);
    let mut sequence = 1;
    for channel in CHANNELS {
        for start in (0..500).step_by(100) {
            let record = record(&metadata, channel, start, 100, sequence)?;
            sequence += 1;
            assembler.ingest(&record, MonotonicTimestamp::from_nanos(0))?;
        }
    }

    let statistics = assembler.statistics();
    assert!(statistics.pending_records <= configured.max_pending_records());
    assert!(statistics.pending_windows <= configured.max_pending_windows());
    assert!(statistics.tracked_groups <= configured.max_tracked_groups());
    assert!(statistics.tracked_streams <= configured.max_tracked_streams());
    // Every reference is a reference to something retained.
    assert!(statistics.pending_slice_references >= statistics.pending_records);
    assert_eq!(statistics.retained_record_samples, 15 * 100);
    Ok(())
}

#[test]
fn one_record_is_admitted_once_however_many_windows_it_reaches() -> Result<(), Box<dyn Error>> {
    // Duplicate rejection still works on the shared representation: a second
    // admission of the same capture is a duplicate, not a second allocation.
    let metadata = snapshot("OWN01")?;
    let shared = record(&metadata, "HHZ", 0, 300, 1)?;
    let mut assembler = ComponentAssembler::new(config()?);
    assembler.ingest(&shared, MonotonicTimestamp::from_nanos(0))?;
    let repeat = assembler.ingest(&shared, MonotonicTimestamp::from_nanos(0))?;
    assert!(matches!(
        repeat.observation().disposition,
        crate::ComponentInputDisposition::Duplicate
    ));
    assert_eq!(assembler.statistics().pending_records, 1);
    assert_eq!(assembler.statistics().pending_slice_references, 3);
    Ok(())
}
