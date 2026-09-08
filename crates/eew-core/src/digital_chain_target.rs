//! Exact waveform-time to StationXML-epoch binding for digital-chain evidence.
//!
//! A response measurement is meaningful only for the metadata epoch that
//! covers the waveform being evaluated. This module makes that join explicit,
//! rejects zero or multiple covering epochs across supplied snapshots, checks
//! the waveform/metadata rate, and retains the selected snapshot, epoch, and
//! response hashes beside the full digital-chain profile.

use eew_domain::UtcTimestamp;
use eew_ingest::{
    AdmittedChannelEpoch, AdmittedResponseTransferFunction, AdmittedStationXmlSnapshot,
    ResponsePoleZeroTransferFunction,
};
use serde::Serialize;

use crate::{
    DigitalChainProfile, DigitalChainRejection, DigitalChainTolerances,
    MAX_SAMPLE_RATE_RELATIVE_ERROR, assess_digital_chain, normalization::sample_rates_match,
};

pub const EPOCH_BOUND_DIGITAL_CHAIN_ASSESSMENT_SCHEMA: &str =
    "eew.epoch-bound-digital-chain-assessment/1";

/// Exact waveform identity and numerical band requested by an evidence run.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DigitalChainTarget {
    pub canonical_source: String,
    pub observation_time_utc: UtcTimestamp,
    pub waveform_sample_rate_hz: f64,
    pub passband_low_hz: f64,
    pub passband_high_hz: f64,
}

/// A profile bound to the one metadata epoch that covers the target waveform.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EpochBoundDigitalChainAssessment {
    pub schema_version: &'static str,
    pub canonical_source: String,
    pub observation_time_unix_nanos: i64,
    pub waveform_sample_rate_hz: f64,
    pub metadata_sample_rate_hz: f64,
    pub sample_rate_maximum_relative_error: f64,
    pub metadata_epoch_start_unix_nanos: eew_domain::MetadataEpochTimestamp,
    pub metadata_epoch_end_unix_nanos: Option<eew_domain::MetadataEpochTimestamp>,
    pub metadata_provider: String,
    pub metadata_endpoint: String,
    pub metadata_transport_session: String,
    pub metadata_retrieved_at_unix_nanos: i64,
    pub metadata_source_url: String,
    pub stationxml_snapshot_sha256: String,
    pub metadata_epoch_sha256: String,
    pub decoded_response_sha256: String,
    pub retained_response_model_sha256: String,
    pub response_schema_version: &'static str,
    pub response_parser_identity: &'static str,
    pub shaped_stage_number: u32,
    pub profile: DigitalChainProfile,
}

/// Why the target could not be bound to exactly one usable response.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "rejection", rename_all = "snake_case")]
pub enum DigitalChainTargetRejection {
    InvalidCanonicalSource,
    InvalidWaveformSampleRate {
        observed_hz: f64,
    },
    SourceAbsent {
        canonical_source: String,
    },
    NoCoveringEpoch {
        canonical_source: String,
        observation_time_unix_nanos: i64,
    },
    AmbiguousCoveringEpoch {
        canonical_source: String,
        observation_time_unix_nanos: i64,
        matching_epochs: usize,
    },
    SampleRateMismatch {
        waveform_hz: f64,
        metadata_hz: f64,
        maximum_relative_error: f64,
    },
    MissingResponse,
    MissingSensitivityFrequency,
    SnapshotHashInvariant,
    ResponseHashInvariant,
    MissingShapedStage,
    AmbiguousShapedStage {
        matching_stages: usize,
    },
    Measurement {
        detail: DigitalChainRejection,
    },
}

/// Binds one waveform target to exactly one metadata epoch and assesses its chain.
///
/// Multiple snapshots are accepted so refresh overlap is observable rather than
/// resolved by input order. Exactly one covering epoch must exist across the
/// entire slice.
///
/// # Errors
///
/// Returns a structured join, lineage, family, or numerical measurement failure.
pub fn assess_epoch_bound_digital_chain(
    snapshots: &[&AdmittedStationXmlSnapshot],
    target: &DigitalChainTarget,
    tolerances: DigitalChainTolerances,
) -> Result<EpochBoundDigitalChainAssessment, DigitalChainTargetRejection> {
    if target.canonical_source.is_empty()
        || target.canonical_source.trim() != target.canonical_source
    {
        return Err(DigitalChainTargetRejection::InvalidCanonicalSource);
    }
    if !target.waveform_sample_rate_hz.is_finite() || target.waveform_sample_rate_hz <= 0.0 {
        return Err(DigitalChainTargetRejection::InvalidWaveformSampleRate {
            observed_hz: target.waveform_sample_rate_hz,
        });
    }

    let mut source_epochs = 0_usize;
    let mut covering_epochs = 0_usize;
    let mut selected = None;
    for snapshot in snapshots {
        for epoch in snapshot
            .catalog()
            .epochs_for_source(&target.canonical_source)
        {
            source_epochs = source_epochs.saturating_add(1);
            if epoch_covers(epoch, target.observation_time_utc) {
                covering_epochs = covering_epochs.saturating_add(1);
                selected.get_or_insert((*snapshot, epoch));
            }
        }
    }
    if source_epochs == 0 {
        return Err(DigitalChainTargetRejection::SourceAbsent {
            canonical_source: target.canonical_source.clone(),
        });
    }
    if covering_epochs == 0 {
        return Err(DigitalChainTargetRejection::NoCoveringEpoch {
            canonical_source: target.canonical_source.clone(),
            observation_time_unix_nanos: target.observation_time_utc.unix_nanos(),
        });
    }
    if covering_epochs != 1 {
        return Err(DigitalChainTargetRejection::AmbiguousCoveringEpoch {
            canonical_source: target.canonical_source.clone(),
            observation_time_unix_nanos: target.observation_time_utc.unix_nanos(),
            matching_epochs: covering_epochs,
        });
    }
    let (snapshot, epoch) =
        selected.ok_or(DigitalChainTargetRejection::AmbiguousCoveringEpoch {
            canonical_source: target.canonical_source.clone(),
            observation_time_unix_nanos: target.observation_time_utc.unix_nanos(),
            matching_epochs: 0,
        })?;
    if !sample_rates_match(target.waveform_sample_rate_hz, epoch.sample_rate_hz()) {
        return Err(DigitalChainTargetRejection::SampleRateMismatch {
            waveform_hz: target.waveform_sample_rate_hz,
            metadata_hz: epoch.sample_rate_hz(),
            maximum_relative_error: MAX_SAMPLE_RATE_RELATIVE_ERROR,
        });
    }
    let response = epoch
        .instrument_response()
        .ok_or(DigitalChainTargetRejection::MissingResponse)?;
    let anchor_frequency_hz = epoch
        .sensitivity_frequency_hz()
        .ok_or(DigitalChainTargetRejection::MissingSensitivityFrequency)?;
    if snapshot.raw_sha256() != epoch.snapshot_sha256()
        || snapshot.raw_sha256() != response.snapshot_sha256()
    {
        return Err(DigitalChainTargetRejection::SnapshotHashInvariant);
    }
    if epoch.response_sha256() != Some(response.decoded_response_sha256()) {
        return Err(DigitalChainTargetRejection::ResponseHashInvariant);
    }

    let shaped_stages: Vec<_> = response
        .stages()
        .iter()
        .filter(|stage| {
            matches!(
                stage.transfer_function(),
                AdmittedResponseTransferFunction::PolesZeros {
                    transfer_function_type,
                    zeros,
                    poles,
                    ..
                } if *transfer_function_type
                    != ResponsePoleZeroTransferFunction::DigitalZTransform
                    && (!zeros.is_empty() || !poles.is_empty())
            )
        })
        .collect();
    let shaped_stage = match shaped_stages.as_slice() {
        [] => return Err(DigitalChainTargetRejection::MissingShapedStage),
        [stage] => *stage,
        stages => {
            return Err(DigitalChainTargetRejection::AmbiguousShapedStage {
                matching_stages: stages.len(),
            });
        }
    };
    let profile = assess_digital_chain(
        response,
        shaped_stage.number(),
        target.waveform_sample_rate_hz,
        target.passband_low_hz,
        target.passband_high_hz,
        anchor_frequency_hz,
        tolerances,
    )
    .map_err(|detail| DigitalChainTargetRejection::Measurement { detail })?;

    Ok(EpochBoundDigitalChainAssessment {
        schema_version: if snapshot.admission_conventions().is_some() {
            "eew.epoch-bound-digital-chain-assessment/2"
        } else {
            EPOCH_BOUND_DIGITAL_CHAIN_ASSESSMENT_SCHEMA
        },
        canonical_source: target.canonical_source.clone(),
        observation_time_unix_nanos: target.observation_time_utc.unix_nanos(),
        waveform_sample_rate_hz: target.waveform_sample_rate_hz,
        metadata_sample_rate_hz: epoch.sample_rate_hz(),
        sample_rate_maximum_relative_error: MAX_SAMPLE_RATE_RELATIVE_ERROR,
        metadata_epoch_start_unix_nanos: epoch.start_utc(),
        metadata_epoch_end_unix_nanos: epoch.end_utc(),
        metadata_provider: snapshot.provenance().provider().as_str().to_owned(),
        metadata_endpoint: snapshot.provenance().endpoint().as_str().to_owned(),
        metadata_transport_session: snapshot.provenance().session().as_str().to_owned(),
        metadata_retrieved_at_unix_nanos: snapshot.provenance().retrieved_at().utc().unix_nanos(),
        metadata_source_url: snapshot.provenance().source_url().to_owned(),
        stationxml_snapshot_sha256: snapshot.raw_sha256().to_hex(),
        metadata_epoch_sha256: epoch.epoch_sha256().to_hex(),
        decoded_response_sha256: response.decoded_response_sha256().to_hex(),
        retained_response_model_sha256: response.retained_model_sha256().to_hex(),
        response_schema_version: response.schema_version(),
        response_parser_identity: response.parser_identity(),
        shaped_stage_number: shaped_stage.number(),
        profile,
    })
}

fn epoch_covers(epoch: &AdmittedChannelEpoch, at: UtcTimestamp) -> bool {
    epoch.start_utc() <= at && epoch.end_utc().is_none_or(|end| at < end)
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use eew_domain::{
        EndpointId, ProviderId, ServerReceiptTimestamp, TransportSessionId, UtcTimestamp,
    };
    use eew_ingest::{
        AdmittedStationXmlSnapshot, ResponseCoefficientTransferFunction, StationXmlLimits,
        StationXmlSnapshotProvenance, admit_stationxml,
    };

    use super::{
        DigitalChainTarget, DigitalChainTargetRejection, assess_epoch_bound_digital_chain,
    };
    use crate::{DigitalChainRejection, DigitalChainTolerances, DigitalChainVerdict};

    const SOURCE: &str = "FDSN:XX_TEST_00_H_H_Z";
    const BEFORE_BOUNDARY: i64 = 1_780_272_000_000_000_000;
    const BOUNDARY: i64 = 1_798_761_600_000_000_000;

    fn provenance() -> Result<StationXmlSnapshotProvenance, Box<dyn Error>> {
        Ok(StationXmlSnapshotProvenance::new(
            ProviderId::new("test-provider")?,
            EndpointId::new("TEST:stationxml")?,
            TransportSessionId::new("digital-chain-target-test")?,
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(BOUNDARY)?),
            "https://example.invalid/stationxml",
        )?)
    }

    fn response(digital_stages: &str) -> String {
        format!(
            r#"<Response>
          <InstrumentSensitivity><Value>2000</Value><Frequency>1</Frequency>
            <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
          </InstrumentSensitivity>
          <Stage number="1"><PolesZeros>
            <InputUnits><Name>M/S</Name></InputUnits><OutputUnits><Name>V</Name></OutputUnits>
            <PzTransferFunctionType>LAPLACE (RADIANS/SECOND)</PzTransferFunctionType>
            <NormalizationFactor>1</NormalizationFactor><NormalizationFrequency>1</NormalizationFrequency>
            <Zero number="0"><Real>0</Real><Imaginary>0</Imaginary></Zero>
            <Pole number="0"><Real>-1</Real><Imaginary>1</Imaginary></Pole>
            <Pole number="1"><Real>-1</Real><Imaginary>-1</Imaginary></Pole>
          </PolesZeros><StageGain><Value>2</Value><Frequency>1</Frequency></StageGain></Stage>
          {digital_stages}
        </Response>"#
        )
    }

    fn channel(start: &str, end: &str, digital_stages: &str) -> String {
        let response = response(digital_stages);
        format!(
            r#"<Channel code="HHZ" locationCode="00" startDate="{start}" endDate="{end}">
          <Latitude>1</Latitude><Longitude>2</Longitude><Elevation>3</Elevation><Depth>0</Depth>
          <Azimuth>0</Azimuth><Dip>-90</Dip><Type>CONTINUOUS</Type><SampleRate>100</SampleRate>
          {response}
        </Channel>"#
        )
    }

    fn snapshot(
        digital_stages: &str,
        adjacent_epochs: bool,
    ) -> Result<AdmittedStationXmlSnapshot, Box<dyn Error>> {
        let channels = if adjacent_epochs {
            format!(
                "{}{}",
                channel(
                    "2026-01-01T00:00:00Z",
                    "2027-01-01T00:00:00Z",
                    digital_stages
                ),
                channel(
                    "2027-01-01T00:00:00Z",
                    "2028-01-01T00:00:00Z",
                    digital_stages
                )
            )
        } else {
            channel(
                "2026-01-01T00:00:00Z",
                "2028-01-01T00:00:00Z",
                digital_stages,
            )
        };
        let document = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<FDSNStationXML xmlns="http://www.fdsn.org/xml/station/1" schemaVersion="1.2">
  <Source>eew-test</Source><Created>2026-01-01T00:00:00Z</Created>
  <Network code="XX" startDate="2020-01-01T00:00:00Z"><Station code="TEST" startDate="2020-01-01T00:00:00Z">
    <Latitude>1</Latitude><Longitude>2</Longitude><Elevation>3</Elevation><Site><Name>Test</Name></Site>
    {channels}
  </Station></Network>
</FDSNStationXML>"#
        );
        Ok(admit_stationxml(
            document.as_bytes(),
            provenance()?,
            StationXmlLimits::default(),
        )?)
    }

    fn unity_stage() -> &'static str {
        r#"<Stage number="2"><Coefficients>
          <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
          <CfTransferFunctionType>DIGITAL</CfTransferFunctionType><Numerator>1</Numerator>
        </Coefficients><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0</Delay><Correction>0</Correction></Decimation>
        <StageGain><Value>1000</Value><Frequency>1</Frequency></StageGain></Stage>"#
    }

    fn target(at: i64) -> Result<DigitalChainTarget, Box<dyn Error>> {
        Ok(DigitalChainTarget {
            canonical_source: SOURCE.to_owned(),
            observation_time_utc: UtcTimestamp::from_unix_nanos(at)?,
            waveform_sample_rate_hz: 100.0,
            passband_low_hz: 0.5,
            passband_high_hz: 20.0,
        })
    }

    #[test]
    fn exact_epoch_boundary_is_selected_and_all_lineage_hashes_are_retained()
    -> Result<(), Box<dyn Error>> {
        let snapshot = snapshot(unity_stage(), true)?;
        let assessment = assess_epoch_bound_digital_chain(
            &[&snapshot],
            &target(BOUNDARY)?,
            DigitalChainTolerances::frozen(),
        )
        .map_err(|error| format!("{error:?}"))?;
        assert_eq!(
            assessment.metadata_epoch_start_unix_nanos.unix_nanos(),
            i128::from(BOUNDARY)
        );
        assert_eq!(assessment.stationxml_snapshot_sha256.len(), 64);
        assert_eq!(assessment.metadata_epoch_sha256.len(), 64);
        assert_eq!(assessment.decoded_response_sha256.len(), 64);
        assert_eq!(assessment.retained_response_model_sha256.len(), 64);
        assert_eq!(
            assessment.profile.verdict,
            DigitalChainVerdict::PassbandEquivalent
        );
        let repeated = assess_epoch_bound_digital_chain(
            &[&snapshot],
            &target(BOUNDARY)?,
            DigitalChainTolerances::frozen(),
        )
        .map_err(|error| format!("{error:?}"))?;
        assert_eq!(
            serde_json::to_vec(&assessment)?,
            serde_json::to_vec(&repeated)?,
            "the same exact target must produce identical machine-report bytes"
        );
        Ok(())
    }

    #[test]
    fn missing_noncovering_ambiguous_and_rate_mismatched_joins_fail_closed()
    -> Result<(), Box<dyn Error>> {
        let snapshot = snapshot(unity_stage(), false)?;
        let mut absent = target(BEFORE_BOUNDARY)?;
        absent.canonical_source = "FDSN:XX_ABSENT_00_H_H_Z".to_owned();
        assert!(matches!(
            assess_epoch_bound_digital_chain(
                &[&snapshot],
                &absent,
                DigitalChainTolerances::frozen()
            ),
            Err(DigitalChainTargetRejection::SourceAbsent { .. })
        ));

        let outside = target(UtcTimestamp::from_unix_nanos(1)?.unix_nanos())?;
        assert!(matches!(
            assess_epoch_bound_digital_chain(
                &[&snapshot],
                &outside,
                DigitalChainTolerances::frozen()
            ),
            Err(DigitalChainTargetRejection::NoCoveringEpoch { .. })
        ));
        assert!(matches!(
            assess_epoch_bound_digital_chain(
                &[&snapshot, &snapshot],
                &target(BEFORE_BOUNDARY)?,
                DigitalChainTolerances::frozen()
            ),
            Err(DigitalChainTargetRejection::AmbiguousCoveringEpoch {
                matching_epochs: 2,
                ..
            })
        ));

        let mut wrong_rate = target(BEFORE_BOUNDARY)?;
        wrong_rate.waveform_sample_rate_hz = 99.0;
        assert!(matches!(
            assess_epoch_bound_digital_chain(
                &[&snapshot],
                &wrong_rate,
                DigitalChainTolerances::frozen()
            ),
            Err(DigitalChainTargetRejection::SampleRateMismatch { .. })
        ));
        Ok(())
    }

    #[test]
    fn nonempty_analog_coefficients_are_never_evaluated_as_a_z_transform()
    -> Result<(), Box<dyn Error>> {
        let analog = r#"<Stage number="2"><Coefficients>
          <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
          <CfTransferFunctionType>ANALOG (RADIANS/SECOND)</CfTransferFunctionType><Numerator>1</Numerator>
        </Coefficients><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0</Delay><Correction>0</Correction></Decimation>
        <StageGain><Value>1000</Value><Frequency>1</Frequency></StageGain></Stage>"#;
        let snapshot = snapshot(analog, false)?;
        assert!(matches!(
            assess_epoch_bound_digital_chain(
                &[&snapshot],
                &target(BEFORE_BOUNDARY)?,
                DigitalChainTolerances::frozen()
            ),
            Err(DigitalChainTargetRejection::Measurement {
                detail: DigitalChainRejection::UnsupportedCoefficientTransferFunction {
                    observed: ResponseCoefficientTransferFunction::AnalogRadiansPerSecond,
                    ..
                }
            })
        ));
        let invalid_tolerances = DigitalChainTolerances {
            maximum_magnitude_deviation: f64::INFINITY,
            ..DigitalChainTolerances::frozen()
        };
        assert!(matches!(
            assess_epoch_bound_digital_chain(
                &[&snapshot],
                &target(BEFORE_BOUNDARY)?,
                invalid_tolerances
            ),
            Err(DigitalChainTargetRejection::Measurement {
                detail: DigitalChainRejection::InvalidFloatingTolerance { .. }
            })
        ));
        Ok(())
    }

    #[test]
    fn opposite_per_stage_delay_errors_cannot_cancel() -> Result<(), Box<dyn Error>> {
        let delayed_stages = r#"<Stage number="2"><Coefficients>
          <InputUnits><Name>V</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
          <CfTransferFunctionType>DIGITAL</CfTransferFunctionType><Numerator>0</Numerator><Numerator>1</Numerator>
        </Coefficients><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0.02</Delay><Correction>0.02</Correction></Decimation>
        <StageGain><Value>1000</Value><Frequency>1</Frequency></StageGain></Stage>
        <Stage number="3"><Coefficients>
          <InputUnits><Name>COUNTS</Name></InputUnits><OutputUnits><Name>COUNTS</Name></OutputUnits>
          <CfTransferFunctionType>DIGITAL</CfTransferFunctionType><Numerator>0</Numerator><Numerator>1</Numerator>
        </Coefficients><Decimation><InputSampleRate>100</InputSampleRate><Factor>1</Factor><Offset>0</Offset><Delay>0</Delay><Correction>0</Correction></Decimation>
        <StageGain><Value>1</Value><Frequency>1</Frequency></StageGain></Stage>"#;
        let snapshot = snapshot(delayed_stages, false)?;
        let assessment = assess_epoch_bound_digital_chain(
            &[&snapshot],
            &target(BEFORE_BOUNDARY)?,
            DigitalChainTolerances::frozen(),
        )
        .map_err(|error| format!("{error:?}"))?;
        assert!(assessment.profile.residual_delay_seconds.abs() <= 1.0e-12);
        let rejected_stages: Vec<_> = assessment
            .profile
            .rejections
            .iter()
            .filter_map(|rejection| match rejection {
                DigitalChainRejection::DeclaredDelayDisagrees { stage_number, .. } => {
                    Some(*stage_number)
                }
                _ => None,
            })
            .collect();
        assert_eq!(rejected_stages, [2, 3]);
        assert_eq!(assessment.profile.verdict, DigitalChainVerdict::Rejected);
        Ok(())
    }

    #[test]
    fn nonfinite_and_nyquist_measurement_inputs_are_rejected() -> Result<(), Box<dyn Error>> {
        let snapshot = snapshot(unity_stage(), false)?;
        let mut nonfinite = target(BEFORE_BOUNDARY)?;
        nonfinite.passband_low_hz = f64::NAN;
        assert!(matches!(
            assess_epoch_bound_digital_chain(
                &[&snapshot],
                &nonfinite,
                DigitalChainTolerances::frozen()
            ),
            Err(DigitalChainTargetRejection::Measurement {
                detail: DigitalChainRejection::InvalidMeasurementInput { .. }
            })
        ));
        let mut nyquist = target(BEFORE_BOUNDARY)?;
        nyquist.passband_high_hz = 50.0;
        assert!(matches!(
            assess_epoch_bound_digital_chain(
                &[&snapshot],
                &nyquist,
                DigitalChainTolerances::frozen()
            ),
            Err(DigitalChainTargetRejection::Measurement {
                detail: DigitalChainRejection::PassbandAtOrAboveNyquist { .. }
            })
        ));
        Ok(())
    }
}
