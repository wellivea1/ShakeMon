//! Emits one machine-readable, epoch-bound digital-chain assessment.
//!
//! The caller must name the exact canonical waveform source, observation time,
//! sample rate, and detector band. The report refuses to select the first epoch
//! sharing a source/rate label. Its successful output retains the exact
//! StationXML snapshot, metadata epoch, and response hashes.
//!
//! ```text
//! cargo run -p eew-core --example digital_chain_report -- \
//!   <stationxml-path> <provider> <endpoint> <transport-session> \
//!   <metadata-retrieved-unix-nanos> <metadata-source-url> \
//!   <canonical-source> <observation-unix-nanos> \
//!   <waveform-sample-rate-hz> <high-pass-hz> <low-pass-hz>
//! ```

#![allow(clippy::print_stdout, reason = "a report prints JSON to stdout")]

use std::{error::Error, fs, process::ExitCode};

use eew_core::{
    DigitalChainTarget, DigitalChainTargetRejection, DigitalChainTolerances,
    EpochBoundDigitalChainAssessment, assess_epoch_bound_digital_chain,
};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml};
use serde::Serialize;

const REPORT_ENVELOPE_SCHEMA: &str = "eew.digital-chain-report-envelope/1";

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum ReportOutcome {
    Assessed {
        schema_version: &'static str,
        assessment: Box<EpochBoundDigitalChainAssessment>,
    },
    Rejected {
        schema_version: &'static str,
        target: DigitalChainTarget,
        rejection: DigitalChainTargetRejection,
    },
}

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let Some(path) = arguments.next() else {
        return Err(usage().into());
    };
    let Some(provider) = arguments.next() else {
        return Err(usage().into());
    };
    let Some(endpoint) = arguments.next() else {
        return Err(usage().into());
    };
    let Some(transport_session) = arguments.next() else {
        return Err(usage().into());
    };
    let metadata_retrieved_unix_nanos =
        parse_required::<i64>(arguments.next(), "metadata-retrieved-unix-nanos")?;
    let Some(metadata_source_url) = arguments.next() else {
        return Err(usage().into());
    };
    let Some(canonical_source) = arguments.next() else {
        return Err(usage().into());
    };
    let observation_unix_nanos = parse_required::<i64>(arguments.next(), "observation-unix-nanos")?;
    let waveform_sample_rate_hz =
        parse_required::<f64>(arguments.next(), "waveform-sample-rate-hz")?;
    let passband_low_hz = parse_required::<f64>(arguments.next(), "high-pass-hz")?;
    let passband_high_hz = parse_required::<f64>(arguments.next(), "low-pass-hz")?;
    if arguments.next().is_some() {
        return Err(usage().into());
    }
    let observation_time_utc = UtcTimestamp::from_unix_nanos(observation_unix_nanos)?;
    let metadata_retrieved_at_utc = UtcTimestamp::from_unix_nanos(metadata_retrieved_unix_nanos)?;
    let target = DigitalChainTarget {
        canonical_source,
        observation_time_utc,
        waveform_sample_rate_hz,
        passband_low_hz,
        passband_high_hz,
    };

    let bytes = fs::read(path)?;
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new(provider)?,
        EndpointId::new(endpoint)?,
        TransportSessionId::new(transport_session)?,
        ServerReceiptTimestamp::new(metadata_retrieved_at_utc),
        metadata_source_url,
    )?;
    let snapshot = admit_stationxml(&bytes, provenance, StationXmlLimits::default())?;
    let (outcome, exit_code) = match assess_epoch_bound_digital_chain(
        &[&snapshot],
        &target,
        DigitalChainTolerances::frozen(),
    ) {
        Ok(assessment) => {
            let exit_code = if assessment.profile.rejections.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
            (
                ReportOutcome::Assessed {
                    schema_version: REPORT_ENVELOPE_SCHEMA,
                    assessment: Box::new(assessment),
                },
                exit_code,
            )
        }
        Err(rejection) => (
            ReportOutcome::Rejected {
                schema_version: REPORT_ENVELOPE_SCHEMA,
                target,
                rejection,
            },
            ExitCode::FAILURE,
        ),
    };
    println!("{}", serde_json::to_string_pretty(&outcome)?);
    Ok(exit_code)
}

fn parse_required<T>(value: Option<String>, name: &str) -> Result<T, Box<dyn Error>>
where
    T: std::str::FromStr,
    T::Err: Error + 'static,
{
    let value = value.ok_or_else(|| format!("missing {name}; {}", usage()))?;
    value.parse().map_err(Into::into)
}

const fn usage() -> &'static str {
    "usage: digital_chain_report <stationxml-path> <provider> <endpoint> \
     <transport-session> <metadata-retrieved-unix-nanos> <metadata-source-url> \
     <canonical-source> <observation-unix-nanos> <waveform-sample-rate-hz> \
     <high-pass-hz> <low-pass-hz>"
}
