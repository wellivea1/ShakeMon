"""Tests for the MMI and JMA intensity references."""

from __future__ import annotations

import math
from collections.abc import Callable
from dataclasses import fields
from typing import Any

import numpy as np
import pytest

from eew_reference.intensity import (
    JmaIntensity,
    MmiEstimate,
    jma_class,
    jma_instrumental_intensity,
    mmi_from_pga,
    mmi_from_pgv,
)


class TestWordenMmi:
    def test_pgv_anchor_matches_published_table(self) -> None:
        """MMI 6 from PGV lands near the widely published ~9.6 cm/s."""
        pgv = 10.0 ** ((6.0 - 2.89) / 3.16)
        assert pgv == pytest.approx(9.64, abs=0.1)
        assert mmi_from_pgv(pgv).value == pytest.approx(6.0, abs=1e-9)

    def test_pga_anchor_matches_published_table(self) -> None:
        """MMI 6 from PGA lands near the published ~11-12 %g."""
        pga = 10.0 ** ((6.0 + 1.60) / 3.70)
        assert pga / 980.665 * 100.0 == pytest.approx(11.55, abs=0.3)
        assert mmi_from_pga(pga).value == pytest.approx(6.0, abs=1e-9)

    @pytest.mark.parametrize(
        ("breakpoint_log10", "converter"),
        [(1.57, mmi_from_pga), (0.53, mmi_from_pgv)],
    )
    def test_branches_are_nearly_continuous(
        self, breakpoint_log10: float, converter: Callable[[float], MmiEstimate]
    ) -> None:
        """Published coefficients are rounded, so a tiny step is expected."""
        below = converter(10.0 ** (breakpoint_log10 - 1e-9)).value
        above = converter(10.0 ** (breakpoint_log10 + 1e-9)).value
        assert abs(above - below) < 0.01

    def test_monotonic_in_amplitude(self) -> None:
        values = [mmi_from_pga(amplitude).value for amplitude in (1, 10, 100, 500)]
        assert values == sorted(values)

    def test_clipping_bounds(self) -> None:
        low = mmi_from_pga(1e-9)
        high = mmi_from_pga(1e12)
        assert (low.value, low.clipped) == (1.0, True)
        assert (high.value, high.clipped) == (10.0, True)

    def test_basis_and_sigma_are_carried(self) -> None:
        from_pga = mmi_from_pga(100.0)
        from_pgv = mmi_from_pgv(10.0)
        assert from_pga.basis == "pga"
        assert from_pgv.basis == "pgv"
        assert from_pga.sigma == pytest.approx(0.66)
        assert from_pgv.sigma == pytest.approx(0.63)
        assert from_pga.conversion_model != from_pgv.conversion_model

    def test_pga_and_pgv_products_stay_separate(self) -> None:
        """A caller must not be able to confuse the two derivations."""
        described_pga = mmi_from_pga(100.0).describe()
        described_pgv = mmi_from_pgv(10.0).describe()
        assert described_pga["basis_measure"] != described_pgv["basis_measure"]
        assert described_pga["scale"] == described_pgv["scale"] == "MMI"

    def test_non_positive_amplitude_rejected(self) -> None:
        with pytest.raises(ValueError, match="positive"):
            mmi_from_pga(0.0)


class TestJmaIntensity:
    def _sinusoid(
        self, amplitude: float, frequency: float, duration: float, rate: float
    ) -> tuple[Any, Any]:
        count = int(rate * duration)
        time = np.arange(count) / rate
        return amplitude * np.sin(2.0 * math.pi * frequency * time), np.zeros(count)

    def test_matches_analytic_single_component_case(self) -> None:
        rate = 100.0
        duration = 20.0
        amplitude = 100.0
        east, zeros = self._sinusoid(amplitude, 1.0, duration, rate)

        result = jma_instrumental_intensity(east, zeros, zeros, rate)

        y = 0.1
        high_cut = 1.0 / math.sqrt(
            1.0
            + 0.694 * y**2
            + 0.241 * y**4
            + 0.0557 * y**6
            + 0.009664 * y**8
            + 0.00134 * y**10
            + 0.000155 * y**12
        )
        low_cut = math.sqrt(1.0 - math.exp(-((1.0 / 0.5) ** 3)))
        filtered = amplitude * high_cut * low_cut
        expected_a0 = filtered * math.sin((math.pi / 2.0) * (1.0 - 0.3 / duration))
        assert result.a0_cm_s2 == pytest.approx(expected_a0, rel=2e-3)

    def test_tenfold_amplitude_raises_intensity_by_two(self) -> None:
        rate = 100.0
        base, zeros = self._sinusoid(10.0, 1.0, 20.0, rate)
        low = jma_instrumental_intensity(base, zeros, zeros, rate)
        high = jma_instrumental_intensity(base * 10.0, zeros, zeros, rate)
        delta = 2.0 * math.log10(high.a0_cm_s2 / low.a0_cm_s2)
        assert delta == pytest.approx(2.0, abs=1e-9)

    def test_three_components_combine_as_vector_magnitude(self) -> None:
        rate = 100.0
        single, zeros = self._sinusoid(50.0, 1.0, 20.0, rate)
        one = jma_instrumental_intensity(single, zeros, zeros, rate)
        three = jma_instrumental_intensity(single, single, single, rate)
        assert three.a0_cm_s2 == pytest.approx(math.sqrt(3.0) * one.a0_cm_s2, rel=1e-6)

    def test_low_cut_suppresses_very_long_periods(self) -> None:
        """The 0.05 Hz response must match the full analytic filter weight.

        The low-cut term alone is about 0.032 at 0.05 Hz, but the period-effect
        term amplifies by sqrt(1/f) = 4.47, so the net suppression is roughly
        0.14 rather than 0.03. Asserting the analytic product keeps the test
        honest about which term does the work.
        """

        def weight(frequency: float) -> float:
            y = frequency / 10.0
            high_cut = 1.0 / math.sqrt(
                1.0
                + 0.694 * y**2
                + 0.241 * y**4
                + 0.0557 * y**6
                + 0.009664 * y**8
                + 0.00134 * y**10
                + 0.000155 * y**12
            )
            low_cut = math.sqrt(1.0 - math.exp(-((frequency / 0.5) ** 3)))
            return math.sqrt(1.0 / frequency) * high_cut * low_cut

        rate = 100.0
        slow, zeros = self._sinusoid(100.0, 0.05, 40.0, rate)
        fast, _ = self._sinusoid(100.0, 1.0, 40.0, rate)
        slow_result = jma_instrumental_intensity(slow, zeros, zeros, rate)
        fast_result = jma_instrumental_intensity(fast, zeros, zeros, rate)

        expected_ratio = weight(0.05) / weight(1.0)
        assert expected_ratio < 0.2
        assert slow_result.a0_cm_s2 / fast_result.a0_cm_s2 == pytest.approx(
            expected_ratio, rel=0.05
        )

    def test_mismatched_component_lengths_rejected(self) -> None:
        with pytest.raises(ValueError, match="same length"):
            jma_instrumental_intensity([1.0, 2.0], [1.0], [1.0, 2.0], 100.0)

    def test_short_record_rejected(self) -> None:
        with pytest.raises(ValueError, match=r"0\.3 seconds"):
            jma_instrumental_intensity([1.0, 2.0], [1.0, 2.0], [1.0, 2.0], 100.0)

    @pytest.mark.parametrize(
        ("value", "expected"),
        [
            (0.4, "0"),
            (0.5, "1"),
            (1.5, "2"),
            (2.5, "3"),
            (3.5, "4"),
            (4.5, "5-"),
            (5.0, "5+"),
            (5.5, "6-"),
            (6.0, "6+"),
            (6.5, "7"),
            (7.3, "7"),
        ],
    )
    def test_class_boundaries(self, value: float, expected: str) -> None:
        assert jma_class(value) == expected

    def test_product_is_labeled_finalized_not_causal(self) -> None:
        rate = 100.0
        east, zeros = self._sinusoid(80.0, 1.0, 20.0, rate)
        described = jma_instrumental_intensity(east, zeros, zeros, rate).describe()
        assert described["status"] == "finalized_reference"
        assert described["scale"] == "JMA_instrumental_intensity"


def test_mmi_and_jma_are_distinct_types() -> None:
    """The two scales must not be structurally interchangeable."""
    # Compare field names rather than object identity: the point is that the
    # payloads differ, not merely that two class objects are distinct.
    assert {f.name for f in fields(MmiEstimate)} != {
        f.name for f in fields(JmaIntensity)
    }
    rate = 100.0
    count = int(rate * 20)
    time = np.arange(count) / rate
    east = 80.0 * np.sin(2.0 * math.pi * time)
    zeros = np.zeros(count)
    jma = jma_instrumental_intensity(east, zeros, zeros, rate).describe()
    mmi = mmi_from_pga(80.0).describe()
    assert jma["scale"] != mmi["scale"]
