use serde::Serialize;

/// Aggregate local groundwork health. This is never a scientific qualification.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthStatus {
    /// All local checks represented in the report passed.
    Healthy,
    /// Work remains usable but at least one explicit failure occurred.
    Degraded,
    /// The component has stopped or cannot perform its bounded responsibility.
    Unhealthy,
}

/// Versioned snapshot of the in-process capture pipeline.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct GroundworkHealth {
    /// Machine-readable report schema.
    pub schema_version: &'static str,
    /// Currently authorized release stage.
    pub release_stage: &'static str,
    /// Aggregate local status.
    pub status: HealthStatus,
    /// Fixed queue capacity.
    pub queue_capacity: usize,
    /// Records accepted by the bounded queue.
    pub accepted_records: u64,
    /// Records durably captured.
    pub captured_records: u64,
    /// Explicitly failed capture attempts.
    pub failed_records: u64,
    /// Last stable error category, if any.
    pub last_error_category: Option<String>,
    /// Safety claim boundary.
    pub warning_capability: bool,
    /// Evidence limitation shown to every consumer.
    pub qualification: &'static str,
}
