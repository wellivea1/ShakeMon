//! The historical session: what a user opens, and what is checked before it opens.
//!
//! A session descriptor names files the caller supplies and states what they
//! should be. Nothing here embeds waveform bytes or station metadata, and the
//! descriptor is the only thing that travels: private data stays where the user
//! put it, and the repository never learns its contents.
//!
//! Everything referenced is verified before a single sample is read. A file
//! that is missing, has changed, or is not what the descriptor said is refused
//! with a typed reason rather than opened and discovered halfway through. That
//! ordering matters: a replay that fails partway has already shown a user
//! something, and they have no way to know which part was real.

use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use eew_domain::UtcTimestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The descriptor's schema version.
pub const HISTORICAL_SESSION_SCHEMA: &str = "eew.historical-session/1";

/// The largest file this will hash and open.
///
/// A bound on work the caller can ask for. A day of 100 Hz data for one channel
/// is a few megabytes; this allows two orders of magnitude more.
pub const MAX_REFERENCED_FILE_BYTES: u64 = 1_073_741_824;
/// Maximum descriptor size before JSON parsing.
pub const MAX_SESSION_DESCRIPTOR_BYTES: u64 = 1_048_576;
/// Maximum references retained by one session.
pub const MAX_REFERENCED_FILES: usize = 256;
/// Maximum verified bytes retained between verification and admission.
pub const MAX_TOTAL_REFERENCED_BYTES: u64 = 536_870_912;
/// Maximum channels named by one descriptor.
pub const MAX_SESSION_CHANNELS: usize = 1_024;

/// What a referenced file is.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    /// A miniSEED object as the provider published it.
    WaveformObject,
    /// A StationXML document.
    StationMetadata,
    /// A capture receipt or ledger from this project's own acquisition.
    CaptureReceipt,
}

/// One file the session depends on.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileReference {
    pub kind: ReferenceKind,
    /// Where the file is, on the machine opening the session.
    pub path: PathBuf,
    /// What its contents must hash to.
    ///
    /// Required, not optional. A session that named a file without saying what
    /// it should be would replay whatever happened to be at that path, and a
    /// replay whose inputs can change silently is not a replay.
    pub sha256: String,
    /// The channel this file carries, when it carries exactly one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_source: Option<String>,
}

/// A user-supplied historical session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalSession {
    pub schema_version: String,
    /// Stable identity for this session.
    pub session_id: String,
    /// What kind of evidence a replay of it produces.
    ///
    /// Stated by the descriptor and carried onto every product, so a report can
    /// never be stronger than the material it came from.
    pub evidence_class: String,
    /// Who published the material, and from where.
    pub provider: String,
    pub endpoint: String,
    /// The span the session covers.
    pub start_unix_nanos: i64,
    pub end_exclusive_unix_nanos: i64,
    /// The channels the session offers, by canonical source.
    pub channels: Vec<String>,
    pub files: Vec<FileReference>,
    /// An external reviewed event this session is centred on, when there is one.
    ///
    /// A reference, never a detection. What it is called and where it came from
    /// travel together so a console can say whose answer it is showing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_reference: Option<ExternalReference>,
    /// Where the session's station metadata was retrieved from.
    ///
    /// Optional, and its absence has a consequence rather than a default: the
    /// StationXML cannot be admitted without provenance, so a session that does
    /// not declare this produces viewports but no detections, and the detection
    /// summary says why.
    ///
    /// It is not synthesized from the file path. A path is where a copy of a
    /// document sits on one machine, not where the document came from, and a
    /// provenance record that confused the two would make every session look
    /// like its own source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata_source_url: Option<String>,
}

/// A reviewed catalogue entry supplied by the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalReference {
    /// The authority that reviewed it.
    pub authority: String,
    /// That authority's identifier for the event.
    pub event_id: String,
    pub origin_unix_nanos: i64,
    pub latitude_degrees: f64,
    pub longitude_degrees: f64,
    pub depth_km: f64,
    /// Magnitude and its scale, when the authority published one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnitude: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnitude_scale: Option<String>,
}

/// Why a session was refused.
///
/// Every variant names the thing that was wrong and, where it applies, what was
/// expected against what was found. A refusal a user cannot act on is a refusal
/// that will be worked around.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SessionError {
    #[error("session schema {observed} is not supported")]
    UnsupportedSchema { observed: String },
    #[error("the session names no channels")]
    NoChannels,
    #[error("the session names no files")]
    NoFiles,
    #[error("the session names {observed} files, over the {maximum} file limit")]
    TooManyFiles { observed: usize, maximum: usize },
    #[error("the session names {observed} channels, over the {maximum} channel limit")]
    TooManyChannels { observed: usize, maximum: usize },
    #[error("evidence class {observed} is not supported by this archive descriptor")]
    UnsupportedEvidenceClass { observed: String },
    #[error("the session span ends at or before it starts")]
    EmptySpan,
    #[error("the session span is outside the supported instant range")]
    SpanOutOfRange,
    #[error("{path} is missing")]
    MissingFile { path: PathBuf },
    #[error("{path} is {observed} bytes, over the {maximum} byte limit")]
    FileTooLarge {
        path: PathBuf,
        observed: u64,
        maximum: u64,
    },
    #[error("verified references total {observed} bytes, over the {maximum} byte limit")]
    TotalFilesTooLarge { observed: u64, maximum: u64 },
    #[error("the session repeats referenced path {path}")]
    DuplicateFile { path: PathBuf },
    #[error("the session repeats channel {canonical_source}")]
    DuplicateChannel { canonical_source: String },
    #[error("{path} has an invalid SHA-256 digest: {reason}")]
    InvalidDigest { path: PathBuf, reason: &'static str },
    #[error("waveform reference {path} must name exactly one canonical source")]
    WaveformWithoutSource { path: PathBuf },
    #[error("non-waveform reference {path} must not claim a canonical source")]
    UnexpectedFileSource { path: PathBuf },
    #[error("{path} could not be read: {reason}")]
    UnreadableFile { path: PathBuf, reason: String },
    #[error("{path} hashes to {observed}, not the {expected} the session names")]
    ContentChanged {
        path: PathBuf,
        expected: String,
        observed: String,
    },
    #[error("the session names {kind:?} for {canonical_source} but no file carries it")]
    ChannelWithoutFile {
        kind: ReferenceKind,
        canonical_source: String,
    },
    #[error("the session names no station metadata")]
    NoMetadata,
    #[error("the session descriptor {path} is {observed} bytes, over the {maximum} byte limit")]
    DescriptorTooLarge {
        path: PathBuf,
        observed: u64,
        maximum: u64,
    },
}

/// A session whose every reference has been checked.
///
/// Only obtainable from [`verify`], so a value of this type is a session that
/// was verified rather than one that claims to have been.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedSession {
    descriptor: HistoricalSession,
    /// The verified files, with the bytes their digests were taken over.
    verified: Vec<VerifiedFile>,
}

/// One file that was read and matched its digest.
#[derive(Clone, Debug, PartialEq)]
pub struct VerifiedFile {
    pub reference: FileReference,
    pub size_bytes: u64,
    verified_bytes: Option<Vec<u8>>,
}

impl VerifiedSession {
    #[must_use]
    pub const fn descriptor(&self) -> &HistoricalSession {
        &self.descriptor
    }

    #[must_use]
    pub fn files(&self) -> &[VerifiedFile] {
        &self.verified
    }

    pub(crate) fn files_mut(&mut self) -> &mut [VerifiedFile] {
        &mut self.verified
    }

    /// The session span as validated timestamps.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::SpanOutOfRange`] when the span is not a pair of
    /// supported instants.
    pub fn span(&self) -> Result<(UtcTimestamp, UtcTimestamp), SessionError> {
        let start = UtcTimestamp::from_unix_nanos(self.descriptor.start_unix_nanos)
            .map_err(|_| SessionError::SpanOutOfRange)?;
        let end = UtcTimestamp::from_unix_nanos(self.descriptor.end_exclusive_unix_nanos)
            .map_err(|_| SessionError::SpanOutOfRange)?;
        Ok((start, end))
    }

    /// The waveform files carrying one channel.
    #[must_use]
    pub fn waveform_files_for(&self, canonical_source: &str) -> Vec<&VerifiedFile> {
        self.verified
            .iter()
            .filter(|file| {
                file.reference.kind == ReferenceKind::WaveformObject
                    && file.reference.canonical_source.as_deref() == Some(canonical_source)
            })
            .collect()
    }
}

impl VerifiedFile {
    pub(crate) fn take_verified_bytes(&mut self) -> Option<Vec<u8>> {
        self.verified_bytes.take()
    }
}

/// Reads and verifies a session descriptor.
///
/// # Errors
///
/// Returns [`SessionError`] naming the first thing that was wrong. Checks run
/// in order of cost: the descriptor's own consistency before any file is
/// touched, existence and size before anything is read, and digests last.
pub fn verify(descriptor: HistoricalSession) -> Result<VerifiedSession, SessionError> {
    if descriptor.schema_version != HISTORICAL_SESSION_SCHEMA {
        return Err(SessionError::UnsupportedSchema {
            observed: descriptor.schema_version.clone(),
        });
    }
    if descriptor.channels.is_empty() {
        return Err(SessionError::NoChannels);
    }
    if descriptor.files.is_empty() {
        return Err(SessionError::NoFiles);
    }
    if descriptor.files.len() > MAX_REFERENCED_FILES {
        return Err(SessionError::TooManyFiles {
            observed: descriptor.files.len(),
            maximum: MAX_REFERENCED_FILES,
        });
    }
    if descriptor.channels.len() > MAX_SESSION_CHANNELS {
        return Err(SessionError::TooManyChannels {
            observed: descriptor.channels.len(),
            maximum: MAX_SESSION_CHANNELS,
        });
    }
    if !matches!(
        descriptor.evidence_class.as_str(),
        "historical_scientific_replay" | "synthetic_fault_injection"
    ) {
        return Err(SessionError::UnsupportedEvidenceClass {
            observed: descriptor.evidence_class.clone(),
        });
    }
    if descriptor.end_exclusive_unix_nanos <= descriptor.start_unix_nanos {
        return Err(SessionError::EmptySpan);
    }
    UtcTimestamp::from_unix_nanos(descriptor.start_unix_nanos)
        .map_err(|_| SessionError::SpanOutOfRange)?;
    UtcTimestamp::from_unix_nanos(descriptor.end_exclusive_unix_nanos)
        .map_err(|_| SessionError::SpanOutOfRange)?;

    let mut channel_set = BTreeSet::new();
    for source in &descriptor.channels {
        if !channel_set.insert(source.clone()) {
            return Err(SessionError::DuplicateChannel {
                canonical_source: source.clone(),
            });
        }
    }
    let mut path_set = BTreeSet::new();
    for reference in &descriptor.files {
        if !path_set.insert(reference.path.clone()) {
            return Err(SessionError::DuplicateFile {
                path: reference.path.clone(),
            });
        }
        eew_protocol::Sha256Hex::parse(&reference.sha256).map_err(|reason| {
            SessionError::InvalidDigest {
                path: reference.path.clone(),
                reason,
            }
        })?;
        match (reference.kind, reference.canonical_source.as_ref()) {
            (ReferenceKind::WaveformObject, None) => {
                return Err(SessionError::WaveformWithoutSource {
                    path: reference.path.clone(),
                });
            }
            (ReferenceKind::StationMetadata | ReferenceKind::CaptureReceipt, Some(_)) => {
                return Err(SessionError::UnexpectedFileSource {
                    path: reference.path.clone(),
                });
            }
            _ => {}
        }
    }

    // Metadata is required. Waveforms without the instrument response that
    // produced them are counts of an unknown thing.
    if !descriptor
        .files
        .iter()
        .any(|file| file.kind == ReferenceKind::StationMetadata)
    {
        return Err(SessionError::NoMetadata);
    }
    // Every channel the session offers must have material behind it, or the
    // console would list a channel that produces nothing when selected.
    for source in &descriptor.channels {
        let covered = descriptor.files.iter().any(|file| {
            file.kind == ReferenceKind::WaveformObject
                && file.canonical_source.as_deref() == Some(source.as_str())
        });
        if !covered {
            return Err(SessionError::ChannelWithoutFile {
                kind: ReferenceKind::WaveformObject,
                canonical_source: source.clone(),
            });
        }
    }

    let mut verified = Vec::with_capacity(descriptor.files.len());
    let mut total_bytes = 0_u64;
    for reference in &descriptor.files {
        let file = verify_file(reference)?;
        total_bytes = total_bytes.saturating_add(file.size_bytes);
        if total_bytes > MAX_TOTAL_REFERENCED_BYTES {
            return Err(SessionError::TotalFilesTooLarge {
                observed: total_bytes,
                maximum: MAX_TOTAL_REFERENCED_BYTES,
            });
        }
        verified.push(file);
    }
    Ok(VerifiedSession {
        descriptor,
        verified,
    })
}

/// Reads a descriptor from a file and verifies it.
///
/// # Errors
///
/// Returns [`SessionError`] when the descriptor cannot be read, is not the
/// expected schema, or fails verification.
pub fn verify_file_path(path: &Path) -> Result<VerifiedSession, SessionError> {
    let metadata = fs::metadata(path).map_err(|_| SessionError::MissingFile {
        path: path.to_path_buf(),
    })?;
    if metadata.len() > MAX_SESSION_DESCRIPTOR_BYTES {
        return Err(SessionError::DescriptorTooLarge {
            path: path.to_path_buf(),
            observed: metadata.len(),
            maximum: MAX_SESSION_DESCRIPTOR_BYTES,
        });
    }
    let bytes = read_bounded(path, MAX_SESSION_DESCRIPTOR_BYTES)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SESSION_DESCRIPTOR_BYTES {
        return Err(SessionError::DescriptorTooLarge {
            path: path.to_path_buf(),
            observed: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            maximum: MAX_SESSION_DESCRIPTOR_BYTES,
        });
    }
    let mut descriptor: HistoricalSession =
        serde_json::from_slice(&bytes).map_err(|error| SessionError::UnreadableFile {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    for reference in &mut descriptor.files {
        if reference.path.is_relative() {
            reference.path = base.join(&reference.path);
        }
    }
    verify(descriptor)
}

fn verify_file(reference: &FileReference) -> Result<VerifiedFile, SessionError> {
    let metadata = fs::metadata(&reference.path).map_err(|_| SessionError::MissingFile {
        path: reference.path.clone(),
    })?;
    let size_bytes = metadata.len();
    if size_bytes > MAX_REFERENCED_FILE_BYTES {
        return Err(SessionError::FileTooLarge {
            path: reference.path.clone(),
            observed: size_bytes,
            maximum: MAX_REFERENCED_FILE_BYTES,
        });
    }
    let bytes = read_bounded(&reference.path, MAX_REFERENCED_FILE_BYTES)?;
    let observed_size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    if observed_size > MAX_REFERENCED_FILE_BYTES {
        return Err(SessionError::FileTooLarge {
            path: reference.path.clone(),
            observed: observed_size,
            maximum: MAX_REFERENCED_FILE_BYTES,
        });
    }
    let observed = hex(&Sha256::digest(&bytes));
    if observed != reference.sha256 {
        return Err(SessionError::ContentChanged {
            path: reference.path.clone(),
            expected: reference.sha256.clone(),
            observed,
        });
    }
    Ok(VerifiedFile {
        reference: reference.clone(),
        size_bytes: observed_size,
        verified_bytes: Some(bytes),
    })
}

fn read_bounded(path: &Path, maximum: u64) -> Result<Vec<u8>, SessionError> {
    let file = fs::File::open(path).map_err(|error| SessionError::UnreadableFile {
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    let mut bytes = Vec::new();
    file.take(maximum.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| SessionError::UnreadableFile {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::{
        FileReference, HISTORICAL_SESSION_SCHEMA, HistoricalSession, ReferenceKind, SessionError,
        hex, verify,
    };
    use sha2::{Digest, Sha256};
    use std::{fs, path::PathBuf};

    struct Scratch {
        directory: PathBuf,
    }

    impl Scratch {
        fn new(name: &str) -> Self {
            let directory = std::env::temp_dir().join(format!("eew-session-{name}"));
            // A leftover from an interrupted run; nothing to do if it is not
            // there, which is the usual case.
            drop(fs::remove_dir_all(&directory));
            fs::create_dir_all(&directory).expect("a scratch directory");
            Self { directory }
        }

        fn write(&self, name: &str, contents: &[u8]) -> (PathBuf, String) {
            let path = self.directory.join(name);
            fs::write(&path, contents).expect("a written fixture");
            (path, hex(&Sha256::digest(contents)))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            // Best effort: failing to clean a scratch directory is not worth
            // failing a test for.
            drop(fs::remove_dir_all(&self.directory));
        }
    }

    fn session(files: Vec<FileReference>, channels: Vec<String>) -> HistoricalSession {
        HistoricalSession {
            schema_version: HISTORICAL_SESSION_SCHEMA.to_owned(),
            session_id: "session.test".to_owned(),
            evidence_class: "historical_scientific_replay".to_owned(),
            provider: "test-provider".to_owned(),
            endpoint: "test-endpoint".to_owned(),
            start_unix_nanos: 1_484_006_400_000_000_000,
            end_exclusive_unix_nanos: 1_484_006_460_000_000_000,
            channels,
            files,
            external_reference: None,
            metadata_source_url: None,
        }
    }

    #[test]
    fn a_session_whose_files_match_is_verified() {
        let scratch = Scratch::new("match");
        let (waveform, waveform_hash) = scratch.write("data.ms", b"synthetic waveform bytes");
        let (metadata, metadata_hash) = scratch.write("station.xml", b"<FDSNStationXML/>");
        let descriptor = session(
            vec![
                FileReference {
                    kind: ReferenceKind::WaveformObject,
                    path: waveform,
                    sha256: waveform_hash,
                    canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
                },
                FileReference {
                    kind: ReferenceKind::StationMetadata,
                    path: metadata,
                    sha256: metadata_hash,
                    canonical_source: None,
                },
            ],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        let verified = verify(descriptor).expect("the session verifies");
        assert_eq!(verified.files().len(), 2);
        assert_eq!(
            verified.waveform_files_for("FDSN:XF_TEST_00_H_H_Z").len(),
            1
        );
        assert!(verified.span().is_ok());
    }

    #[test]
    fn a_file_that_changed_is_refused_with_both_digests() {
        let scratch = Scratch::new("changed");
        let (waveform, _) = scratch.write("data.ms", b"the bytes the session was built from");
        let (metadata, metadata_hash) = scratch.write("station.xml", b"<FDSNStationXML/>");
        let descriptor = session(
            vec![
                FileReference {
                    kind: ReferenceKind::WaveformObject,
                    path: waveform,
                    // A digest of something else entirely.
                    sha256: "0".repeat(64),
                    canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
                },
                FileReference {
                    kind: ReferenceKind::StationMetadata,
                    path: metadata,
                    sha256: metadata_hash,
                    canonical_source: None,
                },
            ],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        // Refused, and both digests are in the refusal: a user has to be able
        // to tell "wrong file" from "corrupted file" without guessing.
        let error = verify(descriptor).expect_err("a changed file is refused");
        assert!(matches!(error, SessionError::ContentChanged { .. }));
        let SessionError::ContentChanged {
            expected, observed, ..
        } = error
        else {
            unreachable!("matched above")
        };
        assert_ne!(expected, observed);
    }

    #[test]
    fn a_missing_file_names_itself() {
        let scratch = Scratch::new("missing");
        let (metadata, metadata_hash) = scratch.write("station.xml", b"<FDSNStationXML/>");
        let descriptor = session(
            vec![
                FileReference {
                    kind: ReferenceKind::WaveformObject,
                    path: scratch.directory.join("never-written.ms"),
                    sha256: "0".repeat(64),
                    canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
                },
                FileReference {
                    kind: ReferenceKind::StationMetadata,
                    path: metadata,
                    sha256: metadata_hash,
                    canonical_source: None,
                },
            ],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        assert!(matches!(
            verify(descriptor),
            Err(SessionError::MissingFile { .. })
        ));
    }

    #[test]
    fn a_session_is_checked_before_anything_is_read() {
        // Nothing on disk at all. These refusals come from the descriptor's own
        // consistency, which is why they are reachable without any fixture: a
        // session that contradicts itself should not cost a file read to find
        // out.
        let mut empty_channels = session(Vec::new(), Vec::new());
        empty_channels.files = vec![FileReference {
            kind: ReferenceKind::StationMetadata,
            path: PathBuf::from("nowhere"),
            sha256: "0".repeat(64),
            canonical_source: None,
        }];
        assert_eq!(verify(empty_channels), Err(SessionError::NoChannels));

        let no_files = session(Vec::new(), vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()]);
        assert_eq!(verify(no_files), Err(SessionError::NoFiles));

        let mut backwards = session(
            vec![FileReference {
                kind: ReferenceKind::StationMetadata,
                path: PathBuf::from("nowhere"),
                sha256: "0".repeat(64),
                canonical_source: None,
            }],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        backwards.end_exclusive_unix_nanos = backwards.start_unix_nanos;
        assert_eq!(verify(backwards), Err(SessionError::EmptySpan));
    }

    #[test]
    fn waveforms_without_metadata_are_refused() {
        let descriptor = session(
            vec![FileReference {
                kind: ReferenceKind::WaveformObject,
                path: PathBuf::from("nowhere.ms"),
                sha256: "0".repeat(64),
                canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
            }],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        // Counts without the response that produced them are counts of an
        // unknown thing.
        assert_eq!(verify(descriptor), Err(SessionError::NoMetadata));
    }

    #[test]
    fn a_channel_with_no_material_behind_it_is_refused() {
        let descriptor = session(
            vec![FileReference {
                kind: ReferenceKind::StationMetadata,
                path: PathBuf::from("nowhere.xml"),
                sha256: "0".repeat(64),
                canonical_source: None,
            }],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        // Listing a channel that produces nothing when selected is worse than
        // not listing it: the user reads the empty result as a fault.
        assert!(matches!(
            verify(descriptor),
            Err(SessionError::ChannelWithoutFile { .. })
        ));
    }

    #[test]
    fn a_descriptor_round_trips_through_its_own_schema() {
        let descriptor = session(
            vec![FileReference {
                kind: ReferenceKind::WaveformObject,
                path: PathBuf::from("data.ms"),
                sha256: "a".repeat(64),
                canonical_source: Some("FDSN:XF_TEST_00_H_H_Z".to_owned()),
            }],
            vec!["FDSN:XF_TEST_00_H_H_Z".to_owned()],
        );
        let text = serde_json::to_string(&descriptor).expect("serializable");
        let parsed: HistoricalSession = serde_json::from_str(&text).expect("deserializable");
        assert_eq!(parsed, descriptor);
        // No waveform bytes anywhere in it: the descriptor names files, and
        // that is what keeps private data out of anything it is pasted into.
        assert!(!text.contains("synthetic waveform bytes"));
    }
}
