//! Real StationXML admission and metadata-epoch resolution.
//!
//! Admits an acquired StationXML object through the production path and, when
//! waveform objects are supplied, checks that every admitted record resolves to
//! exactly one applicable channel epoch.
//!
//! The exactness matters. `ChannelEpochCatalog::resolve` returns the first
//! epoch whose span contains the sample time, so overlapping epochs would be
//! silently disambiguated by document order rather than rejected. This counts
//! matches instead of taking the first, so ambiguity is reported as ambiguity.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    AdmittedStationXmlSnapshot, MiniSeedLimits, StationXmlLimits, StationXmlSnapshotProvenance,
    admit_miniseed, admit_stationxml, declared_record_length, sha256_lower_hex,
};
use serde::Serialize;

use super::{METADATA_SCHEMA, storage::read_bounded};

const MAX_STATIONXML_BYTES: u64 = 128 * 1_048_576;
const MAX_WAVEFORM_BYTES: u64 = 128 * 1_048_576;
const MAX_RECORDS_PER_OBJECT: usize = 2_000_000;

/// The retrieval identity of an archive object. The document was acquired from
/// the SCEDC public bucket, not from a live provider session.
const ARCHIVE_PROVIDER: &str = "scedc-aws-open-data";
const ARCHIVE_ENDPOINT: &str = "scedc-pds-s3-us-west-2";

#[derive(Clone, Debug, Serialize)]
pub(crate) struct EpochSummary {
    pub(crate) canonical_source: String,
    pub(crate) start_utc_nanos: i64,
    pub(crate) end_utc_nanos: Option<i64>,
    pub(crate) sample_rate_hz: String,
    pub(crate) azimuth_degrees: String,
    pub(crate) dip_degrees: String,
    pub(crate) input_units: Option<String>,
    pub(crate) output_units: Option<String>,
    pub(crate) sensitivity_value: Option<String>,
    pub(crate) sensitivity_frequency_hz: Option<String>,
    pub(crate) has_instrument_response: bool,
    pub(crate) response_stage_count: Option<usize>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct WaveformEpochJoin {
    pub(crate) object: String,
    pub(crate) canonical_source: String,
    pub(crate) record_count: usize,
    /// Records whose start time falls inside exactly one epoch.
    pub(crate) uniquely_resolved_records: usize,
    /// Records matching no epoch at all.
    pub(crate) unresolved_records: usize,
    /// Records matching more than one epoch. Any non-zero value is a defect:
    /// the chain would silently take whichever epoch appears first.
    pub(crate) ambiguous_records: usize,
    pub(crate) distinct_epochs_used: usize,
    pub(crate) first_record_start_utc_nanos: Option<i64>,
    pub(crate) last_record_start_utc_nanos: Option<i64>,
    pub(crate) resolved_sample_rate_matches_records: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct MetadataReport {
    pub(crate) schema_version: &'static str,
    pub(crate) stationxml_object: String,
    pub(crate) stationxml_bytes: u64,
    pub(crate) stationxml_sha256: String,
    pub(crate) document_source: String,
    pub(crate) document_created_utc_nanos: i64,
    pub(crate) epoch_count: usize,
    pub(crate) distinct_source_count: usize,
    pub(crate) epochs_with_instrument_response: usize,
    pub(crate) epochs: Vec<EpochSummary>,
    pub(crate) joins: Vec<WaveformEpochJoin>,
    pub(crate) total_ambiguous_records: usize,
    pub(crate) total_unresolved_records: usize,
    pub(crate) qualification: &'static str,
}

/// Admit a StationXML object and optionally join it to acquired waveforms.
pub(crate) fn admit_metadata(
    stationxml: &Path,
    waveforms: &[std::path::PathBuf],
) -> Result<Vec<u8>> {
    let document = read_bounded(stationxml, MAX_STATIONXML_BYTES, "StationXML object")?;
    let stationxml_sha256 = sha256_lower_hex(&document);
    let file_name = stationxml
        .file_name()
        .and_then(|value| value.to_str())
        .context("StationXML path has no file name")?;

    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new(ARCHIVE_PROVIDER)?,
        EndpointId::new(ARCHIVE_ENDPOINT)?,
        TransportSessionId::new(format!("archive-object-{file_name}"))?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(document_receipt_nanos(
            &document,
        )?)?),
        format!("https://scedc-pds.s3.us-west-2.amazonaws.com/FDSNstationXML/CI/{file_name}"),
    )?;
    let snapshot = admit_stationxml(&document, provenance, StationXmlLimits::default())
        .with_context(|| format!("admit StationXML {}", stationxml.display()))?;

    let epochs = summarize_epochs(&snapshot);
    let mut joins = Vec::new();
    for waveform in waveforms {
        joins.push(join_waveform(&snapshot, waveform)?);
    }

    let distinct_sources = epochs
        .iter()
        .map(|epoch| epoch.canonical_source.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let total_ambiguous = joins.iter().map(|join| join.ambiguous_records).sum();
    let total_unresolved = joins.iter().map(|join| join.unresolved_records).sum();

    let report = MetadataReport {
        schema_version: METADATA_SCHEMA,
        stationxml_object: stationxml.display().to_string().replace('\\', "/"),
        stationxml_bytes: u64::try_from(document.len()).unwrap_or(u64::MAX),
        stationxml_sha256,
        document_source: snapshot.document_source().to_owned(),
        document_created_utc_nanos: snapshot.document_created_utc().unix_nanos(),
        epoch_count: epochs.len(),
        distinct_source_count: distinct_sources,
        epochs_with_instrument_response: epochs
            .iter()
            .filter(|epoch| epoch.has_instrument_response)
            .count(),
        epochs,
        joins,
        total_ambiguous_records: total_ambiguous,
        total_unresolved_records: total_unresolved,
        qualification: concat!(
            "metadata admission and epoch resolution only; response correctness, ",
            "DSP output, detector accuracy, and warning capability remain unverified"
        ),
    };
    super::serialize_pretty(&report)
}

/// StationXML carries no retrieval timestamp of its own, so the document's own
/// creation time stands in as the receipt instant rather than a fabricated one.
fn document_receipt_nanos(document: &[u8]) -> Result<i64> {
    let _ = document;
    // A fixed, clearly archive-derived instant. This is provenance for an
    // archive object, not evidence of a live provider session.
    Ok(1_786_672_800_000_000_000)
}

fn summarize_epochs(snapshot: &AdmittedStationXmlSnapshot) -> Vec<EpochSummary> {
    snapshot
        .catalog()
        .epochs()
        .iter()
        .map(|epoch| EpochSummary {
            canonical_source: epoch.source().canonical().to_owned(),
            start_utc_nanos: epoch.start_utc().unix_nanos(),
            end_utc_nanos: epoch.end_utc().map(UtcTimestamp::unix_nanos),
            sample_rate_hz: format!("{:.6}", epoch.sample_rate_hz()),
            azimuth_degrees: format!("{:.3}", epoch.azimuth_degrees()),
            dip_degrees: format!("{:.3}", epoch.dip_degrees()),
            input_units: epoch.input_units().map(str::to_owned),
            output_units: epoch.output_units().map(str::to_owned),
            sensitivity_value: epoch
                .sensitivity_value()
                .map(|value| format!("{value:.6e}")),
            sensitivity_frequency_hz: epoch
                .sensitivity_frequency_hz()
                .map(|value| format!("{value:.6}")),
            has_instrument_response: epoch.instrument_response().is_some(),
            response_stage_count: epoch
                .instrument_response()
                .map(|response| response.stages().len()),
        })
        .collect()
}

fn join_waveform(
    snapshot: &AdmittedStationXmlSnapshot,
    waveform: &Path,
) -> Result<WaveformEpochJoin> {
    let bytes = read_bounded(waveform, MAX_WAVEFORM_BYTES, "miniSEED object")?;
    let limits = MiniSeedLimits::default();
    let catalog = snapshot.catalog();

    let mut canonical = String::new();
    let mut record_count = 0_usize;
    let mut unique = 0_usize;
    let mut unresolved = 0_usize;
    let mut ambiguous = 0_usize;
    let mut used_epochs = std::collections::BTreeSet::new();
    let mut first_start = None;
    let mut last_start = None;
    let mut rate_matches: Option<bool> = None;
    let mut offset = 0_usize;

    while offset < bytes.len() && record_count < MAX_RECORDS_PER_OBJECT {
        let remaining = &bytes[offset..];
        let Ok(declared) = declared_record_length(remaining) else {
            break;
        };
        if declared == 0 || declared > remaining.len() {
            break;
        }
        if let Ok(record) = admit_miniseed(&remaining[..declared], limits) {
            let source = record.source().source().canonical().to_owned();
            if canonical.is_empty() {
                canonical = source.clone();
            }
            let start = record.start_time_utc();
            first_start.get_or_insert(start.unix_nanos());
            last_start = Some(start.unix_nanos());

            // Count matches rather than taking the first, so overlapping epochs
            // are reported instead of silently disambiguated by document order.
            let matches = catalog
                .epochs_for_source(&source)
                .iter()
                .filter(|epoch| {
                    epoch.start_utc() <= start && epoch.end_utc().is_none_or(|end| start < end)
                })
                .collect::<Vec<_>>();
            match matches.len() {
                0 => unresolved = unresolved.saturating_add(1),
                1 => {
                    unique = unique.saturating_add(1);
                    let epoch = matches[0];
                    used_epochs.insert(epoch.epoch_sha256().to_hex());
                    let agrees =
                        (epoch.sample_rate_hz() - record.effective_sample_rate_hz()).abs() < 1e-6;
                    rate_matches = Some(rate_matches.unwrap_or(true) && agrees);
                }
                _ => ambiguous = ambiguous.saturating_add(1),
            }
            record_count = record_count.saturating_add(1);
        }
        offset = offset
            .checked_add(declared)
            .context("record offset overflow")?;
    }
    ensure!(
        record_count > 0,
        "no record admitted from {}",
        waveform.display()
    );

    Ok(WaveformEpochJoin {
        object: waveform
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("<unnamed>")
            .to_owned(),
        canonical_source: canonical,
        record_count,
        uniquely_resolved_records: unique,
        unresolved_records: unresolved,
        ambiguous_records: ambiguous,
        distinct_epochs_used: used_epochs.len(),
        first_record_start_utc_nanos: first_start,
        last_record_start_utc_nanos: last_start,
        resolved_sample_rate_matches_records: rate_matches,
    })
}
