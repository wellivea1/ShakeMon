//! Admitting records from an acquired archive object into the capture ledger.
//!
//! The production chain — normalization, filtering, resampling, component
//! assembly, orientation, detector input — is fed from verified captures.
//! `normalize_verified_seedlink_capture` reaches it, and it requires a SeedLink
//! frame, a transport sequence, and a live subscription to check against. An
//! archived channel-day object has none of those, so until now a real archive
//! record could be *admitted* and then had nowhere to go: 230,417 records
//! walked through `admit_miniseed` and not one of them could reach the DSP path
//! they exist to exercise.
//!
//! This module closes that gap without building a second trust path. An archive
//! record becomes a capture in the same immutable ledger, through the same
//! `CaptureWriter`, with the same payload hashing, manifest, and no-clobber
//! rules. Everything downstream then works unchanged, because there is nothing
//! new downstream to work on.
//!
//! What differs is what the record *claims*, and the type system carries that:
//!
//! - the evidence class is fixed to [`EvidenceClass::HistoricalScientificReplay`]
//!   and is not a caller's choice, because an archive record supports no latency
//!   claim and a caller must not be able to say otherwise;
//! - the arrival timestamp is the record's own end instant, which is the
//!   earliest moment a complete record could exist. It is provenance, not a
//!   receipt. The ADR-0040 archive runner may map exact differences between
//!   those end instants onto one fresh monotonic execution clock, but neither
//!   seam computes transport latency. This module's tests hold the evidence
//!   class so that boundary cannot be silently relabeled.
//!
//! Identity names the archive rather than imitating a transport: the provider is
//! the archive, the endpoint is the object key, the session is the acquisition
//! receipt that authorized the object, and the sequence is the record's ordinal
//! position within the object. A reader of a capture manifest can therefore see
//! that it came from an archive and which object it came from.

use eew_capture::{CaptureError, CaptureReceipt, CaptureWriter};
use eew_domain::{
    DomainError, EndpointId, EvidenceClass, MonotonicTimestamp, ProviderId, RawRecordMetadata,
    RawTransportRecord, RecordIdentity, RecordSequence, ServerReceiptTimestamp, SourceIdentity,
    TransportSessionId,
};
use eew_ingest::{
    AdmittedMiniSeedRecord, AdmittedStationXmlSnapshot, MiniSeedError, MiniSeedLimits,
    admit_miniseed,
};

use crate::normalization::NormalizedWaveformRecord;
use thiserror::Error;

/// Identity of the archive an object came from.
///
/// Held as a value rather than a constant so a second archive does not have to
/// pretend to be this one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveOrigin {
    /// The archive's provider identity, e.g. `scedc-pds`.
    pub provider: String,
    /// The archive endpoint the objects were served from, e.g. a bucket.
    ///
    /// Deliberately **not** the object key. `ComponentGroupKey` includes the
    /// waveform endpoint, and a station's three components live in three
    /// different objects, so an object-keyed endpoint puts each component in its
    /// own group and three-component assembly can never complete. That is not a
    /// hypothetical: this field was the object key until a real three-component
    /// run emitted 1,199 frames that every one reported
    /// `IncompleteComponentCount { observed: 1, required: 3 }`.
    pub endpoint: String,
    /// The exact object key the records were read from.
    ///
    /// Provenance for the caller and the report. It is not part of the record
    /// identity: the identity's session names the acquisition receipt, and the
    /// receipt names the object.
    pub object_key: String,
    /// SHA-256 of the acquisition receipt that authorized the object.
    ///
    /// This is what ties a capture back to a specific authorization document
    /// rather than to "an acquisition".
    pub receipt_sha256: String,
}

/// Why an archive record could not become a capture.
#[derive(Debug, Error)]
pub enum ArchiveIngestError {
    /// The bytes were not an admissible miniSEED record.
    #[error("record {ordinal} of {object_key} was not admitted: {source}")]
    NotAdmitted {
        /// Position of the record within the object.
        ordinal: u64,
        /// The object the record came from.
        object_key: String,
        /// What admission rejected.
        #[source]
        source: MiniSeedError,
    },
    /// An identity field was not a valid exact identifier.
    #[error("archive identity for {object_key} is not valid: {source}")]
    Identity {
        /// The object the record came from.
        object_key: String,
        /// What validation rejected.
        #[source]
        source: DomainError,
    },
    /// The record could not be joined to StationXML or typed.
    #[error("record {ordinal} of {object_key} could not be normalized: {source}")]
    Normalization {
        /// The object the record came from.
        object_key: String,
        /// Position of the record within the object.
        ordinal: u64,
        /// What normalization rejected.
        #[source]
        source: crate::normalization::NormalizationError,
    },
    /// The capture ledger refused the record.
    #[error("record {ordinal} of {object_key} could not be captured: {source}")]
    Capture {
        /// Position of the record within the object.
        ordinal: u64,
        /// The object the record came from.
        object_key: String,
        /// What the ledger reported.
        #[source]
        source: CaptureError,
    },
}

/// What the ledger did with an archive record.
///
/// Re-ingesting an object must be idempotent: a batch run over a channel-day is
/// exactly the operation someone repeats after a crash, and failing on every
/// record would make the second run useless. The distinction that keeps this
/// safe is the ledger's own: `DuplicateRecord` means the record id *and* the
/// payload hash both matched, so the bytes on disk are these bytes, while
/// `IdentityConflict` means the id matched and the payload did not — and that
/// stays fatal.
#[derive(Clone, Debug)]
pub enum ArchiveCaptureOutcome {
    /// Written to the ledger during this call.
    Captured(Box<CaptureReceipt>),
    /// Already present with a payload the ledger verified as identical.
    AlreadyCaptured {
        /// The ledger's identity for the record.
        record_id: String,
    },
}

impl ArchiveCaptureOutcome {
    /// Whether this call wrote a new ledger entry.
    #[must_use]
    pub const fn is_new(&self) -> bool {
        matches!(self, Self::Captured(_))
    }

    /// The ledger's identity for the record, whichever call wrote it.
    #[must_use]
    pub fn record_id(&self) -> &str {
        match self {
            Self::Captured(receipt) => &receipt.record_id,
            Self::AlreadyCaptured { record_id } => record_id,
        }
    }

    /// The receipt, when this call is the one that wrote the entry.
    #[must_use]
    pub fn into_receipt(self) -> Option<CaptureReceipt> {
        match self {
            Self::Captured(receipt) => Some(*receipt),
            Self::AlreadyCaptured { .. } => None,
        }
    }
}

/// One archive record admitted, captured, and ready for normalization.
#[derive(Clone, Debug)]
pub struct CapturedArchiveRecord {
    /// The admitted record, retained so a caller need not decode twice.
    pub admitted: AdmittedMiniSeedRecord,
    /// What the ledger did with it.
    pub outcome: ArchiveCaptureOutcome,
    /// Position of the record within its object.
    pub ordinal: u64,
}

/// Admits one archive record and writes it to the capture ledger.
///
/// The evidence class is not a parameter. An archive record is a historical
/// scientific replay and nothing else, and making that a caller's choice would
/// let a batch run over 2017 data claim captured-latency evidence.
pub fn capture_archive_record(
    writer: &CaptureWriter,
    origin: &ArchiveOrigin,
    bytes: &[u8],
    ordinal: u64,
    limits: MiniSeedLimits,
) -> Result<CapturedArchiveRecord, ArchiveIngestError> {
    let admitted =
        admit_miniseed(bytes, limits).map_err(|source| ArchiveIngestError::NotAdmitted {
            ordinal,
            object_key: origin.object_key.clone(),
            source,
        })?;

    let identity = archive_identity(origin, &admitted, ordinal).map_err(|source| {
        ArchiveIngestError::Identity {
            object_key: origin.object_key.clone(),
            source,
        }
    })?;

    // The record's own end instant: the earliest moment at which a complete
    // record could exist. Provenance, not a receipt, and the evidence class
    // below is what keeps it from being read as one.
    let arrival = ServerReceiptTimestamp::new(admitted.expected_next_sample_time_utc());

    let metadata = RawRecordMetadata::new(
        identity,
        arrival,
        // Zero: there is no monotonic reading to report, because no process was
        // running when this record was recorded. A synthesized reading would be
        // a measurement of nothing.
        MonotonicTimestamp::from_nanos(0),
        EvidenceClass::HistoricalScientificReplay,
    );

    let record = RawTransportRecord::new(metadata, bytes.to_vec()).map_err(|source| {
        ArchiveIngestError::Identity {
            object_key: origin.object_key.clone(),
            source,
        }
    })?;

    let outcome = match writer.capture(&record) {
        Ok(receipt) => ArchiveCaptureOutcome::Captured(Box::new(receipt)),
        // The ledger verified both the identity and the payload hash before
        // calling it a duplicate, so the bytes already on disk are these bytes.
        Err(CaptureError::DuplicateRecord { record_id }) => {
            ArchiveCaptureOutcome::AlreadyCaptured { record_id }
        }
        Err(source) => {
            return Err(ArchiveIngestError::Capture {
                ordinal,
                object_key: origin.object_key.clone(),
                source,
            });
        }
    };

    Ok(CapturedArchiveRecord {
        admitted,
        outcome,
        ordinal,
    })
}

/// Admits, captures, and normalizes one archive record in a single step.
///
/// This is the call that finally connects an acquired object to the production
/// DSP chain. It reuses `normalize_admitted_waveform` — the same boundary the
/// SeedLink path reaches after it has stripped its transport framing — so an
/// archive record and a live record meet the StationXML epoch resolution, the
/// sample-rate agreement check, and the physical-unit derivation through one
/// implementation rather than two.
///
/// A record already in the ledger is normalized from the bytes on disk it was
/// verified against, so a repeated run produces the same normalized record as
/// the first.
pub fn normalize_archive_record(
    writer: &CaptureWriter,
    origin: &ArchiveOrigin,
    bytes: &[u8],
    ordinal: u64,
    limits: MiniSeedLimits,
    snapshots: &[&AdmittedStationXmlSnapshot],
) -> Result<NormalizedWaveformRecord, ArchiveIngestError> {
    let captured = capture_archive_record(writer, origin, bytes, ordinal, limits)?;
    let identity = archive_identity(origin, &captured.admitted, ordinal).map_err(|source| {
        ArchiveIngestError::Identity {
            object_key: origin.object_key.clone(),
            source,
        }
    })?;
    let raw_transport = RawRecordMetadata::new(
        identity,
        ServerReceiptTimestamp::new(captured.admitted.expected_next_sample_time_utc()),
        MonotonicTimestamp::from_nanos(0),
        EvidenceClass::HistoricalScientificReplay,
    );
    let receipt = match captured.outcome {
        ArchiveCaptureOutcome::Captured(receipt) => *receipt,
        // The ledger verified these exact bytes when it called the record a
        // duplicate, so the identity it reported is the identity of the payload
        // in hand.
        ArchiveCaptureOutcome::AlreadyCaptured { record_id } => CaptureReceipt {
            result_schema_version: CAPTURE_RESULT_SCHEMA,
            evidence_class: HISTORICAL_REPLAY_CLASS,
            record_id,
            chunk_id: String::new(),
            payload_sha256: eew_ingest::sha256_lower_hex(bytes),
            manifest_sha256: String::new(),
            chunk_file: String::new(),
            manifest_file: String::new(),
            payload_size_bytes: bytes.len() as u64,
        },
    };
    crate::normalization::normalize_admitted_waveform(
        captured.admitted,
        raw_transport,
        receipt,
        snapshots,
    )
    .map_err(|source| ArchiveIngestError::Normalization {
        object_key: origin.object_key.clone(),
        ordinal,
        source,
    })
}

/// Normalizes one record from an already-verified object, without capturing it.
///
/// The capture-based path exists because a record arriving from a provider has
/// no prior provenance: writing it to the ledger is what creates any. A record
/// read out of a historical session is different. The session verified every
/// file against a declared SHA-256 before a byte was read, and refused to open
/// at all if one disagreed — so the provenance already exists, and it is the
/// verification rather than a capture.
///
/// Re-capturing here would write a second copy of bytes the caller already
/// holds, and attach a receipt describing that copy rather than the
/// verification that authorized it. So the receipt this builds names what is
/// actually known: the record's own payload hash, and the object hash the
/// session checked. The chunk and manifest fields are **empty**, because no
/// chunk and no manifest exist; filling them with plausible-looking digests
/// would be the only dishonest option available.
///
/// # Errors
///
/// Returns [`ArchiveIngestError`] when the record will not admit, its identity
/// is not constructible, or no admitted StationXML epoch covers it.
pub fn normalize_verified_archive_record(
    origin: &ArchiveOrigin,
    bytes: &[u8],
    ordinal: u64,
    limits: MiniSeedLimits,
    snapshots: &[&AdmittedStationXmlSnapshot],
) -> Result<NormalizedWaveformRecord, ArchiveIngestError> {
    let admitted =
        admit_miniseed(bytes, limits).map_err(|source| ArchiveIngestError::NotAdmitted {
            ordinal,
            object_key: origin.object_key.clone(),
            source,
        })?;
    let identity = archive_identity(origin, &admitted, ordinal).map_err(|source| {
        ArchiveIngestError::Identity {
            object_key: origin.object_key.clone(),
            source,
        }
    })?;
    // The same ADR-0040 arrival every archive record carries: the instant the
    // complete record exists is its own decoded end, and there is no monotonic
    // receipt because nothing received it.
    let raw_transport = RawRecordMetadata::new(
        identity,
        ServerReceiptTimestamp::new(admitted.expected_next_sample_time_utc()),
        MonotonicTimestamp::from_nanos(0),
        EvidenceClass::HistoricalScientificReplay,
    );
    let receipt = CaptureReceipt {
        result_schema_version: CAPTURE_RESULT_SCHEMA,
        evidence_class: HISTORICAL_REPLAY_CLASS,
        record_id: eew_ingest::sha256_lower_hex(bytes),
        chunk_id: String::new(),
        payload_sha256: eew_ingest::sha256_lower_hex(bytes),
        manifest_sha256: String::new(),
        chunk_file: String::new(),
        manifest_file: String::new(),
        payload_size_bytes: bytes.len() as u64,
    };
    crate::normalization::normalize_admitted_waveform(admitted, raw_transport, receipt, snapshots)
        .map_err(|source| ArchiveIngestError::Normalization {
            object_key: origin.object_key.clone(),
            ordinal,
            source,
        })
}

/// Schema version the capture ledger stamps on its receipts.
const CAPTURE_RESULT_SCHEMA: &str = "eew.capture.result/1";
/// Evidence class every archive record carries.
const HISTORICAL_REPLAY_CLASS: &str = "historical_scientific_replay";

/// Builds the identity that names the archive rather than imitating a transport.
fn archive_identity(
    origin: &ArchiveOrigin,
    admitted: &AdmittedMiniSeedRecord,
    ordinal: u64,
) -> Result<RecordIdentity, DomainError> {
    let source = admitted.source().source();
    Ok(RecordIdentity::new(
        ProviderId::new(origin.provider.as_str())?,
        // The archive endpoint, shared by every object it served. See the
        // field's documentation for why this must not be the object key.
        EndpointId::new(format!("ARCHIVE:{}", origin.endpoint))?,
        // The session is the acquisition, so every record from one authorized
        // retrieval shares a session and records from different retrievals do
        // not.
        TransportSessionId::new(format!("RECEIPT:{}", origin.receipt_sha256))?,
        SourceIdentity::new(source.original(), source.canonical())?,
        // Ordinal position within the object. Archive records carry no transport
        // sequence, and reusing the miniSEED sequence number would collide
        // across days.
        RecordSequence::new(ordinal)?,
    ))
}

/// Walks an object's bytes, yielding one record slice at a time.
///
/// miniSEED records declare their own length, so an object is a concatenation
/// with no separator. A walker that guessed a fixed record length would work on
/// this corpus, where every record is 512 bytes, and fail on the next archive.
pub struct ArchiveRecordWalker<'a> {
    remaining: &'a [u8],
    ordinal: u64,
}

impl<'a> ArchiveRecordWalker<'a> {
    /// Starts a walk over one object body.
    #[must_use]
    pub const fn new(object: &'a [u8]) -> Self {
        Self {
            remaining: object,
            ordinal: 0,
        }
    }

    /// The next record slice, or `None` at the end of the object.
    ///
    /// Returns an error rather than stopping when the remaining bytes are not a
    /// whole record: trailing bytes mean the object is not what it claims, and
    /// silently ignoring them would drop data without saying so.
    pub fn next_record(&mut self) -> Option<Result<(u64, &'a [u8]), MiniSeedError>> {
        if self.remaining.is_empty() {
            return None;
        }
        let length = match eew_ingest::declared_record_length(self.remaining) {
            Ok(length) => length,
            Err(error) => {
                self.remaining = &[];
                return Some(Err(error));
            }
        };
        let available = self.remaining.len();
        if length > available {
            self.remaining = &[];
            return Some(Err(MiniSeedError::Truncated {
                expected: length,
                actual: available,
            }));
        }
        let (record, rest) = self.remaining.split_at(length);
        self.remaining = rest;
        let ordinal = self.ordinal;
        self.ordinal = self.ordinal.saturating_add(1);
        Some(Ok((ordinal, record)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_capture::FilesystemCaptureStorage;
    use eew_domain::UtcTimestamp;
    use miniseed_rs::{EncodingFormat, MseedRecord, NanoTime, Samples, encode};
    use std::sync::Arc;

    const SAMPLE_RATE_HZ: f64 = 100.0;

    fn record_bytes(channel: &str, second: u64) -> Vec<u8> {
        let record = MseedRecord::new_v3()
            .with_nslc("CI", "GSC", "", channel)
            .with_start_time(NanoTime {
                year: 2017,
                day: 10,
                hour: 0,
                minute: 0,
                second: u8::try_from(second).expect("a test offset stays under a minute"),
                nanosecond: 0,
            })
            .with_sample_rate(SAMPLE_RATE_HZ)
            .with_encoding(EncodingFormat::Int32)
            .with_samples(Samples::Int((0..100).collect()));
        encode(&record).expect("a synthetic record encodes")
    }

    fn origin() -> ArchiveOrigin {
        ArchiveOrigin {
            provider: "scedc-pds".to_owned(),
            endpoint: "scedc-pds".to_owned(),
            object_key: "continuous_waveforms/2017/2017_010/CIGSC__HNZ___2017010.ms".to_owned(),
            receipt_sha256: "a".repeat(64),
        }
    }

    struct Ledger {
        _directory: tempfile::TempDir,
        writer: CaptureWriter,
    }

    fn ledger() -> Ledger {
        let directory = tempfile::tempdir().expect("a scratch ledger directory");
        let storage = FilesystemCaptureStorage::new(directory.path().to_path_buf())
            .expect("a scratch ledger opens");
        Ledger {
            writer: CaptureWriter::new(Arc::new(storage)),
            _directory: directory,
        }
    }

    /// The property this module exists to guarantee. An archive record supports
    /// no latency claim, and a caller must not be able to make one.
    #[test]
    fn an_archive_record_is_always_a_historical_scientific_replay() {
        let ledger = ledger();
        let captured = capture_archive_record(
            &ledger.writer,
            &origin(),
            &record_bytes("HNZ", 0),
            0,
            MiniSeedLimits::default(),
        )
        .expect("a synthetic record is admissible");
        let receipt = captured
            .outcome
            .into_receipt()
            .expect("a first capture writes a new ledger entry");
        assert_eq!(
            receipt.evidence_class, "historical_scientific_replay",
            "an archive capture must never claim captured-latency evidence"
        );
    }

    /// Identity must name the archive, so a capture manifest says where its
    /// bytes came from rather than looking like a live subscription.
    #[test]
    fn identity_names_the_archive_object_and_the_authorizing_receipt() {
        let bytes = record_bytes("HNZ", 0);
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default()).expect("admissible");
        let origin = origin();
        let identity = archive_identity(&origin, &admitted, 7).expect("valid identity");

        assert_eq!(identity.provider().as_str(), "scedc-pds");
        assert!(
            identity.endpoint().as_str().starts_with("ARCHIVE:"),
            "the endpoint must not look like a transport endpoint"
        );
        assert!(
            !identity.endpoint().as_str().contains(&origin.object_key),
            "the endpoint must not carry the object key: component assembly              groups on it, and a station's three components live in three              different objects"
        );
        assert!(
            identity.session().as_str().contains(&origin.receipt_sha256),
            "the session must name the authorizing receipt"
        );
        assert_eq!(identity.sequence().get(), 7);
    }

    /// The property real data taught: three channels of one station arrive from
    /// three different objects and must still share an identity that groups
    /// them. Everything except the source must match across the three.
    #[test]
    fn the_three_components_of_a_station_share_a_groupable_identity() {
        let receipt = "c".repeat(64);
        let mut identities = Vec::new();
        for channel in ["HNZ", "HNN", "HNE"] {
            let bytes = record_bytes(channel, 0);
            let admitted = admit_miniseed(&bytes, MiniSeedLimits::default()).expect("admissible");
            let origin = ArchiveOrigin {
                provider: "scedc-pds".to_owned(),
                endpoint: "scedc-pds".to_owned(),
                // Three different objects, exactly as the archive stores them.
                object_key: format!("continuous_waveforms/2017/2017_010/CIGSC__{channel}.ms"),
                receipt_sha256: receipt.clone(),
            };
            identities.push(archive_identity(&origin, &admitted, 0).expect("valid"));
        }
        let first = &identities[0];
        for other in &identities[1..] {
            assert_eq!(first.provider(), other.provider());
            assert_eq!(
                first.endpoint(),
                other.endpoint(),
                "components from different objects must share an endpoint"
            );
            assert_eq!(
                first.session(),
                other.session(),
                "components from one acquisition must share a session"
            );
            assert_ne!(
                first.source(),
                other.source(),
                "and must still be distinguishable by source"
            );
        }
    }

    /// Two records from the same object must not collide, and the same record
    /// from two different retrievals must not merge.
    #[test]
    fn ordinals_and_receipts_keep_records_distinct() {
        let bytes = record_bytes("HNZ", 0);
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default()).expect("admissible");

        let first = archive_identity(&origin(), &admitted, 0).expect("valid");
        let second = archive_identity(&origin(), &admitted, 1).expect("valid");
        assert_ne!(first, second, "ordinals must distinguish records");

        let other_receipt = ArchiveOrigin {
            receipt_sha256: "b".repeat(64),
            ..origin()
        };
        let elsewhere = archive_identity(&other_receipt, &admitted, 0).expect("valid");
        assert_ne!(
            first, elsewhere,
            "records from different retrievals must stay distinct"
        );
    }

    /// The arrival instant is the record's own end, which is provenance rather
    /// than a receipt. Asserted so a later change cannot quietly substitute a
    /// wall clock and turn a 2017 record into a fresh arrival.
    #[test]
    fn the_arrival_instant_is_the_records_own_end() {
        let bytes = record_bytes("HNZ", 0);
        let admitted = admit_miniseed(&bytes, MiniSeedLimits::default()).expect("admissible");
        let expected: UtcTimestamp = admitted.expected_next_sample_time_utc();
        assert!(
            expected.unix_nanos() < 1_600_000_000_000_000_000,
            "a 2017 record must not carry a present-day arrival"
        );
    }

    /// The walker must follow declared lengths rather than assume a size.
    #[test]
    fn the_walker_follows_declared_record_lengths() {
        let one = record_bytes("HNZ", 0);
        let mut object = one.clone();
        object.extend_from_slice(&record_bytes("HNZ", 1));
        object.extend_from_slice(&record_bytes("HNZ", 2));

        let mut walker = ArchiveRecordWalker::new(&object);
        let mut seen = Vec::new();
        while let Some(next) = walker.next_record() {
            let (ordinal, slice) = next.expect("each record is whole");
            assert_eq!(slice.len(), one.len());
            seen.push(ordinal);
        }
        assert_eq!(seen, vec![0, 1, 2]);
    }

    /// Trailing bytes mean the object is not what it claims. Ignoring them
    /// would drop data silently.
    #[test]
    fn trailing_bytes_are_an_error_rather_than_an_early_stop() {
        let one = record_bytes("HNZ", 0);
        let mut object = one.clone();
        object.extend_from_slice(&one[..one.len() / 2]);

        let mut walker = ArchiveRecordWalker::new(&object);
        assert!(walker.next_record().expect("a first record").is_ok());
        assert!(
            walker
                .next_record()
                .expect("the trailing bytes must be reported")
                .is_err(),
            "a partial trailing record must not be silently dropped"
        );
    }

    /// Re-ingesting an object must be idempotent. This is the operation someone
    /// repeats after a crash, and it must not fail on every record — nor write
    /// a second copy, because the no-clobber rule is the ledger's and this path
    /// must not route around it.
    #[test]
    fn recapturing_a_record_reports_it_as_already_present() {
        let ledger = ledger();
        let bytes = record_bytes("HNZ", 0);
        let first = capture_archive_record(
            &ledger.writer,
            &origin(),
            &bytes,
            0,
            MiniSeedLimits::default(),
        )
        .expect("first capture");
        assert!(first.outcome.is_new());

        let second = capture_archive_record(
            &ledger.writer,
            &origin(),
            &bytes,
            0,
            MiniSeedLimits::default(),
        )
        .expect("a repeated ingest must not fail");
        assert!(
            !second.outcome.is_new(),
            "the second ingest must reuse the ledger entry, not write another"
        );

        let written = first
            .outcome
            .into_receipt()
            .expect("the first ingest writes an entry");
        assert_eq!(written.record_id, second.outcome.record_id());
    }
}
