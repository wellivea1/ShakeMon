//! Reading a verified session's waveform objects into sample runs.
//!
//! The bridge between a session descriptor and the viewport service. It walks
//! the miniSEED records in a verified file, admits each one, and turns it into
//! a [`SampleRun`] the viewport service can partition.
//!
//! It reads counts, and says so. Turning counts into ground motion needs the
//! instrument response and the DSP chain, and a viewport labelled
//! `physical_scaled` that was actually counts would be a silent unit change of
//! exactly the kind this project refuses. What is offered is what was admitted.

use std::collections::BTreeMap;

use eew_ingest::{MiniSeedLimits, MiniSeedSamples, admit_miniseed};

use crate::{
    BackendError,
    historical::{ReferenceKind, VerifiedFile, VerifiedSession},
    waveform::SampleRun,
};

/// The most records read from one object.
///
/// A day of 100 Hz data is roughly twelve thousand records per channel. This
/// allows an order of magnitude more, and bounds the work one session can ask
/// for regardless of what a caller points at.
pub const MAX_RECORDS_PER_OBJECT: usize = 200_000;

/// What was read, and what could not be.
#[derive(Clone, Debug, Default)]
pub struct ArchiveRead {
    /// Runs by canonical source, in file order.
    runs: BTreeMap<String, Vec<SampleRun>>,
    /// Records that would not admit, by the reason they gave.
    ///
    /// Counted rather than dropped silently. A channel that quietly lost half
    /// its records would look like a channel with half as much data.
    refused: BTreeMap<String, usize>,
    records_read: usize,
}

impl ArchiveRead {
    /// The runs for one channel, in the order they were read.
    #[must_use]
    pub fn runs_for(&self, canonical_source: &str) -> &[SampleRun] {
        self.runs
            .get(canonical_source)
            .map_or(&[], |runs| runs.as_slice())
    }

    /// Every channel that produced at least one run.
    #[must_use]
    pub fn channels(&self) -> Vec<&str> {
        self.runs.keys().map(String::as_str).collect()
    }

    /// The newest instant any admitted sample covers.
    ///
    /// The basis for data age. It is the end of the latest run rather than the
    /// start: a run that began an hour ago and covers the last second is not
    /// an hour old, and reporting its start would make a current feed look
    /// stale.
    #[must_use]
    pub fn newest_data_nanos(&self) -> Option<i64> {
        self.runs
            .values()
            .flatten()
            .filter_map(SampleRun::end_exclusive_nanos)
            .max()
    }

    /// How many records were admitted.
    #[must_use]
    pub const fn records_read(&self) -> usize {
        self.records_read
    }

    /// How many records were refused, and why.
    #[must_use]
    pub const fn refused(&self) -> &BTreeMap<String, usize> {
        &self.refused
    }

    /// The total refused count.
    #[must_use]
    pub fn refused_count(&self) -> usize {
        self.refused.values().sum()
    }
}

/// Reads every waveform object a verified session references.
///
/// # Errors
///
/// Returns [`BackendError`] when a referenced file cannot be read. A record
/// that will not admit is counted rather than fatal: one bad record in a day of
/// data should not cost the day.
pub fn read_session(session: &mut VerifiedSession) -> Result<ArchiveRead, BackendError> {
    let (session_start, session_end) =
        session
            .span()
            .map_err(|error| BackendError::HistoricalSessionInvalid {
                reason: error.to_string(),
            })?;
    let declared_channels = session.descriptor().channels.clone();
    let mut read = ArchiveRead::default();
    for file in session.files_mut() {
        let bytes =
            file.take_verified_bytes()
                .ok_or_else(|| BackendError::VerifiedBytesConsumed {
                    path: file.reference.path.display().to_string(),
                })?;
        if file.reference.kind == ReferenceKind::WaveformObject {
            read_object(file, &bytes, session_start, session_end, &mut read)?;
        }
    }
    for canonical_source in declared_channels {
        if read.runs_for(&canonical_source).is_empty() {
            return Err(BackendError::ArchiveChannelEmpty { canonical_source });
        }
    }
    Ok(read)
}

fn read_object(
    file: &VerifiedFile,
    bytes: &[u8],
    session_start: eew_domain::UtcTimestamp,
    session_end: eew_domain::UtcTimestamp,
    read: &mut ArchiveRead,
) -> Result<(), BackendError> {
    let declared_source = file.reference.canonical_source.as_deref().ok_or_else(|| {
        BackendError::ArchiveSourceMismatch {
            path: file.reference.path.display().to_string(),
            declared: "no canonical source".to_owned(),
            observed: "waveform bytes".to_owned(),
        }
    })?;
    let mut walker = eew_core::ArchiveRecordWalker::new(bytes);
    let mut taken = 0_usize;
    while let Some(next) = walker.next_record() {
        if taken >= MAX_RECORDS_PER_OBJECT {
            // Bounded, and the bound is visible: a truncated read that looked
            // like a short file would misrepresent the session.
            *read
                .refused
                .entry("record limit reached".to_owned())
                .or_default() += 1;
            break;
        }
        taken += 1;
        let (_ordinal, record_bytes) = match next {
            Ok(record) => record,
            Err(error) => {
                *read.refused.entry(error.to_string()).or_default() += 1;
                break;
            }
        };
        match admit_miniseed(record_bytes, MiniSeedLimits::default()) {
            Ok(admitted) => {
                let source = admitted.source().source().canonical().to_owned();
                if source != declared_source {
                    return Err(BackendError::ArchiveSourceMismatch {
                        path: file.reference.path.display().to_string(),
                        declared: declared_source.to_owned(),
                        observed: source,
                    });
                }
                let values = counts_of(admitted.samples());
                if values.is_empty() {
                    continue;
                }
                let run = SampleRun {
                    start_utc: admitted.start_time_utc(),
                    sample_rate_hz: admitted.effective_sample_rate_hz(),
                    values,
                };
                if run.start_utc >= session_end
                    || run
                        .end_exclusive_nanos()
                        .is_some_and(|end| end <= session_start.unix_nanos())
                {
                    continue;
                }
                read.records_read += 1;
                read.runs.entry(source).or_default().push(run);
            }
            Err(error) => {
                *read.refused.entry(error.to_string()).or_default() += 1;
            }
        }
    }
    Ok(())
}

/// The record's samples as counts.
///
/// Every encoding becomes `f64` for one reason: the viewport service
/// partitions and compares, and doing that per encoding would be three copies
/// of the same arithmetic. The values are still counts, and the viewport says
/// so.
fn counts_of(samples: &MiniSeedSamples) -> Vec<f64> {
    match samples {
        MiniSeedSamples::Integer(values) => values.iter().copied().map(f64::from).collect(),
        MiniSeedSamples::Float32(values) => values.iter().copied().map(f64::from).collect(),
        MiniSeedSamples::Float64(values) => values.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::{ArchiveRead, counts_of};
    use eew_ingest::MiniSeedSamples;

    #[test]
    fn every_encoding_becomes_counts_without_losing_a_value() {
        assert_eq!(
            counts_of(&MiniSeedSamples::Integer(vec![-3, 0, 7])),
            vec![-3.0, 0.0, 7.0]
        );
        assert_eq!(
            counts_of(&MiniSeedSamples::Float32(vec![1.5, -2.25])),
            vec![1.5, -2.25]
        );
        assert_eq!(
            counts_of(&MiniSeedSamples::Float64(vec![1.0e10, -1.0e-10])),
            vec![1.0e10, -1.0e-10]
        );
        // An integer count converts exactly: `f64` holds every `i32`.
        assert_eq!(
            counts_of(&MiniSeedSamples::Integer(vec![i32::MAX, i32::MIN])),
            vec![f64::from(i32::MAX), f64::from(i32::MIN)]
        );
    }

    #[test]
    fn an_empty_read_reports_nothing_rather_than_pretending() {
        let read = ArchiveRead::default();
        assert!(read.channels().is_empty());
        assert_eq!(read.records_read(), 0);
        assert_eq!(read.refused_count(), 0);
        // A channel nobody read has no runs, which is different from a channel
        // that read zero-length runs.
        assert!(read.runs_for("FDSN:XF_TEST_00_H_H_Z").is_empty());
    }
}
