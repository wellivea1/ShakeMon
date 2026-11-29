use std::error::Error;

use eew_domain::ContentHash;
use eew_ingest::{StationXmlAdmissionProfile, StationXmlLimits, admit_stationxml};
use sha2::{Digest, Sha256};

use super::provenance;
use crate::{
    CausalPassbandConfig, CausalResponseCorrectionAnalyzer, PdrResponseCoefficients,
    ResponseCorrectionImplementation, ResponseCorrectionProfile,
    ResponseCorrectionUnavailableReason, ResponseDesignPreparation, ResponsePreparationCache,
};

fn read_retained(name: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    Ok(std::fs::read(
        std::env::var_os(name).ok_or_else(|| format!("set {name}"))?,
    )?)
}

#[test]
#[ignore = "requires exact retained PDR StationXML, SOS and FIR artifacts"]
fn pdr_fixed_prepares_only_with_verified_coefficients_and_exact_epoch() -> Result<(), Box<dyn Error>>
{
    let xml = read_retained("EEW_PDR_FIXED_STATIONXML")?;
    let original_sos = read_retained("EEW_PDR_FIXED_SOS")?;
    let original_fir = read_retained("EEW_PDR_FIXED_FIR")?;
    let metadata_provenance =
        provenance()?.with_admission_profile(StationXmlAdmissionProfile::ProviderAsciiLatin1V6);
    let snapshot = admit_stationxml(&xml, metadata_provenance, StationXmlLimits::default())?;
    let config = CausalPassbandConfig::new(0.5, 20.0, 1_000_000, 8, 4096)?;
    let profile = ResponseCorrectionProfile::PdrFixedDevelopment;
    let mut missing = CausalResponseCorrectionAnalyzer::with_profile(config, profile);
    let mut loaded = CausalResponseCorrectionAnalyzer::with_profile(config, profile);
    loaded.set_pdr_response_coefficients(PdrResponseCoefficients::from_original_bytes(
        &original_sos,
        &original_fir,
    )?);
    let mut cache = ResponsePreparationCache::new(1);
    for component in ["E", "N", "Z"] {
        let source = format!("FDSN:CI_PDR__H_H_{component}");
        let epoch = snapshot
            .catalog()
            .epochs()
            .iter()
            .find(|epoch| epoch.source().canonical() == source)
            .ok_or("registered PDR epoch missing")?;
        assert_eq!(
            missing.prepare_epoch_with_cache(epoch, &mut cache)?,
            ResponseDesignPreparation::Unavailable(
                ResponseCorrectionUnavailableReason::MissingPdrFixedResponseCoefficients
            )
        );
        assert_eq!(
            loaded.prepare_epoch_with_cache(epoch, &mut cache)?,
            ResponseDesignPreparation::Ready
        );
    }
    assert_eq!(missing.statistics().design_derivations, 0);
    assert_eq!(loaded.statistics().design_derivations, 1);
    assert_eq!(cache.reused_designs(), 2);

    let expected_sos_sha256 = ContentHash::from_bytes(Sha256::digest(&original_sos).into());
    let expected_fir_sha256 = ContentHash::from_bytes(Sha256::digest(&original_fir).into());
    for retained in loaded.design_results.values() {
        let design = retained
            .result
            .as_ref()
            .map_err(|reason| format!("{reason:?}"))?;
        let ResponseCorrectionImplementation::PdrFixed { design: fixed } = &design.implementation
        else {
            return Err("expected the fixed design".into());
        };
        assert_eq!(design.lookahead_samples, 0);
        assert_eq!(design.minimum_startup_samples, 3_000);
        assert!((design.known_residual_delay_seconds - 0.023_13).abs() < 1e-15);
        assert!(fixed.validation.maximum_magnitude_error < 0.01);
        assert!(fixed.validation.delay_spread_seconds < 0.000_25);
        assert_eq!(fixed.original_sos_sha256, expected_sos_sha256);
        assert_eq!(fixed.original_residual_fir_sha256, expected_fir_sha256);
        assert_eq!(
            fixed.coefficient_sha256.to_hex(),
            "7d6e4b92c503a6052cdad59ea36b7928519cc02db54651cd0b56b816f0140b9e",
        );
        let implementation = serde_json::to_value(&design.implementation)?;
        let serialized = &implementation["design"];
        assert!(serialized.get("original_sos_sha256").is_some());
        assert!(serialized.get("original_residual_fir_sha256").is_some());
        assert!(serialized.get("coefficient_sha256").is_some());
        assert!(serialized.get("coefficients").is_none());
        assert!(serialized.get("selected_ridge").is_none());
    }
    Ok(())
}
