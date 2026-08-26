use std::{io::Write, path::Path};

use serde::Serialize;

use eew_capture::{
    CAPTURE_FORMAT_VERSION, FilesystemCaptureStorage, MANIFEST_FORMAT_VERSION,
    verify_capture_directory,
};

use crate::{
    Clock, RELEASE_STAGE_ID, SystemClock, ValidatedConfig, ValidatedLiveStationXmlActivation,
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

/// Checks only prerequisites relevant to the synthetic groundwork milestone.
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
        check_storage(config.capture_directory(), &mut checks);
        match config.live_stationxml() {
            ValidatedLiveStationXmlActivation::Disabled => checks.push(pass(
                "live_stationxml_activation",
                "provider-backed StationXML execution is disabled by validated configuration",
            )),
        }
    } else {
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
        schema_version: "eewctl.doctor/2",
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
    use crate::RELEASE_STAGE_ID;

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
}
