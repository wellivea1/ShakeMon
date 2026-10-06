use std::{error::Error, fs};

use eew_core::{
    ClockReading, FilesystemStationXmlStore, LiveStationXmlActivationCause,
    LiveStationXmlFailureCategory, LiveStationXmlRegistry, LiveStationXmlRegistryConfig,
    LiveStationXmlTransitionOutcome, MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES,
    MAX_STATIONXML_TRANSITION_RECORD_BYTES, StationXmlImmutableWriteDisposition,
    StationXmlStoreError, StationXmlStoreLimits, verify_stationxml_snapshot_bytes,
    verify_stationxml_transition_bytes,
};
use eew_domain::{
    ContentHash, DurationNanos, EndpointId, MonotonicTimestamp, ProviderId, ServerReceiptTimestamp,
    SourceIdentity, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    AdmittedStationXmlSnapshot, StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml,
};
use tempfile::TempDir;

const URL: &str = "https://metadata.invalid/fdsnws/station/1/query";
const REQUIRED: &str = "FDSN:XF_TEST_00_H_H_Z";

#[test]
fn parser_generations_reopen_exactly_and_cannot_relabel_existing_content()
-> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = store(&directory, 4, 8)?;
    let legacy = snapshot("2", "legacy", 1000)?;
    let legacy_receipt = store.persist_snapshot(&legacy)?;
    let old_manifest = fs::read(directory.path().join(&legacy_receipt.manifest_file))?;
    let as_provider = admit_stationxml(
        legacy.raw_document(),
        legacy
            .provenance()
            .clone()
            .with_admission_profile(eew_ingest::StationXmlAdmissionProfile::ProviderV3),
        StationXmlLimits::default(),
    )?;
    assert!(matches!(
        store.ensure_snapshot_content(&as_provider),
        Err(StationXmlStoreError::ImmutableConflict { .. })
    ));
    assert_eq!(
        fs::read(directory.path().join(&legacy_receipt.manifest_file))?,
        old_manifest
    );
    assert_eq!(
        store
            .load_snapshot(legacy.raw_sha256())?
            .snapshot()
            .catalog(),
        legacy.catalog()
    );

    let text = stationxml("3")
        .replace("encoding=\"UTF-8\"", "encoding=\"ASCII\"")
        .replace(
            "<Channel code=\"HHZ\"",
            "<Channel endDate=\"2500-12-31T23:59:59\" code=\"HHZ\"",
        );
    let candidate = admit_stationxml(
        text.as_bytes(),
        legacy
            .provenance()
            .clone()
            .with_admission_profile(eew_ingest::StationXmlAdmissionProfile::ProviderV3),
        StationXmlLimits::default(),
    )?;
    store.persist_snapshot(&candidate)?;
    let loaded = store.load_snapshot(candidate.raw_sha256())?;
    assert_eq!(loaded.snapshot().raw_document(), text.as_bytes());
    assert_eq!(loaded.snapshot().provenance(), candidate.provenance());
    assert_eq!(loaded.snapshot().catalog(), candidate.catalog());
    assert_eq!(
        loaded.snapshot().catalog().epochs()[0]
            .end_utc()
            .ok_or("lost end")?
            .unix_nanos(),
        16_756_761_599_000_000_000
    );
    let count_text = stationxml("4").replace("COUNTS", "count");
    let count_candidate = admit_stationxml(
        count_text.as_bytes(),
        legacy
            .provenance()
            .clone()
            .with_admission_profile(eew_ingest::StationXmlAdmissionProfile::ProviderV4),
        StationXmlLimits::default(),
    )?;
    let count_receipt = store.persist_snapshot(&count_candidate)?;
    let count_manifest = fs::read(directory.path().join(&count_receipt.manifest_file))?;
    let count_loaded = store.load_snapshot(count_candidate.raw_sha256())?;
    assert_eq!(count_loaded.snapshot().catalog(), count_candidate.catalog());
    assert_eq!(
        count_loaded.snapshot().raw_document(),
        count_text.as_bytes()
    );
    assert_eq!(
        count_loaded.snapshot().catalog().epochs()[0].output_units(),
        Some("COUNTS")
    );
    assert_eq!(
        count_loaded.snapshot().provenance().parser_identity(),
        "stationxml-rs/0.2.4+eew-preflight/4"
    );
    let count_as_old = admit_stationxml(
        count_text.as_bytes(),
        legacy
            .provenance()
            .clone()
            .with_admission_profile(eew_ingest::StationXmlAdmissionProfile::ProviderV3),
        StationXmlLimits::default(),
    )?;
    assert!(matches!(
        store.ensure_snapshot_content(&count_as_old),
        Err(StationXmlStoreError::ImmutableConflict { .. })
    ));
    assert_eq!(
        fs::read(directory.path().join(&count_receipt.manifest_file))?,
        count_manifest
    );
    assert_eq!(store.verify_all()?.snapshot_count, 3);
    Ok(())
}

fn reading(utc: i64, monotonic: u64) -> Result<ClockReading, Box<dyn Error>> {
    Ok(ClockReading {
        utc: ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc)?),
        monotonic: MonotonicTimestamp::from_nanos(monotonic),
    })
}

fn stationxml(sensitivity: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>store-fixture</Source>
  <Created>2026-08-25T00:00:00Z</Created>
  <Network code="XF" startDate="2026-01-01T00:00:00Z">
    <Station code="TEST" startDate="2026-01-01T00:00:00Z">
      <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Site><Name>Test</Name></Site>
      <Channel code="HHZ" locationCode="00" startDate="2026-01-01T00:00:00Z">
        <Latitude>34</Latitude><Longitude>-118</Longitude><Elevation>100</Elevation><Depth>0</Depth>
        <Azimuth>0</Azimuth><Dip>-90</Dip><SampleRate>100</SampleRate>
        <Response><InstrumentSensitivity><Value>{sensitivity}</Value><Frequency>1</Frequency><InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits></InstrumentSensitivity></Response>
      </Channel>
    </Station>
  </Network>
</FDSNStationXML>"#
    )
}

fn snapshot(
    sensitivity: &str,
    session: &str,
    retrieved_utc: i64,
) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("metadata-provider")?,
        EndpointId::new("https://metadata.invalid")?,
        TransportSessionId::new(session)?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(retrieved_utc)?),
        URL,
    )?;
    Ok(admit_stationxml(
        stationxml(sensitivity).as_bytes(),
        provenance,
        StationXmlLimits::default(),
    )?)
}

fn registry() -> Result<LiveStationXmlRegistry, Box<dyn Error>> {
    Ok(LiveStationXmlRegistry::new(
        LiveStationXmlRegistryConfig::new(
            ProviderId::new("metadata-provider")?,
            EndpointId::new("https://metadata.invalid")?,
            URL,
            vec![SourceIdentity::new(REQUIRED, REQUIRED)?],
            DurationNanos::from_nanos(20),
            DurationNanos::from_nanos(100),
            3,
            1_000_000,
        )?,
    ))
}

fn store(
    directory: &TempDir,
    maximum_snapshots: usize,
    maximum_transitions: usize,
) -> Result<FilesystemStationXmlStore, Box<dyn Error>> {
    Ok(FilesystemStationXmlStore::new(
        directory.path(),
        StationXmlStoreLimits::new(
            StationXmlLimits::default(),
            maximum_snapshots,
            maximum_transitions,
        )?,
    )?)
}

#[test]
fn immutable_snapshot_round_trip_is_idempotent_and_path_free() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = store(&directory, 4, 8)?;
    let candidate = snapshot("2", "metadata-session-1", 1_000)?;

    let created = store.persist_snapshot(&candidate)?;
    assert_eq!(
        created.snapshot_disposition,
        StationXmlImmutableWriteDisposition::Created
    );
    assert_eq!(
        created.manifest_disposition,
        StationXmlImmutableWriteDisposition::Created
    );
    let repeated = store.persist_snapshot(&candidate)?;
    assert_eq!(
        repeated.snapshot_disposition,
        StationXmlImmutableWriteDisposition::AlreadyPresent
    );
    assert_eq!(
        repeated.manifest_disposition,
        StationXmlImmutableWriteDisposition::AlreadyPresent
    );
    let manifest_path = directory.path().join(&created.manifest_file);
    let first_manifest = fs::read(&manifest_path)?;
    let reconfirmed = snapshot("2", "metadata-session-2", 1_010)?;
    assert_eq!(reconfirmed.raw_sha256(), candidate.raw_sha256());
    assert!(matches!(
        store.persist_snapshot(&reconfirmed),
        Err(StationXmlStoreError::ImmutableConflict { .. })
    ));
    assert_eq!(fs::read(&manifest_path)?, first_manifest);

    let loaded = store.load_snapshot(candidate.raw_sha256())?;
    assert_eq!(loaded.snapshot().raw_document(), candidate.raw_document());
    assert_eq!(loaded.snapshot().provenance(), candidate.provenance());
    assert_eq!(loaded.snapshot_file(), created.snapshot_file);
    assert_eq!(loaded.manifest_file(), created.manifest_file);
    let summary = store.verify_all()?;
    assert_eq!(summary.snapshot_count, 1);
    assert_eq!(summary.transition_count, 0);
    assert!(summary.restart_requires_fresh_confirmation);
    assert!(!summary.network_access);
    assert!(!summary.warning_capability);

    let receipt_json = serde_json::to_string(&created)?;
    assert!(!receipt_json.contains(directory.path().to_string_lossy().as_ref()));
    assert!(!receipt_json.contains(URL));
    Ok(())
}

#[test]
fn snapshot_tampering_and_immutable_conflict_fail_without_overwrite() -> Result<(), Box<dyn Error>>
{
    let tampered_directory = TempDir::new()?;
    let tampered_store = store(&tampered_directory, 4, 8)?;
    let candidate = snapshot("2", "metadata-session-1", 1_000)?;
    let receipt = tampered_store.persist_snapshot(&candidate)?;
    fs::write(
        tampered_directory.path().join(&receipt.snapshot_file),
        b"not the authenticated StationXML bytes",
    )?;
    assert!(matches!(
        tampered_store.load_snapshot(candidate.raw_sha256()),
        Err(StationXmlStoreError::HashMismatch { .. })
    ));

    let conflict_directory = TempDir::new()?;
    let conflict_store = store(&conflict_directory, 4, 8)?;
    let file_name = format!("{}.stationxml", candidate.raw_sha256());
    let manifest_file_name = format!("{}.stationxml-manifest.json", candidate.raw_sha256());
    let conflicting = b"pre-existing immutable bytes";
    let conflicting_manifest = b"pre-existing immutable manifest bytes";
    fs::write(conflict_directory.path().join(&file_name), conflicting)?;
    fs::write(
        conflict_directory.path().join(&manifest_file_name),
        conflicting_manifest,
    )?;
    assert!(matches!(
        conflict_store.persist_snapshot(&candidate),
        Err(StationXmlStoreError::ImmutableConflict { .. })
    ));
    assert_eq!(
        fs::read(conflict_directory.path().join(&file_name))?,
        conflicting
    );
    assert_eq!(
        fs::read(conflict_directory.path().join(&manifest_file_name))?,
        conflicting_manifest
    );
    assert_eq!(fs::read_dir(conflict_directory.path())?.count(), 2);
    Ok(())
}

#[test]
fn snapshot_manifest_reader_rejects_noncanonical_and_unknown_fields() -> Result<(), Box<dyn Error>>
{
    let directory = TempDir::new()?;
    let store = store(&directory, 4, 8)?;
    let candidate = snapshot("2", "metadata-session-1", 1_000)?;
    let receipt = store.persist_snapshot(&candidate)?;
    let manifest_path = directory.path().join(&receipt.manifest_file);
    let canonical = fs::read(&manifest_path)?;

    let mut noncanonical = canonical.clone();
    noncanonical.push(b'\n');
    fs::write(&manifest_path, noncanonical)?;
    assert!(matches!(
        store.load_snapshot(candidate.raw_sha256()),
        Err(StationXmlStoreError::NonCanonicalJson { .. })
    ));

    let mut value: serde_json::Value = serde_json::from_slice(&canonical)?;
    value
        .as_object_mut()
        .ok_or("manifest fixture was not an object")?
        .insert("unexpected".to_owned(), serde_json::Value::Bool(true));
    fs::write(&manifest_path, serde_json::to_vec(&value)?)?;
    assert!(matches!(
        store.load_snapshot(candidate.raw_sha256()),
        Err(StationXmlStoreError::JsonParse { .. })
    ));
    Ok(())
}

#[test]
fn strict_directory_scan_rejects_incomplete_unknown_or_orphan_entries() -> Result<(), Box<dyn Error>>
{
    let directory = TempDir::new()?;
    let store = store(&directory, 4, 8)?;
    fs::write(directory.path().join(".eew-object-interrupted.tmp"), b"x")?;
    assert!(matches!(
        store.verify_all(),
        Err(StationXmlStoreError::IncompleteTemporaryWrite { .. })
    ));
    fs::remove_file(directory.path().join(".eew-object-interrupted.tmp"))?;

    fs::write(directory.path().join("unknown.bin"), b"x")?;
    assert!(matches!(
        store.verify_all(),
        Err(StationXmlStoreError::UnexpectedEntry { .. })
    ));
    fs::remove_file(directory.path().join("unknown.bin"))?;

    let orphan = format!("{}.stationxml", ContentHash::from_bytes([0_u8; 32]));
    fs::write(directory.path().join(orphan), b"orphan")?;
    assert!(matches!(
        store.verify_all(),
        Err(StationXmlStoreError::OrphanOrMissingSnapshot)
    ));
    assert!(matches!(
        store.persist_snapshot(&snapshot("2", "metadata-session-1", 1_000)?),
        Err(StationXmlStoreError::OrphanOrMissingSnapshot)
    ));
    Ok(())
}

#[test]
fn directory_count_and_reader_bounds_fail_closed() -> Result<(), Box<dyn Error>> {
    assert!(matches!(
        StationXmlStoreLimits::new(StationXmlLimits::default(), 0, 1),
        Err(StationXmlStoreError::InvalidLimits { .. })
    ));
    let directory = TempDir::new()?;
    let bounded_store = store(&directory, 1, 1)?;
    let candidate = snapshot("2", "metadata-session-1", 1_000)?;
    bounded_store.persist_snapshot(&candidate)?;
    let second_candidate = snapshot("3", "metadata-session-2", 1_010)?;
    assert!(matches!(
        bounded_store.persist_snapshot(&second_candidate),
        Err(StationXmlStoreError::DirectoryLimitExceeded {
            kind: "snapshots",
            ..
        })
    ));
    assert_eq!(fs::read_dir(directory.path())?.count(), 2);
    let second = format!("{}.stationxml", ContentHash::from_bytes([1_u8; 32]));
    fs::write(directory.path().join(second), b"second")?;
    assert!(matches!(
        bounded_store.verify_all(),
        Err(StationXmlStoreError::DirectoryLimitExceeded {
            kind: "snapshots",
            ..
        })
    ));

    let transition_directory = TempDir::new()?;
    let transition_store = store(&transition_directory, 1, 1)?;
    let mut live_registry = registry()?;
    let live_snapshot = snapshot("2", "metadata-session-1", 1_000)?;
    transition_store.persist_snapshot(&live_snapshot)?;
    let first =
        live_registry.apply_candidate(live_snapshot, reading(1_000, 10)?, reading(1_001, 11)?)?;
    let registry_session = TransportSessionId::new("registry-session-1")?;
    transition_store.persist_transition(&registry_session, &first)?;
    let second = live_registry.record_refresh_failure(
        LiveStationXmlFailureCategory::Transport,
        reading(1_002, 12)?,
    )?;
    assert!(matches!(
        transition_store.persist_transition(&registry_session, &second),
        Err(StationXmlStoreError::DirectoryLimitExceeded {
            kind: "transition records",
            ..
        })
    ));
    assert_eq!(fs::read_dir(transition_directory.path())?.count(), 3);
    assert!(matches!(
        bounded_store.load_transition("../escape.stationxml-transition.json"),
        Err(StationXmlStoreError::InvalidFileName { .. })
    ));

    let oversized_manifest = vec![b'x'; MAX_STATIONXML_SNAPSHOT_MANIFEST_BYTES + 1];
    assert!(matches!(
        verify_stationxml_snapshot_bytes(
            "00.stationxml-manifest.json",
            &oversized_manifest,
            b"",
            StationXmlLimits::default(),
        ),
        Err(StationXmlStoreError::ObjectTooLarge { .. })
    ));
    let oversized_transition = vec![b'x'; MAX_STATIONXML_TRANSITION_RECORD_BYTES + 1];
    assert!(matches!(
        verify_stationxml_transition_bytes(
            "00.00000000000000000001.stationxml-transition.json",
            &oversized_transition,
        ),
        Err(StationXmlStoreError::ObjectTooLarge { .. })
    ));
    Ok(())
}

#[test]
fn transition_chain_round_trip_is_idempotent_and_complete() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = store(&directory, 4, 8)?;
    let registry_session = TransportSessionId::new("registry-session-1")?;
    let mut registry = registry()?;
    let first_snapshot = snapshot("2", "metadata-session-1", 1_000)?;
    store.persist_snapshot(&first_snapshot)?;

    let first =
        registry.apply_candidate(first_snapshot, reading(1_000, 10)?, reading(1_001, 11)?)?;
    let first_receipt = store.persist_transition(&registry_session, &first)?;
    assert_eq!(
        first_receipt.disposition,
        StationXmlImmutableWriteDisposition::Created
    );
    assert!(first_receipt.previous_record_sha256.is_none());

    let confirmed = registry.apply_candidate(
        snapshot("2", "metadata-session-2", 1_010)?,
        reading(1_010, 20)?,
        reading(1_011, 21)?,
    )?;
    let confirmed_receipt = store.persist_transition(&registry_session, &confirmed)?;
    assert_eq!(
        confirmed_receipt.previous_record_sha256.as_deref(),
        Some(first_receipt.transition_record_sha256.as_str())
    );

    let failed = registry.record_refresh_failure(
        LiveStationXmlFailureCategory::Transport,
        reading(1_012, 30)?,
    )?;
    let failed_receipt = store.persist_transition(&registry_session, &failed)?;
    assert_eq!(
        failed_receipt.previous_record_sha256.as_deref(),
        Some(confirmed_receipt.transition_record_sha256.as_str())
    );
    let repeated = store.persist_transition(&registry_session, &failed)?;
    assert_eq!(
        repeated.disposition,
        StationXmlImmutableWriteDisposition::AlreadyPresent
    );

    let loaded = store.load_transition(&failed_receipt.transition_file)?;
    assert_eq!(loaded.transition(), &failed);
    assert_eq!(loaded.registry_session(), &registry_session);
    let summary = store.verify_all()?;
    assert_eq!(summary.snapshot_count, 1);
    assert_eq!(summary.transition_count, 3);
    assert_eq!(summary.registry_session_count, 1);
    assert!(!summary.network_access);
    assert!(summary.restart_requires_fresh_confirmation);
    assert_eq!(store.verify_all()?, summary);
    Ok(())
}

#[test]
fn missing_predecessor_and_absent_success_snapshot_are_refused_before_write()
-> Result<(), Box<dyn Error>> {
    let missing_snapshot_directory = TempDir::new()?;
    let missing_snapshot_store = store(&missing_snapshot_directory, 4, 8)?;
    let registry_session = TransportSessionId::new("registry-session-1")?;
    let mut registry = registry()?;
    let first = registry.apply_candidate(
        snapshot("2", "metadata-session-1", 1_000)?,
        reading(1_000, 10)?,
        reading(1_001, 11)?,
    )?;
    assert!(
        missing_snapshot_store
            .persist_transition(&registry_session, &first)
            .is_err()
    );
    assert_eq!(fs::read_dir(missing_snapshot_directory.path())?.count(), 0);

    let missing_prior_directory = TempDir::new()?;
    let missing_prior_store = store(&missing_prior_directory, 4, 8)?;
    let same_bytes = snapshot("2", "metadata-session-2", 1_010)?;
    missing_prior_store.persist_snapshot(&same_bytes)?;
    let second = registry.apply_candidate(same_bytes, reading(1_010, 20)?, reading(1_011, 21)?)?;
    assert!(matches!(
        missing_prior_store.persist_transition(&registry_session, &second),
        Err(StationXmlStoreError::MissingPreviousTransition { .. })
    ));
    assert_eq!(fs::read_dir(missing_prior_directory.path())?.count(), 2);
    Ok(())
}

#[test]
fn transition_immutable_conflict_preserves_original_record() -> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = store(&directory, 4, 8)?;
    let registry_session = TransportSessionId::new("registry-session-1")?;
    let mut registry = registry()?;
    let candidate = snapshot("2", "metadata-session-1", 1_000)?;
    store.persist_snapshot(&candidate)?;
    let first = registry.apply_candidate(candidate, reading(1_000, 10)?, reading(1_001, 11)?)?;
    let receipt = store.persist_transition(&registry_session, &first)?;
    let record_path = directory.path().join(&receipt.transition_file);
    let original = fs::read(&record_path)?;

    let mut conflicting = first;
    conflicting.observed_utc = ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_002)?);
    assert!(matches!(
        store.persist_transition(&registry_session, &conflicting),
        Err(StationXmlStoreError::ImmutableConflict { .. })
    ));
    assert_eq!(fs::read(record_path)?, original);
    Ok(())
}

#[test]
fn cross_record_state_discontinuity_is_refused_before_immutable_write() -> Result<(), Box<dyn Error>>
{
    let directory = TempDir::new()?;
    let store = store(&directory, 4, 8)?;
    let registry_session = TransportSessionId::new("registry-session-1")?;
    let mut registry = registry()?;
    let first_snapshot = snapshot("2", "metadata-session-1", 1_000)?;
    let changed_snapshot = snapshot("3", "metadata-session-2", 1_010)?;
    store.persist_snapshot(&first_snapshot)?;
    store.persist_snapshot(&changed_snapshot)?;
    let first =
        registry.apply_candidate(first_snapshot, reading(1_000, 10)?, reading(1_001, 11)?)?;
    store.persist_transition(&registry_session, &first)?;
    let mut changed =
        registry.apply_candidate(changed_snapshot, reading(1_010, 20)?, reading(1_011, 21)?)?;
    changed.active_version_before = None;
    changed.active_version_after = Some(1);
    changed.transition = LiveStationXmlTransitionOutcome::Activated {
        cause: LiveStationXmlActivationCause::InitialCandidate,
    };
    assert!(matches!(
        store.persist_transition(&registry_session, &changed),
        Err(StationXmlStoreError::TransitionSequence {
            reason: "transition active version does not continue the prior state"
        })
    ));
    let summary = store.verify_all()?;
    assert_eq!(summary.transition_count, 1);
    Ok(())
}

#[test]
fn tampered_previous_record_hash_is_visible_to_whole_store_verification()
-> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let store = store(&directory, 4, 8)?;
    let registry_session = TransportSessionId::new("registry-session-1")?;
    let mut registry = registry()?;
    let first_snapshot = snapshot("2", "metadata-session-1", 1_000)?;
    store.persist_snapshot(&first_snapshot)?;
    let first =
        registry.apply_candidate(first_snapshot, reading(1_000, 10)?, reading(1_001, 11)?)?;
    store.persist_transition(&registry_session, &first)?;
    let second = registry.apply_candidate(
        snapshot("2", "metadata-session-2", 1_010)?,
        reading(1_010, 20)?,
        reading(1_011, 21)?,
    )?;
    let second_receipt = store.persist_transition(&registry_session, &second)?;
    let third = registry.record_refresh_failure(
        LiveStationXmlFailureCategory::Transport,
        reading(1_012, 30)?,
    )?;
    let third_receipt = store.persist_transition(&registry_session, &third)?;
    let third_path = directory.path().join(&third_receipt.transition_file);
    let canonical = String::from_utf8(fs::read(&third_path)?)?;
    let replacement = "0".repeat(64);
    let tampered = canonical.replacen(&second_receipt.transition_record_sha256, &replacement, 1);
    assert_ne!(tampered, canonical);
    fs::write(&third_path, tampered.as_bytes())?;

    store.load_transition(&third_receipt.transition_file)?;
    assert!(matches!(
        store.verify_all(),
        Err(StationXmlStoreError::TransitionSequence { .. })
    ));
    Ok(())
}
