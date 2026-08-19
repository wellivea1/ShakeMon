//! Reports the measured digital-chain profile for every channel of a snapshot.
//!
//! ADR-0035 admits a response's digital filter chain by measurement rather than
//! by family, and requires the measurement to be retained so the admission can
//! be re-derived. This is the tool that reads it back: point it at a StationXML
//! object and a detector passband, and it prints what each channel's chain
//! measures, against the tolerances the ADR froze.
//!
//! The measurement is taken with the checks opened right up and judged here, so
//! every quantity is reported rather than only the first one to fail. The
//! verdict is the same either way.
//!
//! It reads a path given on the command line and embeds no data of its own, so
//! it stays outside the repository's payload rules.
//!
//! ```text
//! cargo run -p eew-core --example digital_chain_report -- \
//!     <stationxml-path> [high-pass-hz] [low-pass-hz]
//! ```

// A report prints; that is the whole of its job. The workspace ban on printing
// exists to keep library code from writing to a stream its caller owns.
#![allow(clippy::print_stdout, reason = "a report prints to stdout")]

use std::{collections::BTreeSet, error::Error, fs};

use eew_core::{DigitalChainTolerances, measure_digital_chain};
use eew_domain::{
    EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
};
use eew_ingest::{
    AdmittedResponseTransferFunction, StationXmlLimits, StationXmlSnapshotProvenance,
    admit_stationxml,
};

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let Some(path) = arguments.next() else {
        return Err("usage: digital_chain_report <stationxml-path> [hp] [lp]".into());
    };
    let parse = |value: Option<String>, fallback: f64| -> f64 {
        value
            .and_then(|value| value.parse().ok())
            .unwrap_or(fallback)
    };
    let high_pass_hz = parse(arguments.next(), 0.5);
    let low_pass_hz = parse(arguments.next(), 20.0);

    let bytes = fs::read(&path)?;
    let provenance = StationXmlSnapshotProvenance::new(
        ProviderId::new("scedc-pds")?,
        EndpointId::new("ARCHIVE:stationxml")?,
        TransportSessionId::new("digital-chain-report")?,
        ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(1_483_920_000_000_000_000)?),
        "https://scedc-pds.s3.us-west-2.amazonaws.com/FDSNstationXML",
    )?;
    let snapshot = admit_stationxml(&bytes, provenance, StationXmlLimits::default())?;

    let frozen = DigitalChainTolerances::frozen();
    let permissive = DigitalChainTolerances {
        maximum_magnitude_deviation: f64::INFINITY,
        rms_magnitude_deviation: f64::INFINITY,
        residual_delay_nanos: i64::MAX,
        group_delay_variation_nanos: i64::MAX,
    };
    let residual_limit = seconds(frozen.residual_delay_nanos);
    let variation_limit = seconds(frozen.group_delay_variation_nanos);

    println!("passband {high_pass_hz} Hz to {low_pass_hz} Hz");
    println!(
        "frozen tolerances: max {:.3}%  rms {:.3}%  spread {variation_limit} s  \
         residual {residual_limit} s",
        frozen.maximum_magnitude_deviation * 100.0,
        frozen.rms_magnitude_deviation * 100.0,
    );

    let mut seen = BTreeSet::new();
    for epoch in snapshot.catalog().epochs() {
        let Some(response) = epoch.instrument_response() else {
            continue;
        };
        // One line per channel, not per epoch: the chain belongs to the
        // instrument, and repeating it for every epoch buries the answer.
        let label = format!(
            "{} {} Hz",
            epoch.source().canonical(),
            epoch.sample_rate_hz()
        );
        if !seen.insert(label.clone()) {
            continue;
        }

        // The shaped stage is the analogue one the correction removes.
        let shaped = response
            .stages()
            .iter()
            .find(|stage| {
                matches!(
                    stage.transfer_function(),
                    AdmittedResponseTransferFunction::PolesZeros { zeros, poles, .. }
                        if !zeros.is_empty() || !poles.is_empty()
                )
            })
            .map_or(0, |stage| stage.number());

        match measure_digital_chain(
            response,
            shaped,
            epoch.sample_rate_hz(),
            high_pass_hz,
            low_pass_hz,
            epoch.sensitivity_frequency_hz().unwrap_or(1.0),
            permissive,
        ) {
            Ok(profile) => {
                let mark = |value: f64, limit: f64| if value <= limit { "ok" } else { "OVER" };
                let admitted = profile.maximum_magnitude_deviation
                    <= frozen.maximum_magnitude_deviation
                    && profile.rms_magnitude_deviation <= frozen.rms_magnitude_deviation
                    && profile.group_delay_variation_seconds <= variation_limit
                    && profile.residual_delay_seconds.abs() <= residual_limit;
                println!(
                    "{} {label:<28} stages {}  max {:.4}% {:<4}  rms {:.4}% {:<4}  \
                     spread {:.6} s {:<4}  residual {:+.6} s {:<4}",
                    if admitted { "ADMIT " } else { "REFUSE" },
                    profile.stages.len(),
                    profile.maximum_magnitude_deviation * 100.0,
                    mark(
                        profile.maximum_magnitude_deviation,
                        frozen.maximum_magnitude_deviation
                    ),
                    profile.rms_magnitude_deviation * 100.0,
                    mark(
                        profile.rms_magnitude_deviation,
                        frozen.rms_magnitude_deviation
                    ),
                    profile.group_delay_variation_seconds,
                    mark(profile.group_delay_variation_seconds, variation_limit),
                    profile.residual_delay_seconds,
                    mark(profile.residual_delay_seconds.abs(), residual_limit),
                );
                println!(
                    "       {:<28} intrinsic {:.6} s  declared {:.6} s  correction {:.6} s",
                    "",
                    profile.intrinsic_delay_seconds,
                    profile.declared_delay_seconds,
                    profile.declared_correction_seconds,
                );
            }
            Err(rejection) => println!("REFUSE {label:<28} {rejection:?}"),
        }
    }
    Ok(())
}

fn seconds(nanos: i64) -> f64 {
    // The frozen tolerances are small integers; the conversion is exact.
    f64::from(i32::try_from(nanos).unwrap_or(i32::MAX)) / 1e9
}
