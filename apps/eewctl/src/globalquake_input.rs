//! Read-only input inspection for the archived GlobalQuake comparison.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use anyhow::{Context, Result};
use eew_backend::{ReferenceKind, historical::verify_file_path, read_session};
use eew_ingest::WaveformSourceIdentity;
use serde_json::json;

use crate::{CommandStatus, write_output};

const ARCHIVED_COMMIT: &str = "c96985c86d5fb10c05d46054b0efc27d9cab7f53";
const ARCHIVED_VERSION: &str = "v0.11.0_pre-2";

pub(super) fn run(json: bool, session_path: &Path) -> Result<CommandStatus> {
    let mut session = verify_file_path(session_path).context("verify historical session")?;
    let archive = read_session(&mut session).context("read historical archive")?;
    let (_, descriptor_digest) = session
        .descriptor_origin()
        .context("historical input identity")?;
    let descriptor = session.descriptor();
    let mut groups: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut channels = Vec::new();
    let mut admitted_metadata: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for record in archive.normalized() {
        let source = record.admitted_miniseed().source().source().canonical();
        admitted_metadata
            .entry(source)
            .or_default()
            .insert(record.metadata().epoch().epoch_sha256().to_hex());
    }

    for source in archive.channels() {
        let identity = WaveformSourceIdentity::from_fdsn_source_id(source)
            .context("read canonical archive channel identity")?;
        groups
            .entry((identity.network().to_owned(), identity.station().to_owned()))
            .or_default()
            .push(source);
        let runs = archive.runs_for(source);
        let files: Vec<_> = session
            .waveform_files_for(source)
            .iter()
            .map(|file| json!({"sha256": file.reference.sha256, "bytes": file.size_bytes}))
            .collect();
        channels.push(json!({
            "canonical_source": source,
            "waveform_files": files,
            "admitted_records": runs.len(),
            "first_record_start_utc_unix_nanos": runs.iter().map(|run| run.start_utc.unix_nanos()).min(),
            "last_record_end_exclusive_utc_unix_nanos": runs.iter().filter_map(|run| run.end_exclusive_nanos()).max(),
            "normalized_metadata_epoch_sha256s": admitted_metadata.get(source),
        }));
    }
    let collisions: Vec<_> = groups
        .iter()
        .filter(|(_, channels)| channels.len() > 1)
        .map(|((network, station), channels)| {
            json!({ "network": network, "station": station, "canonical_sources": channels })
        })
        .collect();
    let station_routing = if collisions.is_empty() {
        "unique_network_station_keys"
    } else {
        "network_station_key_collisions"
    };
    let metadata_files: Vec<_> = session
        .files()
        .iter()
        .filter(|file| file.reference.kind == ReferenceKind::StationMetadata)
        .map(|file| json!({"sha256": file.reference.sha256, "bytes": file.size_bytes}))
        .collect();
    let report = json!({
        "schema_version": "eewctl.replay.globalquake-input/1",
        "baseline": {
            "source_version": ARCHIVED_VERSION,
            "source_commit": ARCHIVED_COMMIT,
            "station_dispatch_key": ["network", "station"],
            "executed": false,
        },
        "session": {
            "id": descriptor.session_id,
            "sha256": descriptor_digest,
            "provider": descriptor.provider,
            "declared_evidence_class": descriptor.evidence_class,
            "start_utc_unix_nanos": descriptor.start_unix_nanos,
            "end_exclusive_utc_unix_nanos": descriptor.end_exclusive_unix_nanos,
        },
        "clocks": {
            "waveform": "historical_sample_utc",
            "baseline_availability": null,
        },
        "station_routing": station_routing,
        "network_station_count": groups.len(),
        "channels": channels,
        "collisions": collisions,
        "station_metadata_files": metadata_files,
        "archive": {
            "records_admitted": archive.records_read(),
            "records_refused": archive.refused_count(),
            "records_normalized": archive.normalized().len(),
            "records_excluded_by_normalization_limit": archive.records_beyond_detection_limit(),
            "records_not_normalized": archive.records_not_normalized(),
            "metadata_refusals": archive.metadata_refusals().len(),
        },
        "matched_comparison_executed": false,
        "warning_capability": false,
    });
    write_output(json, &report, || {
        format!(
            "Historical session {} · {} channel(s) · {} station routing collision(s)\n\
             {} records admitted · archived GlobalQuake {} execution unavailable in this check",
            descriptor.session_id,
            channels.len(),
            collisions.len(),
            archive.records_read(),
            ARCHIVED_VERSION,
        )
    })?;
    Ok(CommandStatus::Success)
}
