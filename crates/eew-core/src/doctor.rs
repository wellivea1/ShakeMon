use std::{io::Write, path::Path};

use serde::Serialize;

use eew_capture::{
    CAPTURE_FORMAT_VERSION, FilesystemCaptureStorage, MANIFEST_FORMAT_VERSION,
    verify_capture_directory,
};

use crate::{
    Clock, RELEASE_STAGE_ID, SystemClock, ValidatedConfig, ValidatedLiveStationXmlActivation,
    prepare_capture_storage_topology,
};

/// Pass/fail state for one local prerequisite.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// The local check passed.
    Pass,
    /// The local check failed and must not look healthy.
    Fail,
}

/// One stable doctor check result.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DoctorCheck {
    /// Stable check identifier.
    pub name: &'static str,
    /// Pass or fail.
    pub status: CheckStatus,
    /// Non-secret explanation.
    pub detail: String,
}

/// Build and format support reported by the local doctor.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct BuildInfo {
    /// Workspace package version.
    pub version: &'static str,
    /// Pinned compiler/toolchain version.
    pub rust_toolchain: &'static str,
    /// Compiled operating-system family.
    pub target_os: &'static str,
    /// Compiled architecture.
    pub target_arch: &'static str,
    /// Supported capture-envelope version.
    pub capture_format_version: u16,
    /// Supported manifest version.
    pub manifest_format_version: u16,
}

/// Versioned machine-readable local prerequisite report.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DoctorReport {
    /// Output schema identifier.
    pub schema_version: &'static str,
    /// Currently authorized release stage.
    pub release_stage: &'static str,
    /// Aggregate pass/fail string.
    pub status: &'static str,
    /// This is an experimental research implementation.
    pub experimental: bool,
    /// A local pass never implies warning capability.
    pub warning_capability: bool,
    /// A local pass never implies scientific qualification.
    pub scientifically_qualified: bool,
    /// Required claim limitation.
    pub qualification: &'static str,
    /// Build/version information.
    pub build: BuildInfo,
    /// Deterministically ordered local checks.
    pub checks: Vec<DoctorCheck>,
}

impl DoctorReport {
    /// Returns true only when every represented local check passed.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.checks
            .iter()
            .all(|check| check.status == CheckStatus::Pass)
    }
}

/// Checks local prerequisites; development checks never create a run directory.
#[must_use]
pub fn run_doctor(config: Result<&ValidatedConfig, String>) -> DoctorReport {
    let mut checks = Vec::new();
    let config = match config {
        Ok(config) => {
            checks.push(pass("configuration", "typed configuration is valid"));
            Some(config)
        }
        Err(message) => {
            checks.push(fail("configuration", message));
            None
        }
    };

    let clock = SystemClock::new();
    match (clock.now(), clock.now()) {
        (Ok(first), Ok(second)) if second.monotonic >= first.monotonic => {
            checks.push(pass(
                "monotonic_clock",
                "process-monotonic readings are available and non-decreasing",
            ));
        }
        (Ok(_), Ok(_)) => checks.push(fail(
            "monotonic_clock",
            "process-monotonic clock moved backwards",
        )),
        (Err(error), _) | (_, Err(error)) => {
            checks.push(fail("monotonic_clock", error.to_string()));
        }
    }

    checks.push(pass(
        "capture_format",
        format!(
            "capture envelope {CAPTURE_FORMAT_VERSION} and manifest {MANIFEST_FORMAT_VERSION} are supported"
        ),
    ));

    if let Some(config) = config {
        if let Some(reserved) = config.reserved_multi_inflight() {
            check_schema_three_storage(reserved.storage_topology(), &mut checks);
        } else if let Some(development) = config.development_capture() {
            let parent_is_valid = development
                .run_directory()
                .parent()
                .and_then(|parent| std::fs::canonicalize(parent).ok())
                .is_some_and(|parent| {
                    parent.is_dir() && crate::find_repository_root(&parent).is_none()
                });
            let unused = matches!(std::fs::symlink_metadata(development.run_directory()), Err(error) if error.kind() == std::io::ErrorKind::NotFound);
            checks.push(if parent_is_valid && unused {
                pass("development_run_directory", "unused run path has an existing parent outside Git; no write probe performed; runtime capacity/writes remain to be checked")
            } else {
                fail("development_run_directory", "requires an unused run path with an existing parent outside Git; no mutation performed")
            });
        } else {
            checks.push(pass(
                "capture_storage_topology",
                "schema-1/2 compatibility mode has no provider execution and does not select the schema-3 topology",
            ));
            check_storage(config.capture_directory(), &mut checks);
        }
        match config.live_stationxml() {
            ValidatedLiveStationXmlActivation::Disabled => checks.push(pass(
                "live_stationxml_activation",
                "provider-backed StationXML execution is disabled by validated configuration",
            )),
            ValidatedLiveStationXmlActivation::Development(_) => checks.push(pass(
                "live_stationxml_activation",
                "bounded development metadata is configured for eewd; validation performs no retrieval or storage mutation",
            )),
        }
    } else {
        checks.push(fail(
            "capture_storage_topology",
            "skipped because configuration is invalid",
        ));
        checks.push(fail(
            "data_directory_writable",
            "skipped because configuration is invalid",
        ));
        checks.push(fail(
            "manifest_verification",
            "skipped because configuration is invalid",
        ));
        checks.push(fail(
            "live_stationxml_activation",
            "skipped because configuration is invalid",
        ));
    }

    checks.push(pass(
        "build_information",
        format!(
            "eew-core {} on {}/{} with pinned Rust 1.97.0",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    ));
    let status = if checks.iter().all(|check| check.status == CheckStatus::Pass) {
        "ok"
    } else {
        "failed"
    };
    DoctorReport {
        schema_version: "eewctl.doctor/3",
        release_stage: RELEASE_STAGE_ID,
        status,
        experimental: true,
        warning_capability: false,
        scientifically_qualified: false,
        qualification: "local software groundwork only; no earthquake detector or warning capability exists",
        build: BuildInfo {
            version: env!("CARGO_PKG_VERSION"),
            rust_toolchain: "1.97.0",
            target_os: std::env::consts::OS,
            target_arch: std::env::consts::ARCH,
            capture_format_version: CAPTURE_FORMAT_VERSION,
            manifest_format_version: MANIFEST_FORMAT_VERSION,
        },
        checks,
    }
}

fn check_schema_three_storage(
    plan: &crate::ValidatedCaptureStorageTopology,
    checks: &mut Vec<DoctorCheck>,
) {
    match prepare_capture_storage_topology(plan) {
        Ok(topology) => {
            checks.push(pass(
                "capture_storage_topology",
                format!(
                    "{} fixed empty raw/ledger topology {:?}; provider contact remained disabled",
                    topology.schema_version(),
                    topology.disposition()
                ),
            ));
            checks.push(pass(
                "data_directory_writable",
                "dedicated schema-3 roots were created or verified with stable identities and no read-only marker; no destructive write probe was used",
            ));
            checks.push(pass(
                "manifest_verification",
                "new-run raw and fixed ledger child roots are empty; no existing object was selected or mutated",
            ));
        }
        Err(error) => {
            checks.push(fail("capture_storage_topology", error.to_string()));
            checks.push(fail(
                "data_directory_writable",
                "schema-3 storage preparation failed before a writable empty topology was established",
            ));
            checks.push(fail(
                "manifest_verification",
                "schema-3 storage preparation requires explicit inspect/recover handling",
            ));
        }
    }
}

fn check_storage(path: &Path, checks: &mut Vec<DoctorCheck>) {
    let storage = match FilesystemCaptureStorage::new(path) {
        Ok(storage) => storage,
        Err(error) => {
            checks.push(fail("data_directory_writable", error.to_string()));
            checks.push(fail(
                "manifest_verification",
                "skipped because the capture directory is unavailable",
            ));
            return;
        }
    };
    match tempfile::Builder::new()
        .prefix(".eew-doctor-")
        .suffix(".tmp")
        .tempfile_in(path)
    {
        Ok(mut probe) => {
            let result = probe
                .write_all(b"eew-doctor-writability-probe")
                .and_then(|()| probe.flush())
                .and_then(|()| probe.as_file().sync_all());
            match result {
                Ok(()) => checks.push(pass(
                    "data_directory_writable",
                    format!(
                        "`{}` accepted a synchronized temporary probe",
                        path.display()
                    ),
                )),
                Err(error) => checks.push(fail("data_directory_writable", error.to_string())),
            }
        }
        Err(error) => checks.push(fail("data_directory_writable", error.to_string())),
    }
    match verify_capture_directory(&storage) {
        Ok(captures) => checks.push(pass(
            "manifest_verification",
            format!(
                "verified {} complete local capture manifest(s)",
                captures.len()
            ),
        )),
        Err(error) => checks.push(fail("manifest_verification", error.to_string())),
    }
}

fn pass(name: &'static str, detail: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        name,
        status: CheckStatus::Pass,
        detail: detail.into(),
    }
}

fn fail(name: &'static str, detail: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        name,
        status: CheckStatus::Fail,
        detail: detail.into(),
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use crate::{ConfigValidationContext, RELEASE_STAGE_ID, ValidatedConfig};

    use super::run_doctor;

    #[test]
    fn report_exposes_authorized_release_stage_even_when_a_check_fails() {
        let report = run_doctor(Err("deliberately invalid test configuration".to_owned()));
        assert_eq!(report.release_stage, RELEASE_STAGE_ID);
        assert!(!report.passed());
        assert!(report.checks.iter().any(|check| {
            check.name == "live_stationxml_activation" && check.status == super::CheckStatus::Fail
        }));
    }

    #[test]
    fn schema_three_doctor_prepares_and_reverifies_only_the_fixed_empty_topology()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempDir::new()?;
        let context = ConfigValidationContext::new(None, temporary.path().join("platform"));
        let config = ValidatedConfig::from_toml_bytes(
            include_bytes!("../../../config/reserved_multi_inflight.example.toml"),
            &context,
        )?;
        for _attempt in 0..2 {
            let report = run_doctor(Ok(&config));
            assert_eq!(report.schema_version, "eewctl.doctor/3");
            assert!(report.passed());
            assert!(report.checks.iter().any(|check| {
                check.name == "capture_storage_topology" && check.status == super::CheckStatus::Pass
            }));
        }
        let topology = config.reserved_multi_inflight().unwrap().storage_topology();
        assert!(topology.raw_capture_root().is_dir());
        assert!(topology.capture_run_ledger_root().is_dir());
        assert!(topology.acquisition_exposure_root().is_dir());
        Ok(())
    }
}
