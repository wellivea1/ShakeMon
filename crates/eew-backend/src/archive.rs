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
    external_phases: Vec<crate::external_phase::HistoricalPhaseInput>,
    pdr_response: Option<eew_core::PdrResponseCoefficients>,
    /// Runs by canonical source, in file order.
    runs: BTreeMap<String, Vec<SampleRun>>,
    /// The same records, normalized against the session's own StationXML.
    ///
    /// Retained separately from the runs because they are a different product:
    /// a run is counts for a viewport to draw, and a normalized record is the
    /// scientific input a detector consumes. Bounded by
    /// [`crate::detection::MAX_DETECTION_RECORDS`], with the overflow counted
    /// rather than dropped, so a detection result computed from a prefix of a
    /// session cannot be mistaken for one from all of it.
    normalized: Vec<std::sync::Arc<eew_core::NormalizedWaveformRecord>>,
    records_beyond_detection_limit: u64,
    records_not_normalized: u64,
    metadata_refusals: Vec<String>,
    /// Records that would not admit, by the reason they gave.
    ///
    /// Counted rather than dropped silently. A channel that quietly lost half
    /// its records would look like a channel with half as much data.
    refused: BTreeMap<String, usize>,
    records_read: usize,
}

impl ArchiveRead {
    /// External uncertain references and exact metadata admission/refusal.
    /// Retrospective onset times imply no receipt or availability clock.
    #[must_use]
    pub fn external_phases(&self) -> &[crate::external_phase::HistoricalPhaseInput] {
        &self.external_phases
    }

    pub(crate) fn pdr_response(&self) -> Option<&eew_core::PdrResponseCoefficients> {
        self.pdr_response.as_ref()
    }

    /// Positions of metadata epochs actually joined to archived records. Both bounds
    /// are clipped to the recording, so older epochs cannot locate later channels.
    pub(crate) fn channel_geography(
        &self,
        descriptor: &crate::historical::HistoricalSession,
    ) -> Vec<serde_json::Value> {
        let mut epochs = BTreeMap::new();
        for record in &self.normalized {
            let epoch = record.metadata().epoch();
            let source = epoch.source().canonical();
            let key = (source, epoch.snapshot_sha256(), epoch.epoch_sha256());
            let start = epoch
                .start_utc()
                .unix_nanos()
                .max(i128::from(descriptor.start_unix_nanos));
            let session_end = i128::from(descriptor.end_exclusive_unix_nanos);
            let end = epoch
                .end_utc()
                .map_or(session_end, |t| t.unix_nanos().min(session_end));
            if start >= end {
                continue;
            }
            // A nonempty intersection lies inside the descriptor's i64 time interval.
            if let (Ok(start), Ok(end)) = (i64::try_from(start), i64::try_from(end)) {
                epochs.entry(key).or_insert_with(|| {
                    serde_json::json!({
                        "source": source,
                        "latitude": epoch.latitude_degrees(),
                        "longitude": epoch.longitude_degrees(),
                        "start_unix_nanos": start,
                        "end_exclusive_unix_nanos": end,
                        "snapshot_sha256": epoch.snapshot_sha256().to_hex(),
                        "epoch_sha256": epoch.epoch_sha256().to_hex()
                    })
                });
            }
        }
        epochs.into_values().collect()
    }

    /// The normalized records, for the detector path.
    #[must_use]
    pub fn normalized(&self) -> &[std::sync::Arc<eew_core::NormalizedWaveformRecord>] {
        &self.normalized
    }

    /// Records the session held that the detection limit excluded.
    #[must_use]
    pub const fn records_beyond_detection_limit(&self) -> u64 {
        self.records_beyond_detection_limit
    }

    /// Station metadata documents that would not admit, and why.
    #[must_use]
    pub fn metadata_refusals(&self) -> &[String] {
        &self.metadata_refusals
    }

    /// Records that admitted but would not normalize.
    ///
    /// Normally a channel no admitted StationXML epoch covers, which is a
    /// session problem rather than a detector one.
    #[must_use]
    pub const fn records_not_normalized(&self) -> u64 {
        self.records_not_normalized
    }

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
    read_session_cancellable(session, &|| false)
}

pub(crate) fn read_session_cancellable(
    session: &mut VerifiedSession,
    cancelled: &dyn Fn() -> bool,
) -> Result<ArchiveRead, BackendError> {
    crate::preparation::checkpoint(cancelled)?;
    // Metadata first, and in its own pass. A file's verified bytes can be taken
    // exactly once, and the records cannot be normalized against StationXML
    // that has not been admitted yet.
    let metadata = crate::detection::admit_session_metadata(session)?;
    let descriptor = session.descriptor().clone();
    let (session_start, session_end) =
        session
            .span()
            .map_err(|error| BackendError::HistoricalSessionInvalid {
                reason: error.to_string(),
            })?;
    let declared_channels = session.descriptor().channels.clone();
    let mut read = ArchiveRead {
        metadata_refusals: metadata.refusals.clone(),
        pdr_response: session.pdr_response().cloned(),
        ..ArchiveRead::default()
    };
    for file in session.files_mut() {
        crate::preparation::checkpoint(cancelled)?;
        // The metadata pass above already took its own files' bytes, and a
        // file's verified bytes can be taken exactly once.
        if matches!(
            file.reference.kind,
            ReferenceKind::StationMetadata | ReferenceKind::ReviewedJmaIntensities
        ) {
            continue;
        }
        if let Some(phases) = file.external_phases() {
            read.external_phases.extend(crate::external_phase::resolve(
                &descriptor,
                phases,
                &metadata.snapshots,
                cancelled,
            )?);
        }
        let bytes =
            file.take_verified_bytes()
                .ok_or_else(|| BackendError::VerifiedBytesConsumed {
                    path: file.reference.path.display().to_string(),
                })?;
        if file.reference.kind == ReferenceKind::WaveformObject {
            read_object(
                file,
                &bytes,
                (session_start, session_end),
                &descriptor,
                &metadata.snapshots,
                &mut read,
                cancelled,
            )?;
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
    span: (eew_domain::UtcTimestamp, eew_domain::UtcTimestamp),
    descriptor: &crate::historical::HistoricalSession,
    snapshots: &[eew_ingest::AdmittedStationXmlSnapshot],
    read: &mut ArchiveRead,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), BackendError> {
    let (session_start, session_end) = span;
    let references: Vec<&eew_ingest::AdmittedStationXmlSnapshot> = snapshots.iter().collect();
    let origin =
        crate::detection::origin_for(descriptor, &file.reference.path.display().to_string());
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
        crate::preparation::checkpoint(cancelled)?;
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

                // The same record, as scientific input. Normalization can fail
                // where the viewport read cannot -- a channel no admitted epoch
                // covers still has counts to draw -- so a refusal here is
                // counted and does not cost the run.
                if references.is_empty() {
                    // No metadata, so nothing can be normalized. Counted once
                    // per record so the reason is visible in the summary.
                    read.records_not_normalized = read.records_not_normalized.saturating_add(1);
                } else if read.normalized.len() >= crate::detection::MAX_DETECTION_RECORDS {
                    read.records_beyond_detection_limit =
                        read.records_beyond_detection_limit.saturating_add(1);
                } else {
                    match eew_core::normalize_verified_archive_record(
                        &origin,
                        record_bytes,
                        u64::try_from(taken).unwrap_or(u64::MAX),
                        MiniSeedLimits::default(),
                        &references,
                    ) {
                        Ok(record) => read.normalized.push(std::sync::Arc::new(record)),
                        Err(_) => {
                            read.records_not_normalized =
                                read.records_not_normalized.saturating_add(1);
                        }
                    }
                }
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
    use super::{ArchiveRead, counts_of, read_session_cancellable};
    use crate::{
        BackendError,
        historical::{
            FileReference, HISTORICAL_SESSION_SCHEMA_V3, HistoricalSession, ReferenceKind,
            verify_file_path,
        },
    };
    use eew_ingest::MiniSeedSamples;
    use sha2::{Digest, Sha256};
    use std::{cell::Cell, error::Error, fs};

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

    #[test]
    fn cancellation_during_the_last_external_phase_file_refuses_the_archive()
    -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let written = crate::demo_session::write(directory.path())?;
        let before_phases = Cell::new(0);
        let mut verified = verify_file_path(&written.descriptor)?;
        let baseline = read_session_cancellable(&mut verified, &|| {
            before_phases.set(before_phases.get() + 1);
            false
        })?;
        let mut descriptor: HistoricalSession =
            serde_json::from_slice(&fs::read(&written.descriptor)?)?;
        descriptor.schema_version = HISTORICAL_SESSION_SCHEMA_V3.to_owned();
        let phases = b"700001 eq l 2017/01/10,00:00:00.003 34.0 -118.0 10.0 1.2 l 1.0\n\
            XF DEMO HHZ 00 34.0 -118.0 100.0 P c. i 0.8 3.0 0.072\n\
            XF DEMO HHZ 00 34.0 -118.0 100.0 S c. i 0.8 3.0 0.122\n";
        let phase_name = "last-authored.phase";
        fs::write(directory.path().join(phase_name), phases)?;
        descriptor.files.push(FileReference {
            metadata_source_url: None,
            kind: ReferenceKind::ExternalStpPhases,
            path: phase_name.into(),
            sha256: format!("{:x}", Sha256::digest(phases)),
            canonical_source: None,
        });
        fs::write(&written.descriptor, serde_json::to_vec(&descriptor)?)?;

        let mut verified = verify_file_path(&written.descriptor)?;
        let checks = Cell::new(0);
        // Allow the last file's entry checkpoint and the first observation.
        let stop_at = before_phases.get() + 3;
        let archive = read_session_cancellable(&mut verified, &|| {
            checks.set(checks.get() + 1);
            checks.get() >= stop_at
        });
        assert!(
            matches!(archive, Err(BackendError::PreparationCancelled)),
            "external phase join returned after {} checkpoints, cancellation armed for {stop_at}",
            checks.get()
        );
        assert_eq!(checks.get(), stop_at);
        assert_eq!(
            verified
                .files_mut()
                .last_mut()
                .ok_or("missing phase file")?
                .take_verified_bytes()
                .as_deref(),
            Some(phases.as_slice())
        );

        let retried = super::read_session(&mut verify_file_path(&written.descriptor)?)?;
        assert_eq!(retried.records_read(), baseline.records_read());
        assert_eq!(retried.external_phases().len(), 2);
        assert_eq!(retried.external_phases()[0].observation.detailed_phase, "P");
        assert_eq!(retried.external_phases()[1].observation.detailed_phase, "S");
        Ok(())
    }
}
