"""Tests for the DSP primitives and engineering ground-motion measures.

Frequency response is measured by driving real sinusoids rather than by
inspecting coefficients, so a coefficient error cannot pass by agreeing with
itself. The oscillator is checked against an independent RK4 integration of the
same differential equation.
"""

from __future__ import annotations

import math

import numpy as np
import pytest

from eew_reference.dsp import (
    FloatArray,
    butterworth_sos,
    detrend_linear,
    remove_mean,
    sos_filter,
    sos_filter_zero_phase,
)
from eew_reference.measures import (
    PassbandSpec,
    apply_passband,
    arias_intensity,
    cumulative_absolute_velocity,
    integrate_to_velocity,
    peak_ground_acceleration,
    peak_ground_velocity,
    pseudo_spectral_acceleration,
    response_spectrum,
)

SAMPLE_RATE = 200.0


def measured_gain(
    sections: FloatArray, frequency_hz: float, count: int = 8000
) -> float:
    """Steady-state gain from a driven sinusoid, read off the settled tail."""
    time = np.arange(count) / SAMPLE_RATE
    driven = np.sin(2.0 * math.pi * frequency_hz * time)
    response = sos_filter(sections, driven)
    tail = response[count // 2 :]
    return float(np.sqrt(2.0) * np.sqrt(np.mean(tail * tail)))


class TestDetrend:
    def test_remove_mean(self) -> None:
        result = remove_mean([1.0, 2.0, 3.0])
        assert float(np.mean(result)) == pytest.approx(0.0, abs=1e-15)

    def test_detrend_removes_exact_ramp(self) -> None:
        ramp = np.arange(100, dtype=np.float64) * 3.0 + 7.0
        result = detrend_linear(ramp)
        assert float(np.max(np.abs(result))) == pytest.approx(0.0, abs=1e-9)

    def test_non_finite_rejected(self) -> None:
        with pytest.raises(ValueError, match="non-finite"):
            detrend_linear([1.0, float("nan")])

    def test_empty_rejected(self) -> None:
        with pytest.raises(ValueError, match="at least one sample"):
            remove_mean([])


class TestButterworth:
    @pytest.mark.parametrize("order", [1, 2, 3, 4, 5, 6])
    def test_lowpass_is_minus_three_db_at_cutoff(self, order: int) -> None:
        sections = butterworth_sos(order, 10.0, SAMPLE_RATE, "lowpass")
        gain_db = 20.0 * math.log10(measured_gain(sections, 10.0))
        assert gain_db == pytest.approx(-3.0103, abs=0.05)

    @pytest.mark.parametrize("order", [1, 2, 3, 4, 5, 6])
    def test_lowpass_passes_dc(self, order: int) -> None:
        sections = butterworth_sos(order, 10.0, SAMPLE_RATE, "lowpass")
        assert measured_gain(sections, 0.5) == pytest.approx(1.0, abs=2e-3)

    @pytest.mark.parametrize("order", [2, 4])
    def test_lowpass_rejects_stopband(self, order: int) -> None:
        """Stopband rejection must follow the Butterworth roll-off rate.

        A fixed threshold would be arbitrary: at six times the cutoff an
        order-2 filter reaches only about -31 dB, while order 4 reaches about
        -62 dB. The bound is therefore derived from the analog magnitude
        response rather than guessed.
        """
        sections = butterworth_sos(order, 10.0, SAMPLE_RATE, "lowpass")
        ratio = 60.0 / 10.0
        analog = 1.0 / math.sqrt(1.0 + ratio ** (2 * order))
        measured = measured_gain(sections, 60.0)
        assert measured < 1.0
        # Bilinear warping steepens the digital roll-off near Nyquist, so the
        # digital filter attenuates at least as much as the analog prototype.
        assert measured <= analog * 1.05

    @pytest.mark.parametrize("order", [1, 2, 3, 4])
    def test_highpass_is_minus_three_db_at_cutoff(self, order: int) -> None:
        sections = butterworth_sos(order, 10.0, SAMPLE_RATE, "highpass")
        gain_db = 20.0 * math.log10(measured_gain(sections, 10.0))
        assert gain_db == pytest.approx(-3.0103, abs=0.05)

    @pytest.mark.parametrize("order", [2, 4])
    def test_bandpass_edges_and_stopbands(self, order: int) -> None:
        sections = butterworth_sos(order, (1.0, 20.0), SAMPLE_RATE, "bandpass")
        low_db = 20.0 * math.log10(measured_gain(sections, 1.0))
        high_db = 20.0 * math.log10(measured_gain(sections, 20.0))
        assert low_db == pytest.approx(-3.0103, abs=0.2)
        assert high_db == pytest.approx(-3.0103, abs=0.2)
        assert measured_gain(sections, 0.05) < 1e-2
        assert measured_gain(sections, 90.0) < 1e-2

    def test_second_order_matches_closed_form_biquad(self) -> None:
        """Guards the bilinear transform against a silent coefficient drift."""
        cutoff = 10.0
        sections = butterworth_sos(2, cutoff, SAMPLE_RATE, "lowpass")
        k = math.tan(math.pi * cutoff / SAMPLE_RATE)
        norm = 1.0 / (1.0 + math.sqrt(2.0) * k + k * k)
        expected = [
            k * k * norm,
            2.0 * k * k * norm,
            k * k * norm,
            1.0,
            2.0 * (k * k - 1.0) * norm,
            (1.0 - math.sqrt(2.0) * k + k * k) * norm,
        ]
        assert list(sections[0]) == pytest.approx(expected, rel=1e-12)

    def test_zero_phase_is_symmetric(self) -> None:
        count = 501
        impulse = np.zeros(count)
        impulse[count // 2] = 1.0
        sections = butterworth_sos(2, 10.0, 100.0, "lowpass")
        result = sos_filter_zero_phase(sections, impulse)
        assert float(np.max(np.abs(result - result[::-1]))) < 1e-12

    def test_invalid_arguments_rejected(self) -> None:
        with pytest.raises(ValueError, match="order"):
            butterworth_sos(0, 10.0, SAMPLE_RATE, "lowpass")
        with pytest.raises(ValueError, match="cutoff"):
            butterworth_sos(2, 0.0, SAMPLE_RATE, "lowpass")
        with pytest.raises(ValueError, match="cutoff"):
            butterworth_sos(2, SAMPLE_RATE, SAMPLE_RATE, "lowpass")
        with pytest.raises(ValueError, match="unsupported filter kind"):
            butterworth_sos(2, 10.0, SAMPLE_RATE, "notch")
        with pytest.raises(TypeError, match="single cutoff"):
            butterworth_sos(2, (1.0, 2.0), SAMPLE_RATE, "lowpass")
        with pytest.raises(ValueError, match="below the high cutoff"):
            butterworth_sos(2, (20.0, 1.0), SAMPLE_RATE, "bandpass")


class TestPassband:
    def test_causal_and_acausal_paths_differ(self) -> None:
        count = 400
        time = np.arange(count) / SAMPLE_RATE
        signal = np.sin(2.0 * math.pi * 5.0 * time)
        causal = apply_passband(
            signal, SAMPLE_RATE, PassbandSpec(1.0, 20.0, 2, "causal")
        )
        finalized = apply_passband(
            signal, SAMPLE_RATE, PassbandSpec(1.0, 20.0, 2, "finalized_acausal")
        )
        assert float(np.max(np.abs(causal - finalized))) > 1e-3

    def test_spec_declares_zero_phase(self) -> None:
        assert PassbandSpec(1.0, 20.0, 2, "causal").describe()["zero_phase"] is False
        finalized = PassbandSpec(1.0, 20.0, 2, "finalized_acausal")
        assert finalized.describe()["zero_phase"] is True


class TestMeasures:
    def test_pga_is_peak_absolute(self) -> None:
        assert peak_ground_acceleration([1.0, -5.0, 3.0]) == 5.0

    def test_cav_matches_closed_form(self) -> None:
        count = 501
        duration = (count - 1) / 100.0
        result = cumulative_absolute_velocity(np.full(count, 10.0), 100.0)
        assert result == pytest.approx(10.0 * duration, abs=1e-9)

    def test_arias_matches_closed_form(self) -> None:
        count = 501
        duration = (count - 1) / 100.0
        result = arias_intensity(np.full(count, 10.0), 100.0)
        expected = math.pi * (100.0 * duration) / (2.0 * 980.665)
        assert result == pytest.approx(expected, abs=1e-9)

    def test_velocity_integrates_a_constant_after_detrend(self) -> None:
        # A pure constant is entirely trend, so detrended velocity stays zero.
        velocity = integrate_to_velocity(np.full(200, 4.0), 100.0)
        assert float(np.max(np.abs(velocity))) == pytest.approx(0.0, abs=1e-9)

    def test_pgv_of_sinusoid_matches_analytic_amplitude(self) -> None:
        rate = 500.0
        frequency = 2.0
        count = int(rate * 4)
        time = np.arange(count) / rate
        amplitude = 30.0
        acceleration = amplitude * np.sin(2.0 * math.pi * frequency * time)
        # Integrating a sine gives a cosine of amplitude A / omega.
        expected = amplitude / (2.0 * math.pi * frequency)
        assert peak_ground_velocity(acceleration, rate) == pytest.approx(
            expected, rel=2e-3
        )

    def test_short_series_measures_are_zero(self) -> None:
        assert cumulative_absolute_velocity([1.0], 100.0) == 0.0
        assert arias_intensity([1.0], 100.0) == 0.0

    def test_invalid_rate_rejected(self) -> None:
        with pytest.raises(ValueError, match="sample rate"):
            cumulative_absolute_velocity([1.0, 2.0], 0.0)


def rk4_spectral_acceleration(
    accel: FloatArray, dt: float, period: float, zeta: float
) -> float:
    """Independent RK4 solution of x'' + 2*z*w*x' + w^2*x = -a(t)."""
    omega = 2.0 * math.pi / period
    substeps = 20
    step = dt / substeps

    def ground(tau: float) -> float:
        position = tau / dt
        index = math.floor(position)
        if index >= len(accel) - 1:
            return float(accel[-1])
        fraction = position - index
        return (
            float(accel[index]) * (1.0 - fraction) + float(accel[index + 1]) * fraction
        )

    def derivative(tau: float, state: FloatArray) -> FloatArray:
        displacement, velocity = state
        return np.array(
            [
                velocity,
                -2.0 * zeta * omega * velocity
                - omega * omega * displacement
                - ground(tau),
            ]
        )

    state = np.array([0.0, 0.0])
    peak = 0.0
    tau = 0.0
    for _ in range((len(accel) - 1) * substeps):
        k1 = derivative(tau, state)
        k2 = derivative(tau + step / 2.0, state + step / 2.0 * k1)
        k3 = derivative(tau + step / 2.0, state + step / 2.0 * k2)
        k4 = derivative(tau + step, state + step * k3)
        state = state + step / 6.0 * (k1 + 2.0 * k2 + 2.0 * k3 + k4)
        tau += step
        peak = max(peak, abs(float(state[0])))
    return omega * omega * peak


class TestSpectralAcceleration:
    def _record(self) -> tuple[FloatArray, float]:
        rate = 100.0
        count = 400
        time = np.arange(count) / rate
        signal = 60.0 * np.sin(2.0 * math.pi * 2.3 * time) * np.exp(-time / 2.0)
        signal = signal + 25.0 * np.sin(2.0 * math.pi * 7.1 * time + 0.4)
        return signal, rate

    @pytest.mark.parametrize("period", [0.3, 1.0, 3.0])
    def test_matches_independent_rk4(self, period: float) -> None:
        signal, rate = self._record()
        mine = pseudo_spectral_acceleration(signal, rate, period, 0.05)
        reference = rk4_spectral_acceleration(signal, 1.0 / rate, period, 0.05)
        assert mine == pytest.approx(reference, rel=3e-3)

    def test_converges_to_pga_for_a_stiff_oscillator(self) -> None:
        signal, rate = self._record()
        stiff = pseudo_spectral_acceleration(signal, rate, 0.002, 0.05)
        assert stiff == pytest.approx(peak_ground_acceleration(signal), rel=0.02)

    def test_response_spectrum_matches_pointwise_calls(self) -> None:
        signal, rate = self._record()
        periods = [0.2, 0.5, 1.0]
        spectrum = response_spectrum(signal, rate, periods)
        for value, period in zip(spectrum, periods, strict=True):
            assert value == pytest.approx(
                pseudo_spectral_acceleration(signal, rate, period), rel=1e-12
            )

    def test_invalid_parameters_rejected(self) -> None:
        signal, rate = self._record()
        with pytest.raises(ValueError, match="period"):
            pseudo_spectral_acceleration(signal, rate, 0.0)
        with pytest.raises(ValueError, match="damping"):
            pseudo_spectral_acceleration(signal, rate, 1.0, 1.0)
