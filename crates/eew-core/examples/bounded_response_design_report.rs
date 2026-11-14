//! Derives one bounded causal response-correction design from an exact epoch.
//!
//! The input StationXML is read only from the caller-supplied path. This tool
//! emits identities, hashes, coefficients, validation metrics, and a typed
//! rejection; it never embeds or redistributes the input document.

#![allow(clippy::print_stdout, reason = "a report prints JSON to stdout")]

use std::{error::Error, fs, process::ExitCode};

use eew_core::{
    CausalPassbandConfig, CausalResponseCorrectionDesign, ResponseCorrectionProfile,
    ResponseCorrectionUnavailableReason,
};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{StationXmlLimits, StationXmlSnapshotProvenance, admit_stationxml};
use serde::Serialize;

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Outcome {
    Designed {
        schema_version: &'static str,
        canonical_source: String,
        observation_time_utc: UtcTimestamp,
        stationxml_snapshot_sha256: eew_domain::ContentHash,
        metadata_epoch_sha256: eew_domain::ContentHash,
        response_sha256: eew_domain::ContentHash,
        design: Box<CausalResponseCorrectionDesign>,
    },
    Rejected {
        schema_version: &'static str,
        canonical_source: String,
        observation_time_utc: UtcTimestamp,
        reason: ReportRejection,
    },
}

#[derive(Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
enum ReportRejection {
    ResponseCorrection {
        detail: ResponseCorrectionUnavailableReason,
    },
    EpochMissingCompleteResponse,
    NoCoveringEpoch,
}

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let path = arguments.next().ok_or_else(usage)?;
    let canonical_source = arguments.next().ok_or_else(usage)?;
    let observation_unix_nanos = parse_required::<i64>(arguments.next(), "observation")?;
    let sample_rate_hz = parse_required::<f64>(arguments.next(), "sample-rate")?;
    let high_pass_hz = parse_required::<f64>(arguments.next(), "high-pass")?;
    let low_pass_hz = parse_required::<f64>(arguments.next(), "low-pass")?;
    let profile = match arguments.next().as_deref() {
        None => ResponseCorrectionProfile::LegacyV3,
        Some("--nyquist-regularized-v6") => ResponseCorrectionProfile::NyquistRegularizedV6,
        Some(_) => return Err(usage().into()),
    };
    if arguments.next().is_some() {
        return Err(usage().into());
    }
    let observation_time_utc = UtcTimestamp::from_unix_nanos(observation_unix_nanos)?;
    let bytes = fs::read(path)?;
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("local-response-design")?,
        EndpointId::new("local-file")?,
        TransportSessionId::new("bounded-response-design")?,
        ServerReceiptTimestamp::new(observation_time_utc),
        "https://local.invalid/caller-supplied-stationxml",
    )?;
    let snapshot = admit_stationxml(&bytes, provenance, StationXmlLimits::default())?;
    let outcome = if let Some(epoch) = snapshot
        .catalog()
        .resolve(&canonical_source, observation_time_utc)
    {
        match (
            epoch.instrument_response(),
            epoch.response_sha256(),
            epoch.sensitivity_frequency_hz(),
        ) {
            (Some(response), Some(response_sha256), Some(anchor_frequency_hz)) => {
                let config =
                    CausalPassbandConfig::new(high_pass_hz, low_pass_hz, 100_000_000, 8, 4_096)?;
                match CausalResponseCorrectionDesign::for_response_with_profile(
                    config,
                    sample_rate_hz,
                    anchor_frequency_hz,
                    response,
                    profile,
                ) {
                    Ok(design) => Outcome::Designed {
                        schema_version: "eew.bounded-response-design-report/1",
                        canonical_source,
                        observation_time_utc,
                        stationxml_snapshot_sha256: snapshot.raw_sha256(),
                        metadata_epoch_sha256: epoch.epoch_sha256(),
                        response_sha256,
                        design: Box::new(design),
                    },
                    Err(reason) => Outcome::Rejected {
                        schema_version: "eew.bounded-response-design-report/1",
                        canonical_source,
                        observation_time_utc,
                        reason: ReportRejection::ResponseCorrection { detail: reason },
                    },
                }
            }
            _ => Outcome::Rejected {
                schema_version: "eew.bounded-response-design-report/1",
                canonical_source,
                observation_time_utc,
                reason: ReportRejection::EpochMissingCompleteResponse,
            },
        }
    } else {
        Outcome::Rejected {
            schema_version: "eew.bounded-response-design-report/1",
            canonical_source,
            observation_time_utc,
            reason: ReportRejection::NoCoveringEpoch,
        }
    };
    println!("{}", serde_json::to_string_pretty(&outcome)?);
    Ok(match outcome {
        Outcome::Designed { .. } => ExitCode::SUCCESS,
        Outcome::Rejected { .. } => ExitCode::FAILURE,
    })
}

fn parse_required<T>(value: Option<String>, name: &str) -> Result<T, Box<dyn Error>>
where
    T: std::str::FromStr,
    T::Err: Error + 'static,
{
    value
        .ok_or_else(|| format!("missing {name}; {}", usage()))?
        .parse()
        .map_err(Into::into)
}

const fn usage() -> &'static str {
    "usage: bounded_response_design_report <stationxml-path> <canonical-source> \
     <observation-unix-nanos> <sample-rate-hz> <high-pass-hz> <low-pass-hz> \
     [--nyquist-regularized-v6]"
}
