use std::error::Error;

use eew_core::{ConfigValidationContext, ValidatedConfig, ValidatedLiveStationXmlActivation};
use tempfile::TempDir;

const EXAMPLE: &str = include_str!("../../../config/development_capture.example.toml");
const METADATA: &str = r#"
[live_stationxml]
enabled = true
[live_stationxml.development]
host = "metadata.invalid"
provider_id = "test-metadata"
rights_reference = "authored fixture metadata"
refresh_interval_millis = 10000
stale_after_millis = 20000
maximum_attempts = 2
maximum_document_bytes = 65536
request_timeout_millis = 2000
"#;

#[test]
fn metadata_profile_derives_exact_sources_without_io_and_rejects_ambiguous_activation()
-> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let context = ConfigValidationContext::new(None, directory.path().to_path_buf());
    let text = EXAMPLE
        .replace("enabled = false\nid", "enabled = true\nid")
        .replace("[live_stationxml]\nenabled = false", METADATA);
    let config = ValidatedConfig::from_toml_bytes(text.as_bytes(), &context)?;
    let ValidatedLiveStationXmlActivation::Development(profile) = config.live_stationxml() else {
        return Err("missing metadata profile".into());
    };
    assert_eq!(
        profile.registry().required_sources(),
        &["FDSN:FR_ABJF_00_H_H_Z"]
    );
    assert!(profile.profile().source_url().contains(
        "network=FR&station=ABJF&location=00&channel=HHZ&level=response&includerestricted=false"
    ));
    assert_eq!(profile.maximum_attempts(), 2);
    let current_identity = profile
        .profile()
        .clone()
        .with_admission_profile(eew_ingest::StationXmlAdmissionProfile::ProviderV4)?;
    let previous_identity = profile
        .profile()
        .clone()
        .with_admission_profile(eew_ingest::StationXmlAdmissionProfile::ProviderV3)?;
    assert_eq!(
        profile.profile().profile_identity_sha256(),
        current_identity.profile_identity_sha256()
    );
    assert_ne!(
        profile.profile().profile_identity_sha256(),
        previous_identity.profile_identity_sha256()
    );
    assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
    for invalid in [
        text.replace("schema_version = 4", "schema_version = 3"),
        text.replace("schema_version = 4", "schema_version = 2"),
        text.replace("enabled = true\nid", "enabled = false\nid"),
        text.replace(
            "[live_stationxml]\nenabled = true",
            "[live_stationxml]\nenabled = false",
        ),
        text.replace("maximum_attempts = 2", "maximum_attempts = 5"),
        text.replace(
            "maximum_document_bytes = 65536",
            "maximum_document_bytes = 1048577",
        ),
        text.replace(
            "request_timeout_millis = 2000",
            "request_timeout_millis = 20001",
        ),
        text.replace(
            "refresh_interval_millis = 10000",
            "refresh_interval_millis = 9999",
        ),
        text.replace("stale_after_millis = 20000", "stale_after_millis = 9000"),
        text.replace("metadata.invalid", "metadata.invalid:443/private"),
        text.replace("authored fixture metadata", " "),
        text.replace("00HHZ.D", "00HH?.D"),
    ] {
        assert!(
            ValidatedConfig::from_toml_bytes(invalid.as_bytes(), &context).is_err(),
            "{invalid}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn raw_cli_owner_refuses_metadata_configuration_before_creating_a_run()
-> Result<(), Box<dyn Error>> {
    let directory = TempDir::new()?;
    let text = EXAMPLE
        .replace("enabled = false\nid", "enabled = true\nid")
        .replace("experimental-eew/development-run", "run")
        .replace("[live_stationxml]\nenabled = false", METADATA);
    let config = ValidatedConfig::from_toml_bytes(
        text.as_bytes(),
        &ConfigValidationContext::new(None, directory.path().to_path_buf()),
    )?;
    let (_stop, receiver) = tokio::sync::watch::channel(false);
    assert!(
        eew_core::run_development_capture(&config, &eew_core::SystemClock::new(), receiver)
            .await
            .is_err()
    );
    assert!(!directory.path().join("run").exists());
    Ok(())
}
