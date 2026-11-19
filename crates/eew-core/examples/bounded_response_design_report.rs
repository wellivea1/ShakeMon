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
        #[serde(skip_serializing_if = "Option::is_none")]
        correction_profile_identity: Option<&'static str>,
        canonical_source: String,
        observation_time_utc: UtcTimestamp,
        stationxml_snapshot_sha256: eew_domain::ContentHash,
        metadata_epoch_sha256: eew_domain::ContentHash,
        response_sha256: eew_domain::ContentHash,
        design: Box<CausalResponseCorrectionDesign>,
    },
    Rejected {
        schema_version: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        correction_profile_identity: Option<&'static str>,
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
    let outcome = report(std::env::args().skip(1))?;
    println!("{}", serde_json::to_string_pretty(&outcome)?);
    Ok(match outcome {
        Outcome::Designed { .. } => ExitCode::SUCCESS,
        Outcome::Rejected { .. } => ExitCode::FAILURE,
    })
}

fn report(arguments: impl Iterator<Item = String>) -> Result<Outcome, Box<dyn Error>> {
    let mut arguments = arguments.peekable();
    let path = arguments.next().ok_or_else(usage)?;
    let canonical_source = arguments.next().ok_or_else(usage)?;
    let observation_unix_nanos = parse_required::<i64>(arguments.next(), "observation")?;
    let sample_rate_hz = parse_required::<f64>(arguments.next(), "sample-rate")?;
    let high_pass_hz = parse_required::<f64>(arguments.next(), "high-pass")?;
    let low_pass_hz = parse_required::<f64>(arguments.next(), "low-pass")?;
    let profile = match arguments.peek().map(String::as_str) {
        Some("--compensated-anchor-v5") => {
            arguments.next();
            ResponseCorrectionProfile::CompensatedAnchorV5
        }
        Some("--nyquist-regularized-v6") => {
            arguments.next();
            ResponseCorrectionProfile::NyquistRegularizedV6
        }
        _ => ResponseCorrectionProfile::LegacyV3,
    };
    let warmup_nanos = match arguments.next().as_deref() {
        None => 100_000_000,
        Some("--warmup-nanos") => parse_required::<u64>(arguments.next(), "warmup-nanos")?,
        Some(_) => return Err(usage().into()),
    };
    if arguments.next().is_some() {
        return Err(usage().into());
    }
    let (schema_version, correction_profile_identity) =
        if profile == ResponseCorrectionProfile::LegacyV3 {
            ("eew.bounded-response-design-report/1", None)
        } else {
            (
                "eew.bounded-response-design-report/2",
                Some(profile.identity()),
            )
        };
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
                    CausalPassbandConfig::new(high_pass_hz, low_pass_hz, warmup_nanos, 8, 4_096)?;
                match CausalResponseCorrectionDesign::for_response_with_profile(
                    config,
                    sample_rate_hz,
                    anchor_frequency_hz,
                    response,
                    profile,
                ) {
                    Ok(design) => Outcome::Designed {
                        schema_version,
                        correction_profile_identity,
                        canonical_source,
                        observation_time_utc,
                        stationxml_snapshot_sha256: snapshot.raw_sha256(),
                        metadata_epoch_sha256: epoch.epoch_sha256(),
                        response_sha256,
                        design: Box::new(design),
                    },
                    Err(reason) => Outcome::Rejected {
                        schema_version,
                        correction_profile_identity,
                        canonical_source,
                        observation_time_utc,
                        reason: ReportRejection::ResponseCorrection { detail: reason },
                    },
                }
            }
            _ => Outcome::Rejected {
                schema_version,
                correction_profile_identity,
                canonical_source,
                observation_time_utc,
                reason: ReportRejection::EpochMissingCompleteResponse,
            },
        }
    } else {
        Outcome::Rejected {
            schema_version,
            correction_profile_identity,
            canonical_source,
            observation_time_utc,
            reason: ReportRejection::NoCoveringEpoch,
        }
    };
    Ok(outcome)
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
     [--compensated-anchor-v5 | --nyquist-regularized-v6] [--warmup-nanos <nanos>]"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_profile_is_retained_for_each_metadata_refusal() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("authored.xml");
        let original = include_str!(
            "../../../tests/fixtures/stationxml-xsd-reference/v1/cases/valid_stationxml_1_2.xml"
        );
        let mut without_response = original.to_owned();
        let start = without_response
            .find("<Response>")
            .ok_or("fixture response start")?;
        let end = without_response
            .find("</Response>")
            .ok_or("fixture response end")?
            + "</Response>".len();
        without_response.replace_range(start..end, "");
        for (source, document, expected_reason) in [
            ("FDSN:XF_DIF01_00_H_H_Z", original, "response_correction"),
            ("FDSN:XF_DIF01_00_H_H_N", original, "no_covering_epoch"),
            (
                "FDSN:XF_DIF01_00_H_H_Z",
                without_response.as_str(),
                "epoch_missing_complete_response",
            ),
        ] {
            fs::write(&path, document)?;
            for selection in [
                None,
                Some((
                    "--compensated-anchor-v5",
                    ResponseCorrectionProfile::CompensatedAnchorV5,
                )),
                Some((
                    "--nyquist-regularized-v6",
                    ResponseCorrectionProfile::NyquistRegularizedV6,
                )),
            ] {
                let mut arguments = vec![
                    path.to_str().ok_or("fixture path")?.to_owned(),
                    source.to_owned(),
                    "1786678800000000000".to_owned(),
                    "100".to_owned(),
                    "0.5".to_owned(),
                    "20".to_owned(),
                ];
                if let Some((flag, _)) = selection {
                    arguments.push(flag.to_owned());
                }
                let value = serde_json::to_value(report(arguments.into_iter())?)?;
                assert_eq!(value["outcome"], "rejected");
                assert_eq!(value["reason"]["reason"], expected_reason);
                if let Some((_, profile)) = selection {
                    assert_eq!(
                        value["schema_version"],
                        "eew.bounded-response-design-report/2"
                    );
                    assert_eq!(value["correction_profile_identity"], profile.identity());
                } else {
                    assert_eq!(
                        value["schema_version"],
                        "eew.bounded-response-design-report/1"
                    );
                    assert!(value.get("correction_profile_identity").is_none());
                }
            }
        }
        Ok(())
    }
}
