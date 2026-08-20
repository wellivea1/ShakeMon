//! Bounded metadata-derived transformation of supported component vectors.
//!
//! The transform consumes only complete causal-resampling component windows and
//! emits a separately typed `Z(up), N, E` representation. StationXML azimuth
//! and dip are the sole orientation inputs: channel-code suffixes are retained
//! as provenance but never determine a direction or provide a fallback.

use std::collections::BTreeSet;

use eew_domain::{ContentHash, UtcTimestamp};
use eew_ingest::{DEFAULT_MAX_MINISEED_SAMPLES, TimingPrecisionBasis};
use serde::Serialize;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    CausalResampledSamples, CausalResamplingAvailability, CausalResamplingBasis,
    CausalResamplingChannel, CausalResamplingChannelSummary, CausalResamplingComponentWindow,
    CausalResamplingComponentWindowSummary, ComponentQualityReason, ComponentRecordSummary,
    PhysicalUnit, ResamplingContinuity, ResamplingUnavailableReason,
};

/// Stable implementation identity for the first canonical-axis boundary.
pub const CANONICAL_ORIENTATION_IDENTITY: &str = "eew-core/stationxml-direction-cosine-zne/1";
/// Analytical reference used for the registered synthetic cases.
pub const CANONICAL_ORIENTATION_REFERENCE_IDENTITY: &str =
    "closed-form-3x3-direction-cosine-inversion/1";
/// Official metadata convention used by the direction-cosine rows.
pub const FDSN_STATIONXML_ORIENTATION_REFERENCE: &str =
    "https://docs.fdsn.org/projects/stationxml/en/latest/reference.html";
/// Canonical output ordering and sign convention.
pub const CANONICAL_ORIENTATION_AXES: &str = "z_up,north,east";
/// The transform is pointwise and requires no future samples.
pub const ORIENTATION_LOOKAHEAD_SAMPLES: usize = 0;
/// Registered default determinant floor for unit direction-cosine rows.
pub const DEFAULT_MINIMUM_ABSOLUTE_ORIENTATION_DETERMINANT: f64 = 0.1;
/// Registered default infinity-norm condition-number ceiling.
pub const DEFAULT_MAXIMUM_ORIENTATION_CONDITION_NUMBER: f64 = 10.0;
/// Registered normalized reconstruction-residual tolerance.
pub const ORIENTATION_SOLVE_RELATIVE_RESIDUAL_TOLERANCE: f64 = 1.0e-12;
/// Trigonometric values this close to zero or one are canonicalized exactly.
pub const ORIENTATION_DIRECTION_COSINE_SNAP_TOLERANCE: f64 = 1.0e-15;
/// Compiled per-axis sample ceiling for this pointwise transform.
pub const MAX_ORIENTATION_SAMPLES_PER_AXIS: usize = 1_048_576;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StationLocalGridIdentity {
    input_window_index: i64,
    input_grid_phase_nanos: i64,
    output_grid_phase_nanos: i64,
    timing_precision_basis: TimingPrecisionBasis,
    timing_quantum_nanos: u64,
    timing_basis_selection_identity: &'static str,
    output_grid_anchor: &'static str,
    output_timestamp_semantics: &'static str,
}

fn station_local_grid_identity(basis: &CausalResamplingBasis) -> StationLocalGridIdentity {
    StationLocalGridIdentity {
        input_window_index: basis.input_window_index,
        input_grid_phase_nanos: basis.input_grid_phase_nanos,
        output_grid_phase_nanos: basis.output_grid_phase_nanos,
        timing_precision_basis: basis.timing_precision_basis,
        timing_quantum_nanos: basis.timing_quantum_nanos,
        timing_basis_selection_identity: basis.timing_basis_selection_identity,
        output_grid_anchor: basis.output_grid_anchor,
        output_timestamp_semantics: basis.output_timestamp_semantics,
    }
}

/// Caller-owned engineering bounds for one orientation analyzer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct CanonicalOrientationConfig {
    minimum_absolute_determinant: f64,
    maximum_condition_number: f64,
    maximum_samples_per_axis: usize,
}

impl CanonicalOrientationConfig {
    pub fn new(
        minimum_absolute_determinant: f64,
        maximum_condition_number: f64,
        maximum_samples_per_axis: usize,
    ) -> Result<Self, CanonicalOrientationError> {
        if !minimum_absolute_determinant.is_finite()
            || !(f64::EPSILON..=1.0).contains(&minimum_absolute_determinant)
        {
            return Err(CanonicalOrientationError::InvalidConfig {
                reason: "minimum absolute determinant must be finite and in [epsilon, 1]",
            });
        }
        if !maximum_condition_number.is_finite()
            || !(1.0..=1_000_000.0).contains(&maximum_condition_number)
        {
            return Err(CanonicalOrientationError::InvalidConfig {
                reason: "maximum condition number must be finite and between 1 and 1,000,000",
            });
        }
        if !(1..=MAX_ORIENTATION_SAMPLES_PER_AXIS).contains(&maximum_samples_per_axis) {
            return Err(CanonicalOrientationError::InvalidConfig {
                reason: "per-axis sample capacity must be between 1 and 1,048,576",
            });
        }
        Ok(Self {
            minimum_absolute_determinant,
            maximum_condition_number,
            maximum_samples_per_axis,
        })
    }

    #[must_use]
    pub const fn bounded() -> Self {
        Self {
            minimum_absolute_determinant: DEFAULT_MINIMUM_ABSOLUTE_ORIENTATION_DETERMINANT,
            maximum_condition_number: DEFAULT_MAXIMUM_ORIENTATION_CONDITION_NUMBER,
            maximum_samples_per_axis: DEFAULT_MAX_MINISEED_SAMPLES,
        }
    }

    #[must_use]
    pub const fn minimum_absolute_determinant(self) -> f64 {
        self.minimum_absolute_determinant
    }

    #[must_use]
    pub const fn maximum_condition_number(self) -> f64 {
        self.maximum_condition_number
    }

    #[must_use]
    pub const fn maximum_samples_per_axis(self) -> usize {
        self.maximum_samples_per_axis
    }
}

impl Default for CanonicalOrientationConfig {
    fn default() -> Self {
        Self::bounded()
    }
}

/// Handedness of the input rows in their exact deterministic source order.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrientationInputRowHandedness {
    Positive,
    Negative,
}

/// Availability of measurement-error attributes for admitted orientation data.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum OrientationMetadataUncertainty {
    Unavailable {
        reason: OrientationMetadataUncertaintyReason,
    },
}

/// Why orientation measurement uncertainty cannot yet be propagated.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OrientationMetadataUncertaintyReason {
    CurrentAdmissionDoesNotRetainAzimuthDipErrorAttributes,
}

/// Frozen matrix convention and diagnostics for one admitted triad.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CanonicalOrientationDesignSummary {
    pub schema_version: &'static str,
    pub orientation_identity: &'static str,
    pub analytical_reference_identity: &'static str,
    pub stationxml_orientation_reference: &'static str,
    pub canonical_axes: &'static str,
    pub direction_cosine_equation: &'static str,
    pub solver: &'static str,
    pub direction_cosine_rows_zne: [[f64; 3]; 3],
    pub inverse_zne_from_sensor_rows: [[f64; 3]; 3],
    pub determinant: f64,
    pub absolute_determinant: f64,
    pub infinity_norm_condition_number: f64,
    pub input_row_handedness: OrientationInputRowHandedness,
    pub maximum_pairwise_absolute_dot_product: f64,
    pub maximum_orthogonality_deviation_degrees: f64,
    pub maximum_row_norm_error: f64,
    pub minimum_absolute_determinant: f64,
    pub maximum_condition_number: f64,
    pub direction_cosine_snap_tolerance: f64,
    pub normalized_reconstruction_residual_tolerance: f64,
    pub metadata_orientation_uncertainty: OrientationMetadataUncertainty,
    pub geometry_sha256: ContentHash,
    pub channel_labels_used_for_direction: bool,
    pub output_z_positive: &'static str,
    pub output_n_positive: &'static str,
    pub output_e_positive: &'static str,
    pub causal: bool,
    pub lookahead_samples: usize,
}

/// Validated, bounded 3-by-3 direction-cosine transform.
#[derive(Clone, Debug, PartialEq)]
pub struct CanonicalOrientationDesign {
    summary: CanonicalOrientationDesignSummary,
}

impl CanonicalOrientationDesign {
    /// Builds direction rows from exact StationXML `(azimuth, dip)` pairs.
    ///
    /// Rows and sensor values must have the same order. The canonical vector is
    /// ordered `Z(up), N, E`; StationXML dip is positive down.
    pub fn for_stationxml(
        config: CanonicalOrientationConfig,
        orientations: [(f64, f64); 3],
    ) -> Result<Self, CanonicalOrientationUnavailableReason> {
        let mut rows = [[0.0_f64; 3]; 3];
        for (row_index, (azimuth_degrees, dip_degrees)) in orientations.into_iter().enumerate() {
            if !azimuth_degrees.is_finite() || !(0.0..360.0).contains(&azimuth_degrees) {
                return Err(CanonicalOrientationUnavailableReason::InvalidAzimuth {
                    row_index,
                    observed_degrees: azimuth_degrees,
                });
            }
            if !dip_degrees.is_finite() || !(-90.0..=90.0).contains(&dip_degrees) {
                return Err(CanonicalOrientationUnavailableReason::InvalidDip {
                    row_index,
                    observed_degrees: dip_degrees,
                });
            }
            rows[row_index] = direction_cosines(azimuth_degrees, dip_degrees);
        }

        let determinant = determinant(rows);
        if !determinant.is_finite() {
            return Err(CanonicalOrientationUnavailableReason::NonFiniteGeometry);
        }
        let absolute_determinant = determinant.abs();
        if absolute_determinant < config.minimum_absolute_determinant() {
            return Err(CanonicalOrientationUnavailableReason::SingularGeometry {
                absolute_determinant,
                minimum: config.minimum_absolute_determinant(),
            });
        }
        let inverse = inverse(rows, determinant)
            .ok_or(CanonicalOrientationUnavailableReason::NonFiniteGeometry)?;
        let condition_number = matrix_infinity_norm(rows) * matrix_infinity_norm(inverse);
        if !condition_number.is_finite() {
            return Err(CanonicalOrientationUnavailableReason::NonFiniteGeometry);
        }
        if condition_number > config.maximum_condition_number() {
            return Err(
                CanonicalOrientationUnavailableReason::IllConditionedGeometry {
                    observed: condition_number,
                    maximum: config.maximum_condition_number(),
                },
            );
        }
        let mut maximum_pairwise_absolute_dot_product = 0.0_f64;
        for first in 0..3 {
            for second in (first + 1)..3 {
                maximum_pairwise_absolute_dot_product = maximum_pairwise_absolute_dot_product
                    .max(dot(rows[first], rows[second]).abs().clamp(0.0, 1.0));
            }
        }
        let maximum_orthogonality_deviation_degrees =
            maximum_pairwise_absolute_dot_product.asin().to_degrees();
        let maximum_row_norm_error = rows
            .iter()
            .map(|row| (dot(*row, *row).sqrt() - 1.0).abs())
            .fold(0.0_f64, f64::max);
        let geometry_sha256 = geometry_hash(rows, inverse, determinant, condition_number);
        Ok(Self {
            summary: CanonicalOrientationDesignSummary {
                schema_version: "eew.canonical-orientation.design/1",
                orientation_identity: CANONICAL_ORIENTATION_IDENTITY,
                analytical_reference_identity: CANONICAL_ORIENTATION_REFERENCE_IDENTITY,
                stationxml_orientation_reference: FDSN_STATIONXML_ORIENTATION_REFERENCE,
                canonical_axes: CANONICAL_ORIENTATION_AXES,
                direction_cosine_equation:
                    "sensor=-sin(dip)*z_up+cos(dip)*cos(azimuth)*north+cos(dip)*sin(azimuth)*east",
                solver: "closed_form_3x3_inverse_infinity_norm_condition_bound",
                direction_cosine_rows_zne: rows,
                inverse_zne_from_sensor_rows: inverse,
                determinant,
                absolute_determinant,
                infinity_norm_condition_number: condition_number,
                input_row_handedness: if determinant.is_sign_positive() {
                    OrientationInputRowHandedness::Positive
                } else {
                    OrientationInputRowHandedness::Negative
                },
                maximum_pairwise_absolute_dot_product,
                maximum_orthogonality_deviation_degrees,
                maximum_row_norm_error,
                minimum_absolute_determinant: config.minimum_absolute_determinant(),
                maximum_condition_number: config.maximum_condition_number(),
                direction_cosine_snap_tolerance: ORIENTATION_DIRECTION_COSINE_SNAP_TOLERANCE,
                normalized_reconstruction_residual_tolerance:
                    ORIENTATION_SOLVE_RELATIVE_RESIDUAL_TOLERANCE,
                metadata_orientation_uncertainty: OrientationMetadataUncertainty::Unavailable {
                    reason: OrientationMetadataUncertaintyReason::CurrentAdmissionDoesNotRetainAzimuthDipErrorAttributes,
                },
                geometry_sha256,
                channel_labels_used_for_direction: false,
                output_z_positive: "up",
                output_n_positive: "geographic_true_north",
                output_e_positive: "east",
                causal: true,
                lookahead_samples: ORIENTATION_LOOKAHEAD_SAMPLES,
            },
        })
    }

    #[must_use]
    pub const fn summary(&self) -> &CanonicalOrientationDesignSummary {
        &self.summary
    }

    /// Transforms one sensor-row vector and verifies a normalized residual.
    pub fn transform_vector(
        &self,
        sensor_values: [f64; 3],
    ) -> Result<CanonicalZneVector, CanonicalOrientationError> {
        self.transform_vector_at(sensor_values, 0)
    }

    fn transform_vector_at(
        &self,
        sensor_values: [f64; 3],
        sample_index: usize,
    ) -> Result<CanonicalZneVector, CanonicalOrientationError> {
        for (row_index, value) in sensor_values.into_iter().enumerate() {
            if !value.is_finite() {
                return Err(CanonicalOrientationError::NonFiniteInput {
                    row_index,
                    sample_index,
                });
            }
        }
        let output = matrix_vector(self.summary.inverse_zne_from_sensor_rows, sensor_values);
        for (axis_index, value) in output.into_iter().enumerate() {
            if !value.is_finite() {
                return Err(CanonicalOrientationError::NonFiniteOutput {
                    axis_index,
                    sample_index,
                });
            }
        }
        let reconstructed = matrix_vector(self.summary.direction_cosine_rows_zne, output);
        let scale = sensor_values
            .iter()
            .copied()
            .map(f64::abs)
            .fold(1.0_f64, f64::max);
        let normalized_residual = reconstructed
            .into_iter()
            .zip(sensor_values)
            .map(|(actual, expected)| (actual - expected).abs() / scale)
            .fold(0.0_f64, f64::max);
        if !normalized_residual.is_finite()
            || normalized_residual > ORIENTATION_SOLVE_RELATIVE_RESIDUAL_TOLERANCE
        {
            return Err(CanonicalOrientationError::SolveResidualExceeded {
                sample_index,
                observed: normalized_residual,
                maximum: ORIENTATION_SOLVE_RELATIVE_RESIDUAL_TOLERANCE,
            });
        }
        Ok(CanonicalZneVector {
            z_up: output[0],
            north: output[1],
            east: output[2],
        })
    }
}

/// One canonical vector. These values are never serialized by product summaries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanonicalZneVector {
    pub z_up: f64,
    pub north: f64,
    pub east: f64,
}

/// Why a complete canonical vector product cannot be emitted.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum CanonicalOrientationUnavailableReason {
    IncompleteComponentCount {
        observed: usize,
        required: usize,
    },
    InputResamplingUnavailable {
        canonical_source: String,
        detail: ResamplingUnavailableReason,
    },
    InputNotResponseRemoved {
        canonical_source: String,
    },
    ComponentPositionMismatch {
        canonical_sources: Vec<String>,
    },
    MetadataSnapshotMismatch {
        canonical_source: String,
        reference: String,
        observed: String,
    },
    PhysicalUnitMismatch {
        canonical_source: String,
        reference: PhysicalUnit,
        observed: PhysicalUnit,
    },
    TargetRateMismatch {
        canonical_source: String,
        reference_hz: u32,
        observed_hz: u32,
    },
    OutputStartMismatch {
        canonical_source: String,
        reference: Option<UtcTimestamp>,
        observed: Option<UtcTimestamp>,
    },
    OutputEndMismatch {
        canonical_source: String,
        reference: Option<UtcTimestamp>,
        observed: Option<UtcTimestamp>,
    },
    OutputSampleCountMismatch {
        canonical_source: String,
        reference: usize,
        observed: usize,
    },
    ResamplingDesignMismatch {
        canonical_source: String,
    },
    ResponseCorrectionConfigMismatch {
        canonical_source: String,
    },
    InvalidAzimuth {
        row_index: usize,
        observed_degrees: f64,
    },
    InvalidDip {
        row_index: usize,
        observed_degrees: f64,
    },
    SingularGeometry {
        absolute_determinant: f64,
        minimum: f64,
    },
    IllConditionedGeometry {
        observed: f64,
        maximum: f64,
    },
    NonFiniteGeometry,
}

impl std::fmt::Display for CanonicalOrientationUnavailableReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl std::error::Error for CanonicalOrientationUnavailableReason {}

/// Product availability is distinct from upstream component availability.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CanonicalOrientationAvailability {
    Available {
        unit: PhysicalUnit,
        target_sample_rate_hz: u32,
    },
    Unavailable {
        reason: CanonicalOrientationUnavailableReason,
    },
}

/// Value-free exact input component lineage used by the transform.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CanonicalOrientationInputComponentSummary {
    pub capture_record_id: String,
    pub canonical_source: String,
    pub channel_label_retained_not_used_for_direction: String,
    pub azimuth_degrees: f64,
    pub dip_degrees: f64,
    pub direction_cosines_zne: [f64; 3],
    pub metadata_snapshot_sha256: String,
    pub metadata_epoch_sha256: String,
    pub response_sha256: Option<String>,
    pub continuity: ResamplingContinuity,
    pub unit: Option<PhysicalUnit>,
    pub target_sample_rate_hz: Option<u32>,
    pub output_start_utc: Option<UtcTimestamp>,
    pub output_end_exclusive_utc: Option<UtcTimestamp>,
    pub input_window_index: i64,
    pub input_grid_phase_nanos: i64,
    pub output_grid_phase_nanos: Option<i64>,
    pub timing_precision_basis: eew_ingest::TimingPrecisionBasis,
    pub timing_quantum_nanos: u64,
    pub timing_basis_selection_identity: &'static str,
    pub output_sample_count: usize,
    pub valid_from_output_sample_index: Option<usize>,
    pub signal_group_delay_target_samples: Option<usize>,
    pub signal_group_delay_nanos: Option<u64>,
    pub input_response_corrected_value_sha256: Option<ContentHash>,
    pub input_resampled_value_sha256: Option<ContentHash>,
    pub response_removed: bool,
}

/// Intersection of the three upstream causal-validity boundaries.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CanonicalOrientationValidity {
    pub input_valid_from_output_sample_indices: [Option<usize>; 3],
    pub valid_from_output_sample_index: Option<usize>,
    pub valid_sample_count: usize,
    pub intersection_semantics: &'static str,
}

/// Exact per-input basis retained by an available canonical product.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CanonicalOrientationInputBasis {
    pub canonical_source: String,
    pub azimuth_degrees: f64,
    pub dip_degrees: f64,
    pub direction_cosines_zne: [f64; 3],
    pub metadata_epoch_sha256: ContentHash,
    pub response_sha256: ContentHash,
    pub input_resampled_value_sha256: ContentHash,
    pub resampling_basis: CausalResamplingBasis,
}

/// Full basis for a separately typed canonical product.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CanonicalOrientationBasis {
    pub method_identity: &'static str,
    pub analytical_reference_identity: &'static str,
    pub config: CanonicalOrientationConfig,
    pub design: CanonicalOrientationDesignSummary,
    pub inputs: Vec<CanonicalOrientationInputBasis>,
    pub response_removed: bool,
    pub passband_limited: bool,
    pub causal: bool,
    pub lookahead_samples: usize,
    pub target_sample_rate_hz: u32,
    pub signal_group_delay_target_samples: usize,
    pub signal_group_delay_nanos: u64,
    pub input_window_index: i64,
    pub input_grid_phase_nanos: i64,
    pub output_grid_phase_nanos: i64,
    pub timing_precision_basis: eew_ingest::TimingPrecisionBasis,
    pub timing_quantum_nanos: u64,
    pub timing_basis_selection_identity: &'static str,
    pub output_grid_anchor: &'static str,
    pub output_timestamp_semantics: &'static str,
    pub validity_intersection_semantics: &'static str,
}

/// Separately typed canonical vectors and their exact lineage.
#[derive(Clone, Debug, PartialEq)]
pub struct CanonicalZneSamples {
    unit: PhysicalUnit,
    values: Vec<CanonicalZneVector>,
    output_start_utc: Option<UtcTimestamp>,
    output_end_exclusive_utc: Option<UtcTimestamp>,
    validity: CanonicalOrientationValidity,
    basis: CanonicalOrientationBasis,
}

impl CanonicalZneSamples {
    #[must_use]
    pub const fn unit(&self) -> PhysicalUnit {
        self.unit
    }

    #[must_use]
    pub fn values(&self) -> &[CanonicalZneVector] {
        &self.values
    }

    #[must_use]
    pub const fn output_start_utc(&self) -> Option<UtcTimestamp> {
        self.output_start_utc
    }

    #[must_use]
    pub const fn output_end_exclusive_utc(&self) -> Option<UtcTimestamp> {
        self.output_end_exclusive_utc
    }

    #[must_use]
    pub const fn validity(&self) -> &CanonicalOrientationValidity {
        &self.validity
    }

    #[must_use]
    pub const fn basis(&self) -> &CanonicalOrientationBasis {
        &self.basis
    }
}

/// Value-free summary of one transform attempt.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CanonicalOrientationComponentWindowSummary {
    pub schema_version: &'static str,
    pub orientation_identity: &'static str,
    pub config: CanonicalOrientationConfig,
    pub resampling_window: CausalResamplingComponentWindowSummary,
    pub input_components: Vec<CanonicalOrientationInputComponentSummary>,
    pub availability: CanonicalOrientationAvailability,
    pub design: Option<CanonicalOrientationDesignSummary>,
    pub validity: Option<CanonicalOrientationValidity>,
    pub output_start_utc: Option<UtcTimestamp>,
    pub output_end_exclusive_utc: Option<UtcTimestamp>,
    pub output_vector_count: usize,
    pub input_component_set_sha256: Option<ContentHash>,
    pub output_z_up_value_sha256: Option<ContentHash>,
    pub output_north_value_sha256: Option<ContentHash>,
    pub output_east_value_sha256: Option<ContentHash>,
    pub upstream_reset_channels: usize,
    pub stateless_transform: bool,
    pub original_records_retained: bool,
    pub scalar_sensitivity_values_retained: bool,
    pub corrected_values_retained: bool,
    pub resampled_component_values_retained: bool,
    pub canonical_zne_values_retained: bool,
    pub sample_values_displayed: bool,
    pub response_removed: bool,
    pub passband_limited: bool,
    pub causal: bool,
    pub experimental: bool,
    pub warning_capability: bool,
    pub qualification: &'static str,
}

/// One transform result. Earlier representations remain separate and unchanged.
#[derive(Clone, Debug, PartialEq)]
pub struct CanonicalOrientationComponentWindow {
    canonical: Option<CanonicalZneSamples>,
    summary: CanonicalOrientationComponentWindowSummary,
}

impl CanonicalOrientationComponentWindow {
    #[must_use]
    pub const fn canonical(&self) -> Option<&CanonicalZneSamples> {
        self.canonical.as_ref()
    }

    #[must_use]
    pub const fn summary(&self) -> &CanonicalOrientationComponentWindowSummary {
        &self.summary
    }
}

/// Bounded counters; there is deliberately no cross-window transform state.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct CanonicalOrientationStatistics {
    pub schema_version: &'static str,
    pub input_windows: u64,
    pub available_windows: u64,
    pub unavailable_windows: u64,
    pub windows_without_valid_samples: u64,
    pub windows_with_valid_samples: u64,
    pub windows_with_upstream_resets: u64,
    pub overload_rejections: u64,
    pub input_component_samples: u64,
    pub output_vectors: u64,
    pub retained_cross_window_states: usize,
}

#[derive(Clone, Debug, Default)]
struct Counters {
    input_windows: u64,
    available_windows: u64,
    unavailable_windows: u64,
    windows_without_valid_samples: u64,
    windows_with_valid_samples: u64,
    windows_with_upstream_resets: u64,
    overload_rejections: u64,
    input_component_samples: u64,
    output_vectors: u64,
}

/// Hard failures indicate an invalid call, broken lineage, overflow, or bounds violation.
#[derive(Clone, Debug, Error, PartialEq)]
pub enum CanonicalOrientationError {
    #[error("invalid canonical orientation configuration: {reason}")]
    InvalidConfig { reason: &'static str },
    #[error("causal-resampling window and retained summaries disagree")]
    WindowSummaryMismatch,
    #[error("orientation input basis mismatch for {canonical_source}: {reason}")]
    InputBasisMismatch {
        canonical_source: String,
        reason: &'static str,
    },
    #[error("orientation input has {actual} samples on one axis; maximum is {maximum}")]
    SampleCapacityExceeded { actual: usize, maximum: usize },
    #[error("non-finite orientation input in row {row_index} at sample {sample_index}")]
    NonFiniteInput {
        row_index: usize,
        sample_index: usize,
    },
    #[error("non-finite canonical output on axis {axis_index} at sample {sample_index}")]
    NonFiniteOutput {
        axis_index: usize,
        sample_index: usize,
    },
    #[error("orientation solve residual {observed} exceeds {maximum} at sample {sample_index}")]
    SolveResidualExceeded {
        sample_index: usize,
        observed: f64,
        maximum: f64,
    },
    #[error("canonical orientation sample arithmetic overflow")]
    SampleArithmeticOverflow,
    #[error("canonical orientation statistics counter overflow")]
    CounterOverflow,
}

/// Stateless bounded transformer with transactional counters.
#[derive(Clone, Debug)]
pub struct CanonicalOrientationAnalyzer {
    config: CanonicalOrientationConfig,
    counters: Counters,
}

impl CanonicalOrientationAnalyzer {
    #[must_use]
    pub fn new(config: CanonicalOrientationConfig) -> Self {
        Self {
            config,
            counters: Counters::default(),
        }
    }

    #[must_use]
    pub const fn config(&self) -> CanonicalOrientationConfig {
        self.config
    }

    pub fn process_window(
        &mut self,
        input: &CausalResamplingComponentWindow,
    ) -> Result<CanonicalOrientationComponentWindow, CanonicalOrientationError> {
        let prior = self.counters.clone();
        match self.process_window_inner(input) {
            Ok(output) => Ok(output),
            Err(error) => {
                self.counters = prior;
                if matches!(
                    error,
                    CanonicalOrientationError::SampleCapacityExceeded { .. }
                ) {
                    bump(&mut self.counters.overload_rejections)?;
                }
                Err(error)
            }
        }
    }

    #[must_use]
    pub fn statistics(&self) -> CanonicalOrientationStatistics {
        CanonicalOrientationStatistics {
            schema_version: "eew.canonical-orientation.statistics/1",
            input_windows: self.counters.input_windows,
            available_windows: self.counters.available_windows,
            unavailable_windows: self.counters.unavailable_windows,
            windows_without_valid_samples: self.counters.windows_without_valid_samples,
            windows_with_valid_samples: self.counters.windows_with_valid_samples,
            windows_with_upstream_resets: self.counters.windows_with_upstream_resets,
            overload_rejections: self.counters.overload_rejections,
            input_component_samples: self.counters.input_component_samples,
            output_vectors: self.counters.output_vectors,
            retained_cross_window_states: 0,
        }
    }

    fn process_window_inner(
        &mut self,
        input: &CausalResamplingComponentWindow,
    ) -> Result<CanonicalOrientationComponentWindow, CanonicalOrientationError> {
        let summary = input.summary();
        let components = &summary
            .correction_window
            .health_assessed_window
            .component_window
            .components;
        let corrections = &summary.correction_window.channels;
        if input.channels().len() != summary.channels.len()
            || input.channels().len() != components.len()
            || input.channels().len() != corrections.len()
        {
            return Err(CanonicalOrientationError::WindowSummaryMismatch);
        }

        let mut order = (0..input.channels().len()).collect::<Vec<_>>();
        order.sort_by(|left, right| {
            summary.channels[*left]
                .canonical_source
                .cmp(&summary.channels[*right].canonical_source)
        });
        for index in &order {
            validate_summary_linkage(
                &input.channels()[*index],
                &summary.channels[*index],
                &components[*index],
                &corrections[*index],
            )?;
        }
        let input_components = order
            .iter()
            .map(|index| input_component_summary(&summary.channels[*index], &components[*index]))
            .collect::<Vec<_>>();
        let upstream_reset_channels = input_components
            .iter()
            .filter(|component| matches!(component.continuity, ResamplingContinuity::Reset { .. }))
            .count();
        let input_sample_total = checked_input_sample_total(&input_components)?;

        if order.len() != 3 {
            return self.unavailable(
                summary,
                input_components,
                upstream_reset_channels,
                input_sample_total,
                CanonicalOrientationUnavailableReason::IncompleteComponentCount {
                    observed: order.len(),
                    required: 3,
                },
                None,
            );
        }
        let mut sources = BTreeSet::new();
        // No duplicate-source check: component assembly groups by canonical
        // source, so a window reaching here carries each source once by
        // construction (ADR-0034).
        for index in &order {
            sources.insert(summary.channels[*index].canonical_source.as_str());
        }

        let position_mismatches = summary
            .correction_window
            .health_assessed_window
            .component_window
            .quality_reasons
            .iter()
            .filter_map(|reason| match reason {
                ComponentQualityReason::ComponentPositionMismatch { canonical_source } => {
                    Some(canonical_source.clone())
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        if !position_mismatches.is_empty() {
            return self.unavailable(
                summary,
                input_components,
                upstream_reset_channels,
                input_sample_total,
                CanonicalOrientationUnavailableReason::ComponentPositionMismatch {
                    canonical_sources: position_mismatches,
                },
                None,
            );
        }

        let mut prepared = Vec::with_capacity(3);
        for index in &order {
            let channel = &input.channels()[*index];
            let channel_summary = &summary.channels[*index];
            let component = &components[*index];
            let correction = &corrections[*index];
            let resampled = match (&channel_summary.availability, channel.resampled()) {
                (CausalResamplingAvailability::Unavailable { reason }, None) => {
                    return self.unavailable(
                        summary,
                        input_components,
                        upstream_reset_channels,
                        input_sample_total,
                        CanonicalOrientationUnavailableReason::InputResamplingUnavailable {
                            canonical_source: channel_summary.canonical_source.clone(),
                            detail: reason.clone(),
                        },
                        None,
                    );
                }
                (CausalResamplingAvailability::Available { .. }, Some(resampled)) => resampled,
                _ => return Err(CanonicalOrientationError::WindowSummaryMismatch),
            };
            if !channel_summary.response_removed
                || !resampled.basis().response_removed
                || !resampled.basis().input_basis.response_removed
            {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    CanonicalOrientationUnavailableReason::InputNotResponseRemoved {
                        canonical_source: channel_summary.canonical_source.clone(),
                    },
                    None,
                );
            }
            validate_available_lineage(channel_summary, component, correction, resampled)?;
            if resampled.values().len() > self.config.maximum_samples_per_axis() {
                return Err(CanonicalOrientationError::SampleCapacityExceeded {
                    actual: resampled.values().len(),
                    maximum: self.config.maximum_samples_per_axis(),
                });
            }
            prepared.push(PreparedInput {
                channel_summary,
                component,
                resampled,
            });
        }

        let reference = prepared[0];
        let reference_snapshot = &reference.component.normalization.metadata_snapshot_sha256;
        let reference_design = &reference.resampled.basis().design;
        let reference_correction_config = reference.resampled.basis().input_basis.config;
        for observed in prepared.iter().skip(1) {
            let source = observed.channel_summary.canonical_source.clone();
            let observed_snapshot = &observed.component.normalization.metadata_snapshot_sha256;
            if observed_snapshot != reference_snapshot {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    CanonicalOrientationUnavailableReason::MetadataSnapshotMismatch {
                        canonical_source: source,
                        reference: reference_snapshot.clone(),
                        observed: observed_snapshot.clone(),
                    },
                    None,
                );
            }
            if observed.resampled.unit() != reference.resampled.unit() {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    CanonicalOrientationUnavailableReason::PhysicalUnitMismatch {
                        canonical_source: source,
                        reference: reference.resampled.unit(),
                        observed: observed.resampled.unit(),
                    },
                    None,
                );
            }
            if observed.resampled.basis().design.target_sample_rate_hz
                != reference_design.target_sample_rate_hz
            {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    CanonicalOrientationUnavailableReason::TargetRateMismatch {
                        canonical_source: source,
                        reference_hz: reference_design.target_sample_rate_hz,
                        observed_hz: observed.resampled.basis().design.target_sample_rate_hz,
                    },
                    None,
                );
            }
            if observed.resampled.output_start_utc() != reference.resampled.output_start_utc() {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    CanonicalOrientationUnavailableReason::OutputStartMismatch {
                        canonical_source: source,
                        reference: reference.resampled.output_start_utc(),
                        observed: observed.resampled.output_start_utc(),
                    },
                    None,
                );
            }
            if observed.resampled.output_end_exclusive_utc()
                != reference.resampled.output_end_exclusive_utc()
            {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    CanonicalOrientationUnavailableReason::OutputEndMismatch {
                        canonical_source: source,
                        reference: reference.resampled.output_end_exclusive_utc(),
                        observed: observed.resampled.output_end_exclusive_utc(),
                    },
                    None,
                );
            }
            if observed.resampled.values().len() != reference.resampled.values().len() {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    CanonicalOrientationUnavailableReason::OutputSampleCountMismatch {
                        canonical_source: source,
                        reference: reference.resampled.values().len(),
                        observed: observed.resampled.values().len(),
                    },
                    None,
                );
            }
            if &observed.resampled.basis().design != reference_design
                || observed.resampled.basis().config != reference.resampled.basis().config
                || station_local_grid_identity(observed.resampled.basis())
                    != station_local_grid_identity(reference.resampled.basis())
            {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    CanonicalOrientationUnavailableReason::ResamplingDesignMismatch {
                        canonical_source: source,
                    },
                    None,
                );
            }
            if observed.resampled.basis().input_basis.config != reference_correction_config {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    CanonicalOrientationUnavailableReason::ResponseCorrectionConfigMismatch {
                        canonical_source: source,
                    },
                    None,
                );
            }
        }

        let orientations = prepared
            .iter()
            .map(|input| (input.component.azimuth_degrees, input.component.dip_degrees))
            .collect::<Vec<_>>();
        let orientations: [(f64, f64); 3] = orientations
            .try_into()
            .map_err(|_| CanonicalOrientationError::WindowSummaryMismatch)?;
        let design = match CanonicalOrientationDesign::for_stationxml(self.config, orientations) {
            Ok(design) => design,
            Err(reason) => {
                return self.unavailable(
                    summary,
                    input_components,
                    upstream_reset_channels,
                    input_sample_total,
                    reason,
                    None,
                );
            }
        };
        let validity = intersect_validity(&prepared)?;
        let sample_count = reference.resampled.values().len();
        let mut values = Vec::new();
        values.try_reserve_exact(sample_count).map_err(|_| {
            CanonicalOrientationError::SampleCapacityExceeded {
                actual: sample_count,
                maximum: self.config.maximum_samples_per_axis(),
            }
        })?;
        for sample_index in 0..sample_count {
            values.push(design.transform_vector_at(
                [
                    prepared[0].resampled.values()[sample_index],
                    prepared[1].resampled.values()[sample_index],
                    prepared[2].resampled.values()[sample_index],
                ],
                sample_index,
            )?);
        }

        let input_component_set_sha256 = input_set_hash(&prepared, design.summary());
        let start_for_hash = reference.resampled.output_start_utc().unwrap_or(
            summary
                .correction_window
                .health_assessed_window
                .component_window
                .record_start_utc,
        );
        let output_z_up_value_sha256 = output_axis_hash(
            b"eew-canonical-orientation-z-up-sample-bits-v1\0",
            reference.resampled.unit(),
            reference_design.target_sample_rate_hz,
            start_for_hash,
            design.summary().geometry_sha256,
            input_component_set_sha256,
            values.iter().map(|value| value.z_up),
            values.len(),
        );
        let output_north_value_sha256 = output_axis_hash(
            b"eew-canonical-orientation-north-sample-bits-v1\0",
            reference.resampled.unit(),
            reference_design.target_sample_rate_hz,
            start_for_hash,
            design.summary().geometry_sha256,
            input_component_set_sha256,
            values.iter().map(|value| value.north),
            values.len(),
        );
        let output_east_value_sha256 = output_axis_hash(
            b"eew-canonical-orientation-east-sample-bits-v1\0",
            reference.resampled.unit(),
            reference_design.target_sample_rate_hz,
            start_for_hash,
            design.summary().geometry_sha256,
            input_component_set_sha256,
            values.iter().map(|value| value.east),
            values.len(),
        );
        let input_bases = prepared
            .iter()
            .zip(design.summary().direction_cosine_rows_zne)
            .map(|(input, row)| input_basis(input, row))
            .collect::<Result<Vec<_>, _>>()?;
        let canonical = CanonicalZneSamples {
            unit: reference.resampled.unit(),
            values,
            output_start_utc: reference.resampled.output_start_utc(),
            output_end_exclusive_utc: reference.resampled.output_end_exclusive_utc(),
            validity: validity.clone(),
            basis: CanonicalOrientationBasis {
                method_identity: CANONICAL_ORIENTATION_IDENTITY,
                analytical_reference_identity: CANONICAL_ORIENTATION_REFERENCE_IDENTITY,
                config: self.config,
                design: design.summary().clone(),
                inputs: input_bases,
                response_removed: true,
                passband_limited: true,
                causal: true,
                lookahead_samples: ORIENTATION_LOOKAHEAD_SAMPLES,
                target_sample_rate_hz: reference_design.target_sample_rate_hz,
                signal_group_delay_target_samples: reference_design
                    .signal_group_delay_target_samples,
                signal_group_delay_nanos: reference_design.signal_group_delay_nanos,
                input_window_index: reference.resampled.basis().input_window_index,
                input_grid_phase_nanos: reference.resampled.basis().input_grid_phase_nanos,
                output_grid_phase_nanos: reference.resampled.basis().output_grid_phase_nanos,
                timing_precision_basis: reference.resampled.basis().timing_precision_basis,
                timing_quantum_nanos: reference.resampled.basis().timing_quantum_nanos,
                timing_basis_selection_identity: reference
                    .resampled
                    .basis()
                    .timing_basis_selection_identity,
                output_grid_anchor: reference.resampled.basis().output_grid_anchor,
                output_timestamp_semantics: reference.resampled.basis().output_timestamp_semantics,
                validity_intersection_semantics: "maximum_of_three_valid_from_indices_only_when_all_are_valid",
            },
        };
        self.record_result(
            true,
            validity.valid_from_output_sample_index.is_some(),
            upstream_reset_channels,
            input_sample_total,
            sample_count,
        )?;
        let output_summary = CanonicalOrientationComponentWindowSummary {
            schema_version: "eew.canonical-orientation-component-window.summary/4",
            orientation_identity: CANONICAL_ORIENTATION_IDENTITY,
            config: self.config,
            resampling_window: summary.clone(),
            input_components,
            availability: CanonicalOrientationAvailability::Available {
                unit: canonical.unit,
                target_sample_rate_hz: reference_design.target_sample_rate_hz,
            },
            design: Some(design.summary().clone()),
            validity: Some(validity),
            output_start_utc: canonical.output_start_utc,
            output_end_exclusive_utc: canonical.output_end_exclusive_utc,
            output_vector_count: sample_count,
            input_component_set_sha256: Some(input_component_set_sha256),
            output_z_up_value_sha256: Some(output_z_up_value_sha256),
            output_north_value_sha256: Some(output_north_value_sha256),
            output_east_value_sha256: Some(output_east_value_sha256),
            upstream_reset_channels,
            stateless_transform: true,
            original_records_retained: true,
            scalar_sensitivity_values_retained: true,
            corrected_values_retained: true,
            resampled_component_values_retained: true,
            canonical_zne_values_retained: true,
            sample_values_displayed: false,
            response_removed: true,
            passband_limited: true,
            causal: true,
            experimental: true,
            warning_capability: false,
            qualification: "metadata-derived bounded canonical Z(up)/N/E transform over complete supported causal-resampled components; orientation measurement uncertainty remains unavailable and no scientific or operational qualification is claimed",
        };
        Ok(CanonicalOrientationComponentWindow {
            canonical: Some(canonical),
            summary: output_summary,
        })
    }

    fn unavailable(
        &mut self,
        input: &CausalResamplingComponentWindowSummary,
        input_components: Vec<CanonicalOrientationInputComponentSummary>,
        upstream_reset_channels: usize,
        input_sample_total: usize,
        reason: CanonicalOrientationUnavailableReason,
        design: Option<CanonicalOrientationDesignSummary>,
    ) -> Result<CanonicalOrientationComponentWindow, CanonicalOrientationError> {
        self.record_result(false, false, upstream_reset_channels, input_sample_total, 0)?;
        Ok(CanonicalOrientationComponentWindow {
            canonical: None,
            summary: CanonicalOrientationComponentWindowSummary {
                schema_version: "eew.canonical-orientation-component-window.summary/4",
                orientation_identity: CANONICAL_ORIENTATION_IDENTITY,
                config: self.config,
                resampling_window: input.clone(),
                input_components,
                availability: CanonicalOrientationAvailability::Unavailable { reason },
                design,
                validity: None,
                output_start_utc: None,
                output_end_exclusive_utc: None,
                output_vector_count: 0,
                input_component_set_sha256: None,
                output_z_up_value_sha256: None,
                output_north_value_sha256: None,
                output_east_value_sha256: None,
                upstream_reset_channels,
                stateless_transform: true,
                original_records_retained: input.original_records_retained,
                scalar_sensitivity_values_retained: input.scalar_sensitivity_values_retained,
                corrected_values_retained: input.corrected_values_retained,
                resampled_component_values_retained: input.resampled_values_retained,
                canonical_zne_values_retained: false,
                sample_values_displayed: false,
                response_removed: false,
                passband_limited: input.passband_limited,
                causal: true,
                experimental: true,
                warning_capability: false,
                qualification: "canonical orientation unavailable with no label inference or fallback to unrotated values; prior representations remain separately retained",
            },
        })
    }

    fn record_result(
        &mut self,
        available: bool,
        has_valid_samples: bool,
        upstream_reset_channels: usize,
        input_samples: usize,
        output_vectors: usize,
    ) -> Result<(), CanonicalOrientationError> {
        bump(&mut self.counters.input_windows)?;
        if available {
            bump(&mut self.counters.available_windows)?;
            if has_valid_samples {
                bump(&mut self.counters.windows_with_valid_samples)?;
            } else {
                bump(&mut self.counters.windows_without_valid_samples)?;
            }
        } else {
            bump(&mut self.counters.unavailable_windows)?;
        }
        if upstream_reset_channels > 0 {
            bump(&mut self.counters.windows_with_upstream_resets)?;
        }
        bump_by(&mut self.counters.input_component_samples, input_samples)?;
        bump_by(&mut self.counters.output_vectors, output_vectors)?;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct PreparedInput<'a> {
    channel_summary: &'a CausalResamplingChannelSummary,
    component: &'a ComponentRecordSummary,
    resampled: &'a CausalResampledSamples,
}

fn validate_summary_linkage(
    channel: &CausalResamplingChannel,
    channel_summary: &CausalResamplingChannelSummary,
    component: &ComponentRecordSummary,
    correction: &crate::CausalResponseCorrectionChannelSummary,
) -> Result<(), CanonicalOrientationError> {
    if channel.summary() != channel_summary
        || channel_summary.capture_record_id != component.normalization.capture_record_id
        || channel_summary.canonical_source != component.normalization.canonical_source
        || correction.capture_record_id != component.normalization.capture_record_id
        || correction.canonical_source != component.normalization.canonical_source
        || channel_summary.input_record_start_utc != component.window_start_utc
        || channel_summary.input_record_end_exclusive_utc != component.window_end_exclusive_utc
    {
        return Err(CanonicalOrientationError::WindowSummaryMismatch);
    }
    Ok(())
}

fn validate_available_lineage(
    summary: &CausalResamplingChannelSummary,
    component: &ComponentRecordSummary,
    correction: &crate::CausalResponseCorrectionChannelSummary,
    resampled: &CausalResampledSamples,
) -> Result<(), CanonicalOrientationError> {
    let source = summary.canonical_source.clone();
    let basis = resampled.basis();
    let (unit, target_sample_rate_hz) = match summary.availability {
        CausalResamplingAvailability::Available {
            unit,
            target_sample_rate_hz,
        } => (unit, target_sample_rate_hz),
        CausalResamplingAvailability::Unavailable { .. } => {
            return Err(CanonicalOrientationError::WindowSummaryMismatch);
        }
    };
    if unit != resampled.unit()
        || target_sample_rate_hz != basis.design.target_sample_rate_hz
        || summary.design.as_ref() != Some(&basis.design)
        || summary.validity.is_none()
        || summary.output_start_utc != resampled.output_start_utc()
        || summary.output_end_exclusive_utc != resampled.output_end_exclusive_utc()
        || summary.output_sample_count != resampled.values().len()
        || summary.output_resampled_value_sha256.is_none()
        || summary.input_response_corrected_value_sha256
            != Some(basis.input_response_corrected_value_sha256)
        || correction.output_response_corrected_value_sha256
            != Some(basis.input_response_corrected_value_sha256)
        || correction.design.as_ref() != Some(&basis.input_basis.design)
        || !summary.resampled_values_retained
        || !summary.corrected_values_retained
        || !summary.passband_limited
        || !summary.causal
        || !basis.passband_limited
        || !basis.causal
        || !basis.input_basis.passband_limited
        || !basis.input_basis.causal
    {
        return Err(CanonicalOrientationError::InputBasisMismatch {
            canonical_source: source,
            reason: "resampling, correction, unit, grid, or retained-summary lineage disagrees",
        });
    }
    let epoch_hash = ContentHash::from_hex(&component.normalization.metadata_epoch_sha256)
        .map_err(|_| CanonicalOrientationError::InputBasisMismatch {
            canonical_source: source.clone(),
            reason: "metadata epoch hash is not canonical SHA-256",
        })?;
    if epoch_hash != basis.input_basis.metadata_epoch_sha256 {
        return Err(CanonicalOrientationError::InputBasisMismatch {
            canonical_source: source,
            reason: "response-correction basis does not bind the component metadata epoch",
        });
    }
    let response_hash = component
        .normalization
        .response_sha256
        .as_deref()
        .ok_or_else(|| CanonicalOrientationError::InputBasisMismatch {
            canonical_source: source.clone(),
            reason: "supported corrected component lacks a response hash",
        })?;
    let response_hash = ContentHash::from_hex(response_hash).map_err(|_| {
        CanonicalOrientationError::InputBasisMismatch {
            canonical_source: source.clone(),
            reason: "response hash is not canonical SHA-256",
        }
    })?;
    if response_hash != basis.input_basis.response_sha256 {
        return Err(CanonicalOrientationError::InputBasisMismatch {
            canonical_source: source,
            reason: "response-correction basis does not bind the component response",
        });
    }
    let record_start = component.normalization.record_start_utc;
    let record_end = component.normalization.record_end_exclusive_utc;
    if component.normalization.metadata_epoch_start_utc > record_start
        || component
            .normalization
            .metadata_epoch_end_utc
            .is_some_and(|end| end < record_end)
    {
        return Err(CanonicalOrientationError::InputBasisMismatch {
            canonical_source: summary.canonical_source.clone(),
            reason: "metadata epoch does not cover the complete input record",
        });
    }
    let validity = summary
        .validity
        .as_ref()
        .ok_or(CanonicalOrientationError::WindowSummaryMismatch)?;
    if validity
        .valid_from_output_sample_index
        .is_some_and(|index| index > resampled.values().len())
    {
        return Err(CanonicalOrientationError::InputBasisMismatch {
            canonical_source: summary.canonical_source.clone(),
            reason: "valid-from index exceeds the retained resampled value count",
        });
    }
    Ok(())
}

fn input_component_summary(
    summary: &CausalResamplingChannelSummary,
    component: &ComponentRecordSummary,
) -> CanonicalOrientationInputComponentSummary {
    let (unit, target_sample_rate_hz) = match summary.availability {
        CausalResamplingAvailability::Available {
            unit,
            target_sample_rate_hz,
        } => (Some(unit), Some(target_sample_rate_hz)),
        CausalResamplingAvailability::Unavailable { .. } => (None, None),
    };
    CanonicalOrientationInputComponentSummary {
        capture_record_id: summary.capture_record_id.clone(),
        canonical_source: summary.canonical_source.clone(),
        channel_label_retained_not_used_for_direction: component.channel.clone(),
        azimuth_degrees: component.azimuth_degrees,
        dip_degrees: component.dip_degrees,
        direction_cosines_zne: direction_cosines(component.azimuth_degrees, component.dip_degrees),
        metadata_snapshot_sha256: component.normalization.metadata_snapshot_sha256.clone(),
        metadata_epoch_sha256: component.normalization.metadata_epoch_sha256.clone(),
        response_sha256: component.normalization.response_sha256.clone(),
        continuity: summary.continuity.clone(),
        unit,
        target_sample_rate_hz,
        output_start_utc: summary.output_start_utc,
        output_end_exclusive_utc: summary.output_end_exclusive_utc,
        input_window_index: summary.input_window_index,
        input_grid_phase_nanos: summary.input_grid_phase_nanos,
        output_grid_phase_nanos: summary.output_grid_phase_nanos,
        timing_precision_basis: summary.timing_precision_basis,
        timing_quantum_nanos: summary.timing_quantum_nanos,
        timing_basis_selection_identity: summary.timing_basis_selection_identity,
        output_sample_count: summary.output_sample_count,
        valid_from_output_sample_index: summary
            .validity
            .as_ref()
            .and_then(|validity| validity.valid_from_output_sample_index),
        signal_group_delay_target_samples: summary
            .design
            .as_ref()
            .map(|design| design.signal_group_delay_target_samples),
        signal_group_delay_nanos: summary
            .design
            .as_ref()
            .map(|design| design.signal_group_delay_nanos),
        input_response_corrected_value_sha256: summary.input_response_corrected_value_sha256,
        input_resampled_value_sha256: summary.output_resampled_value_sha256,
        response_removed: summary.response_removed,
    }
}

fn input_basis(
    input: &PreparedInput<'_>,
    direction_cosines_zne: [f64; 3],
) -> Result<CanonicalOrientationInputBasis, CanonicalOrientationError> {
    let source = input.channel_summary.canonical_source.clone();
    let metadata_epoch_sha256 = ContentHash::from_hex(
        &input.component.normalization.metadata_epoch_sha256,
    )
    .map_err(|_| CanonicalOrientationError::InputBasisMismatch {
        canonical_source: source.clone(),
        reason: "metadata epoch hash is not canonical SHA-256",
    })?;
    let response_sha256 = input
        .component
        .normalization
        .response_sha256
        .as_deref()
        .ok_or_else(|| CanonicalOrientationError::InputBasisMismatch {
            canonical_source: source.clone(),
            reason: "supported corrected component lacks a response hash",
        })
        .and_then(|hash| {
            ContentHash::from_hex(hash).map_err(|_| CanonicalOrientationError::InputBasisMismatch {
                canonical_source: source.clone(),
                reason: "response hash is not canonical SHA-256",
            })
        })?;
    let input_resampled_value_sha256 = input
        .channel_summary
        .output_resampled_value_sha256
        .ok_or_else(|| CanonicalOrientationError::InputBasisMismatch {
            canonical_source: source.clone(),
            reason: "available input lacks its resampled-value hash",
        })?;
    Ok(CanonicalOrientationInputBasis {
        canonical_source: source,
        azimuth_degrees: input.component.azimuth_degrees,
        dip_degrees: input.component.dip_degrees,
        direction_cosines_zne,
        metadata_epoch_sha256,
        response_sha256,
        input_resampled_value_sha256,
        resampling_basis: input.resampled.basis().clone(),
    })
}

fn intersect_validity(
    inputs: &[PreparedInput<'_>],
) -> Result<CanonicalOrientationValidity, CanonicalOrientationError> {
    if inputs.len() != 3 {
        return Err(CanonicalOrientationError::WindowSummaryMismatch);
    }
    let mut indices = [None; 3];
    for (index, input) in inputs.iter().enumerate() {
        let validity = input
            .channel_summary
            .validity
            .as_ref()
            .ok_or(CanonicalOrientationError::WindowSummaryMismatch)?;
        indices[index] = validity.valid_from_output_sample_index;
    }
    let valid_from_output_sample_index = indices
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .map(|indices| indices.into_iter().max().unwrap_or(0));
    let sample_count = inputs[0].resampled.values().len();
    let valid_sample_count = valid_from_output_sample_index
        .map(|index| sample_count.saturating_sub(index))
        .unwrap_or(0);
    Ok(CanonicalOrientationValidity {
        input_valid_from_output_sample_indices: indices,
        valid_from_output_sample_index,
        valid_sample_count,
        intersection_semantics: "maximum_of_three_valid_from_indices_only_when_all_are_valid",
    })
}

fn checked_input_sample_total(
    components: &[CanonicalOrientationInputComponentSummary],
) -> Result<usize, CanonicalOrientationError> {
    components.iter().try_fold(0_usize, |total, component| {
        total
            .checked_add(component.output_sample_count)
            .ok_or(CanonicalOrientationError::SampleArithmeticOverflow)
    })
}

fn direction_cosines(azimuth_degrees: f64, dip_degrees: f64) -> [f64; 3] {
    let azimuth = azimuth_degrees.to_radians();
    let dip = dip_degrees.to_radians();
    [
        snap(-dip.sin()),
        snap(dip.cos() * azimuth.cos()),
        snap(dip.cos() * azimuth.sin()),
    ]
}

fn snap(value: f64) -> f64 {
    if value.abs() <= ORIENTATION_DIRECTION_COSINE_SNAP_TOLERANCE {
        0.0
    } else if (value - 1.0).abs() <= ORIENTATION_DIRECTION_COSINE_SNAP_TOLERANCE {
        1.0
    } else if (value + 1.0).abs() <= ORIENTATION_DIRECTION_COSINE_SNAP_TOLERANCE {
        -1.0
    } else {
        value
    }
}

fn determinant(matrix: [[f64; 3]; 3]) -> f64 {
    let [[a, b, c], [d, e, f], [g, h, i]] = matrix;
    a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g)
}

fn inverse(matrix: [[f64; 3]; 3], determinant: f64) -> Option<[[f64; 3]; 3]> {
    let [[a, b, c], [d, e, f], [g, h, i]] = matrix;
    let inverse = [
        [
            (e * i - f * h) / determinant,
            (c * h - b * i) / determinant,
            (b * f - c * e) / determinant,
        ],
        [
            (f * g - d * i) / determinant,
            (a * i - c * g) / determinant,
            (c * d - a * f) / determinant,
        ],
        [
            (d * h - e * g) / determinant,
            (b * g - a * h) / determinant,
            (a * e - b * d) / determinant,
        ],
    ];
    inverse
        .iter()
        .flatten()
        .all(|value| value.is_finite())
        .then_some(inverse)
}

fn matrix_infinity_norm(matrix: [[f64; 3]; 3]) -> f64 {
    matrix
        .into_iter()
        .map(|row| row.into_iter().map(f64::abs).sum::<f64>())
        .fold(0.0_f64, f64::max)
}

fn matrix_vector(matrix: [[f64; 3]; 3], vector: [f64; 3]) -> [f64; 3] {
    matrix.map(|row| dot(row, vector))
}

fn dot(first: [f64; 3], second: [f64; 3]) -> f64 {
    first[0] * second[0] + first[1] * second[1] + first[2] * second[2]
}

fn geometry_hash(
    rows: [[f64; 3]; 3],
    inverse: [[f64; 3]; 3],
    determinant: f64,
    condition_number: f64,
) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-canonical-orientation-geometry-v1\0");
    hasher.update(CANONICAL_ORIENTATION_AXES.as_bytes());
    for value in rows.into_iter().flatten() {
        hasher.update(value.to_bits().to_be_bytes());
    }
    for value in inverse.into_iter().flatten() {
        hasher.update(value.to_bits().to_be_bytes());
    }
    hasher.update(determinant.to_bits().to_be_bytes());
    hasher.update(condition_number.to_bits().to_be_bytes());
    ContentHash::from_bytes(hasher.finalize().into())
}

fn input_set_hash(
    inputs: &[PreparedInput<'_>],
    design: &CanonicalOrientationDesignSummary,
) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(b"eew-canonical-orientation-input-component-set-v1\0");
    hasher.update(design.geometry_sha256.as_bytes());
    hasher.update(
        u64::try_from(inputs.len())
            .unwrap_or(u64::MAX)
            .to_be_bytes(),
    );
    for (index, input) in inputs.iter().enumerate() {
        hasher.update(u64::try_from(index).unwrap_or(u64::MAX).to_be_bytes());
        hasher.update(input.channel_summary.canonical_source.as_bytes());
        hasher.update([0]);
        hasher.update(input.component.azimuth_degrees.to_bits().to_be_bytes());
        hasher.update(input.component.dip_degrees.to_bits().to_be_bytes());
        if let Some(hash) = input.channel_summary.output_resampled_value_sha256 {
            hasher.update(hash.as_bytes());
        }
        hasher.update(
            input
                .component
                .normalization
                .metadata_epoch_sha256
                .as_bytes(),
        );
        hasher.update(
            input
                .resampled
                .basis()
                .input_basis
                .response_sha256
                .as_bytes(),
        );
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

#[allow(clippy::too_many_arguments)]
fn output_axis_hash(
    domain: &[u8],
    unit: PhysicalUnit,
    target_sample_rate_hz: u32,
    start: UtcTimestamp,
    geometry_sha256: ContentHash,
    input_set_sha256: ContentHash,
    values: impl Iterator<Item = f64>,
    value_count: usize,
) -> ContentHash {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(unit.stationxml_symbol().as_bytes());
    hasher.update(target_sample_rate_hz.to_be_bytes());
    hasher.update(start.unix_nanos().to_be_bytes());
    hasher.update(geometry_sha256.as_bytes());
    hasher.update(input_set_sha256.as_bytes());
    hasher.update(u64::try_from(value_count).unwrap_or(u64::MAX).to_be_bytes());
    for (index, value) in values.enumerate() {
        hasher.update(u64::try_from(index).unwrap_or(u64::MAX).to_be_bytes());
        hasher.update(value.to_bits().to_be_bytes());
    }
    ContentHash::from_bytes(hasher.finalize().into())
}

fn bump(counter: &mut u64) -> Result<(), CanonicalOrientationError> {
    *counter = counter
        .checked_add(1)
        .ok_or(CanonicalOrientationError::CounterOverflow)?;
    Ok(())
}

fn bump_by(counter: &mut u64, amount: usize) -> Result<(), CanonicalOrientationError> {
    let amount = u64::try_from(amount).map_err(|_| CanonicalOrientationError::CounterOverflow)?;
    *counter = counter
        .checked_add(amount)
        .ok_or(CanonicalOrientationError::CounterOverflow)?;
    Ok(())
}

#[cfg(test)]
mod station_local_grid_tests {
    use super::*;

    #[test]
    fn phase_and_precision_disagreement_change_the_orientation_grid_identity() {
        let reference = StationLocalGridIdentity {
            input_window_index: 1_484_006_400,
            input_grid_phase_nanos: 8_393_000,
            output_grid_phase_nanos: 8_393_000,
            timing_precision_basis: TimingPrecisionBasis::MiniSeed2Blockette1001,
            timing_quantum_nanos: 1_000,
            timing_basis_selection_identity: "eew.component-window-timing-basis/1",
            output_grid_anchor: "selected_component_window_timing_basis_phase",
            output_timestamp_semantics: "selected_component_window_phase_at_causal_computation_with_reported_signal_group_delay",
        };
        assert_eq!(reference, reference);
        assert_ne!(
            reference,
            StationLocalGridIdentity {
                output_grid_phase_nanos: 8_394_000,
                ..reference
            }
        );
        assert_ne!(
            reference,
            StationLocalGridIdentity {
                timing_precision_basis: TimingPrecisionBasis::MiniSeed3Nanosecond,
                timing_quantum_nanos: 1,
                ..reference
            }
        );
    }
}
