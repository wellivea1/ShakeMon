//! Compensated normal-system rows for the registered RPV response.

use super::{
    BoundedResponseCorrectionRejection as Rejection, Complex, FULL_RESPONSE_DESIGN_POINTS,
    FULL_RESPONSE_MAX_TAPS, FULL_RESPONSE_TARGET_DELAY_SAMPLES_F64, ResponseContext, SweepGrid,
    bounded_index_as_f64, build_normal_system, compensated_add, frequency_at,
};

fn neighboring_points(index: usize, points: usize) -> (usize, usize, f64) {
    let lower = index.saturating_sub(1);
    let upper = (index + 1).min(points - 1);
    (lower, upper, bounded_index_as_f64(upper - lower))
}

pub(super) fn build_phase_slope_system(
    context: &ResponseContext<'_>,
    grid: &SweepGrid,
) -> Result<(Vec<f64>, Vec<f64>), Rejection> {
    let (mut gram, rhs) =
        build_normal_system(context, grid, true, FULL_RESPONSE_TARGET_DELAY_SAMPLES_F64)?;
    let mut phase_coordinates = Vec::with_capacity(FULL_RESPONSE_DESIGN_POINTS);
    let mut weights = Vec::with_capacity(FULL_RESPONSE_DESIGN_POINTS);
    for point in 0..FULL_RESPONSE_DESIGN_POINTS {
        let frequency = frequency_at(
            context.passband_low_hz,
            context.passband_high_hz,
            point,
            FULL_RESPONSE_DESIGN_POINTS,
        );
        let omega = std::f64::consts::TAU * frequency / context.sample_rate_hz;
        let target = context
            .target_response(frequency)
            .ok_or(Rejection::NonFiniteDerivedResponse)?;
        let (sine, cosine) = (-omega * FULL_RESPONSE_TARGET_DELAY_SAMPLES_F64).sin_cos();
        let delayed_target = target.multiply(Complex::new(cosine, sine));
        let actual = context
            .actual_response(frequency)
            .and_then(|value| Some(value.multiply(context.base_response(frequency)?)))
            .ok_or(Rejection::NonFiniteDerivedResponse)?;
        let mut coordinates = [0.0; FULL_RESPONSE_MAX_TAPS];
        for (tap, coordinate) in coordinates.iter_mut().enumerate() {
            let (sine, cosine) = (-omega * bounded_index_as_f64(tap)).sin_cos();
            *coordinate = actual
                .multiply(Complex::new(cosine, sine))
                .divide(delayed_target)
                .ok_or(Rejection::NonFiniteDerivedResponse)?
                .imaginary;
        }
        phase_coordinates.push(coordinates);
        weights.push(delayed_target.magnitude());
    }
    let width = FULL_RESPONSE_MAX_TAPS;
    let mut slope_sum = vec![0.0; width * width];
    let mut slope_roundoff = vec![0.0; width * width];
    let omega_step = std::f64::consts::TAU * (context.passband_high_hz - context.passband_low_hz)
        / (context.sample_rate_hz * bounded_index_as_f64(FULL_RESPONSE_DESIGN_POINTS - 1));
    for (point, weight) in weights.into_iter().enumerate() {
        let (lower, upper, span) = neighboring_points(point, FULL_RESPONSE_DESIGN_POINTS);
        let mut row = [0.0; FULL_RESPONSE_MAX_TAPS];
        for (tap, value) in row.iter_mut().enumerate() {
            *value = weight * (phase_coordinates[upper][tap] - phase_coordinates[lower][tap])
                / (span * omega_step);
        }
        for (left, left_value) in row.iter().enumerate() {
            for (right, right_value) in row[..=left].iter().enumerate() {
                let slot = left * width + right;
                compensated_add(
                    &mut slope_sum[slot],
                    &mut slope_roundoff[slot],
                    left_value * right_value,
                );
            }
        }
    }
    let divisor = 2.0 * bounded_index_as_f64(FULL_RESPONSE_DESIGN_POINTS);
    for left in 0..width {
        for right in 0..=left {
            let slot = left * width + right;
            gram[slot] += (slope_sum[slot] + slope_roundoff[slot]) / divisor;
            gram[right * width + left] = gram[slot];
        }
    }
    if gram.iter().any(|value| !value.is_finite()) {
        return Err(Rejection::NonFiniteDerivedResponse);
    }
    Ok((gram, rhs)) // The extra row's target is zero.
}
