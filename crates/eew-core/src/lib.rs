//! Bounded orchestration, configuration, clocks, and health for the groundwork slice.
//!
//! No earthquake detection, scientific processing, alert policy, or provider
//! client exists in this crate.

mod clock;
mod config;
mod doctor;
mod fixture;
mod health;
mod pipeline;

pub use clock::{Clock, ClockError, ClockReading, ManualClock, SystemClock};
pub use config::{
    AppConfig, ConfigError, ConfigValidationContext, ValidatedConfig, find_repository_root,
};
pub use doctor::{BuildInfo, CheckStatus, DoctorCheck, DoctorReport, run_doctor};
pub use fixture::{
    FixtureCaptureResult, FixtureVerificationResult, build_fixture_record, run_fixture_capture,
    run_fixture_verify,
};
pub use health::{GroundworkHealth, HealthStatus};
pub use pipeline::{GroundworkPipeline, PipelineClient, PipelineError, PipelineErrorCategory};

/// Stable machine-readable identifier for the currently authorized release stage.
pub const RELEASE_STAGE_ID: &str = "r0_offline_research";

/// Human-readable label for the currently authorized release stage.
pub const RELEASE_STAGE_LABEL: &str = "R0 - offline research";
