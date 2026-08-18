"""Tests for arrival fields, ground-motion products, injection, and scenario."""

from __future__ import annotations

import math

import pytest

from eew_reference.arrivals import (
    VelocityModel,
    finite_fault_arrival_field,
    point_source_arrival_field,
)
from eew_reference.fault import RectangularFault
from eew_reference.fields import (
    GroundMotionGrid,
    StationObservation,
    SyntheticAttenuation,
    conservative_envelope_grid,
    direct_observed_nowcast_grid,
    observation_updated_grid,
    source_prediction_grid,
)
from eew_reference.geometry import GeoPoint, great_circle_km
from eew_reference.grids import Grid
from eew_reference.injection import FaultOperation, Packet, inject
from eew_reference.scenario import FROZEN_ELAPSED_S, build_scenario
from eew_reference.sources import OriginTimeDistribution, SourceRevision


def small_grid() -> Grid:
    return Grid(
        grid_id="small",
        min_latitude_deg=35.4,
        max_latitude_deg=36.1,
        min_longitude_deg=-118.0,
        max_longitude_deg=-117.2,
        rows=6,
        columns=6,
    )


def model() -> VelocityModel:
    return VelocityModel("test-model", 6.1, 3.55, 0.06)


def fault() -> RectangularFault:
    return RectangularFault(
        center=GeoPoint(35.77, -117.60, 8.0),
        strike_deg=320.0,
        dip_deg=85.0,
        length_km=40.0,
        width_km=12.0,
        hypocenter_along_fraction=0.3,
        hypocenter_down_fraction=0.55,
        rupture_velocity_km_s=2.8,
    )


class TestArrivalFields:
    def test_point_source_matches_distance_over_velocity(self) -> None:
        grid = small_grid()
        hypocenter = GeoPoint(35.77, -117.60, 8.0)
        field = point_source_arrival_field(
            product_id="p",
            source_revision_id="r",
            phase="P",
            hypocenter=hypocenter,
            origin_time_s=0.0,
            model=model(),
            grid=grid,
        )
        for index, (_r, _c, latitude, longitude) in enumerate(grid.cells()):
            site = GeoPoint(latitude, longitude, 0.0)
            distance = math.hypot(great_circle_km(hypocenter, site), 8.0)
            assert field.nominal_s[index] == pytest.approx(distance / 6.1, rel=1e-12)

    def test_uncertainty_brackets_the_nominal_surface(self) -> None:
        grid = small_grid()
        field = point_source_arrival_field(
            product_id="p",
            source_revision_id="r",
            phase="S",
            hypocenter=GeoPoint(35.77, -117.60, 8.0),
            origin_time_s=0.0,
            model=model(),
            grid=grid,
        )
        for early, nominal, late in zip(
            field.earliest_s, field.nominal_s, field.latest_s, strict=True
        ):
            assert early <= nominal <= late

    def test_s_arrives_after_p(self) -> None:
        grid = small_grid()
        hypocenter = GeoPoint(35.77, -117.60, 8.0)
        p_field = point_source_arrival_field(
            product_id="x",
            source_revision_id="r",
            phase="P",
            hypocenter=hypocenter,
            origin_time_s=0.0,
            model=model(),
            grid=grid,
        )
        s_field = point_source_arrival_field(
            product_id="x",
            source_revision_id="r",
            phase="S",
            hypocenter=hypocenter,
            origin_time_s=0.0,
            model=model(),
            grid=grid,
        )
        for p_time, s_time in zip(p_field.nominal_s, s_field.nominal_s, strict=True):
            assert s_time > p_time

    def test_finite_fault_is_never_later_than_its_hypocentral_patch(self) -> None:
        """Minimizing over patches can only pull arrivals earlier."""
        grid = small_grid()
        patches = fault().discretize(10, 3)
        field = finite_fault_arrival_field(
            product_id="f",
            source_revision_id="r",
            phase="P",
            patches=patches,
            origin_time_s=0.0,
            model=model(),
            grid=grid,
        )
        for index, (_r, _c, latitude, longitude) in enumerate(grid.cells()):
            site = GeoPoint(latitude, longitude, 0.0)
            worst = min(
                patch.rupture_onset_s
                + math.hypot(
                    great_circle_km(patch.center, site),
                    patch.center.depth_km,
                )
                / 6.1
                for patch in patches
            )
            assert field.nominal_s[index] == pytest.approx(worst, rel=1e-9)

    def test_controlling_patch_is_recorded(self) -> None:
        grid = small_grid()
        patches = fault().discretize(10, 3)
        field = finite_fault_arrival_field(
            product_id="f",
            source_revision_id="r",
            phase="P",
            patches=patches,
            origin_time_s=0.0,
            model=model(),
            grid=grid,
        )
        identifiers = {patch.patch_id for patch in patches}
        assert all(value in identifiers for value in field.controlling_patch_id)
        # A 40 km rupture should not be controlled by a single patch everywhere.
        assert len(set(field.controlling_patch_id)) > 1

    def test_empty_patch_list_rejected(self) -> None:
        with pytest.raises(ValueError, match="at least one patch"):
            finite_fault_arrival_field(
                product_id="f",
                source_revision_id="r",
                phase="P",
                patches=[],
                origin_time_s=0.0,
                model=model(),
                grid=small_grid(),
            )

    def test_velocity_model_validation(self) -> None:
        with pytest.raises(ValueError, match="S velocity"):
            VelocityModel("bad", 3.0, 6.0, 0.05)
        with pytest.raises(ValueError, match="positive"):
            VelocityModel("bad", 0.0, -1.0, 0.05)

    def test_field_declares_it_is_not_a_shaking_contour(self) -> None:
        described = point_source_arrival_field(
            product_id="p",
            source_revision_id="r",
            phase="P",
            hypocenter=GeoPoint(35.77, -117.60, 8.0),
            origin_time_s=0.0,
            model=model(),
            grid=small_grid(),
        ).describe()
        assert "not a shaking" in str(described["interpretation"])


class TestGroundMotionProducts:
    def _observations(self) -> list[StationObservation]:
        return [
            StationObservation(
                observation_id=f"obs-{index}",
                station_id=f"S{index}",
                location=GeoPoint(latitude, longitude, 0.0),
                measure="PGA",
                units="cm/s^2",
                value=value,
                sigma_ln=0.35,
                data_age_s=1.0 + index,
            )
            for index, (latitude, longitude, value) in enumerate(
                [(35.8, -117.6, 120.0), (35.6, -117.4, 60.0), (36.0, -117.8, 30.0)]
            )
        ]

    def _prior(self) -> GroundMotionGrid:
        return source_prediction_grid(
            product_id="prior",
            source_revision_id="r3",
            hypocenter=GeoPoint(35.77, -117.60, 8.0),
            magnitude=6.6,
            grid=small_grid(),
            model=SyntheticAttenuation(),
            data_age_s=1.0,
        )

    def test_prediction_decays_with_distance(self) -> None:
        grid = small_grid()
        prior = self._prior()
        hypocenter = GeoPoint(35.77, -117.60, 8.0)
        pairs = []
        for index, (_r, _c, latitude, longitude) in enumerate(grid.cells()):
            distance = great_circle_km(hypocenter, GeoPoint(latitude, longitude, 0.0))
            pairs.append((distance, prior.values[index]))
        pairs.sort()
        assert pairs[0][1] > pairs[-1][1]

    def test_product_kinds_stay_distinct(self) -> None:
        prior = self._prior()
        observations = self._observations()
        updated = observation_updated_grid(
            product_id="upd", prior=prior, observations=observations
        )
        nowcast = direct_observed_nowcast_grid(
            product_id="now", grid=small_grid(), observations=observations
        )
        envelope = conservative_envelope_grid(
            product_id="env", grids=[prior, updated, nowcast]
        )
        kinds = {
            prior.product_kind,
            updated.product_kind,
            nowcast.product_kind,
            envelope.product_kind,
        }
        assert kinds == {
            "source_prediction",
            "observation_updated",
            "direct_observed_nowcast",
            "fused",
        }

    def test_update_reduces_uncertainty_near_observations(self) -> None:
        prior = self._prior()
        updated = observation_updated_grid(
            product_id="upd",
            prior=prior,
            observations=self._observations(),
            model=SyntheticAttenuation(),
        )
        assert min(updated.sigma_ln) < SyntheticAttenuation().sigma_ln
        assert all(value >= 0.0 for value in updated.sigma_ln)

    def test_update_moves_field_toward_observations(self) -> None:
        prior = self._prior()
        observations = self._observations()
        updated = observation_updated_grid(
            product_id="upd", prior=prior, observations=observations
        )
        grid = small_grid()
        target = observations[0]
        nearest = min(
            range(grid.cell_count),
            key=lambda index: great_circle_km(
                GeoPoint(
                    *grid.cell_center(index // grid.columns, index % grid.columns)
                ),
                target.location,
            ),
        )
        assert abs(updated.values[nearest] - target.value) < abs(
            prior.values[nearest] - target.value
        )

    def test_nowcast_needs_no_source_revision(self) -> None:
        nowcast = direct_observed_nowcast_grid(
            product_id="now", grid=small_grid(), observations=self._observations()
        )
        assert nowcast.source_revision_id is None
        assert "plum_inspired" in nowcast.model_id
        assert "JMA" not in nowcast.model_id

    def test_envelope_is_cellwise_maximum_and_named(self) -> None:
        prior = self._prior()
        observations = self._observations()
        nowcast = direct_observed_nowcast_grid(
            product_id="now", grid=small_grid(), observations=observations
        )
        envelope = conservative_envelope_grid(product_id="env", grids=[prior, nowcast])
        for index in range(small_grid().cell_count):
            assert envelope.values[index] == max(
                prior.values[index], nowcast.values[index]
            )
        assert envelope.model_id == "named_conservative_envelope_max"

    def test_envelope_requires_matching_grids(self) -> None:
        prior = self._prior()
        other = source_prediction_grid(
            product_id="other",
            source_revision_id="r3",
            hypocenter=GeoPoint(35.77, -117.60, 8.0),
            magnitude=6.6,
            grid=Grid(
                grid_id="different",
                min_latitude_deg=35.0,
                max_latitude_deg=36.0,
                min_longitude_deg=-118.0,
                max_longitude_deg=-117.0,
                rows=3,
                columns=3,
            ),
            model=SyntheticAttenuation(),
            data_age_s=1.0,
        )
        with pytest.raises(ValueError, match="one grid definition"):
            conservative_envelope_grid(product_id="env", grids=[prior, other])

    def test_grid_declares_development_qualification(self) -> None:
        assert self._prior().describe()["qualification"] == "development_unqualified"

    def test_empty_observations_rejected(self) -> None:
        with pytest.raises(ValueError, match="at least one observation"):
            observation_updated_grid(
                product_id="upd", prior=self._prior(), observations=[]
            )


class TestSourceRevision:
    def _origin(self) -> OriginTimeDistribution:
        return OriginTimeDistribution(0.0, -0.5, 0.5)

    def test_unavailable_magnitude_cannot_carry_a_value(self) -> None:
        with pytest.raises(ValueError, match="cannot carry a magnitude"):
            SourceRevision(
                product_id="e",
                revision=1,
                representation="point_source",
                effective_time_s=1.0,
                generated_time_s=1.0,
                origin_time=self._origin(),
                hypocenter=GeoPoint(35.0, -117.0, 8.0),
                horizontal_uncertainty_km=5.0,
                depth_uncertainty_km=5.0,
                magnitude_state="unavailable",
                magnitude=5.0,
                magnitude_scale="x",
                lifecycle="growing",
                evidence_class="synthetic_reference",
            )

    def test_magnitude_requires_a_scale(self) -> None:
        with pytest.raises(ValueError, match="explicit scale"):
            SourceRevision(
                product_id="e",
                revision=1,
                representation="point_source",
                effective_time_s=1.0,
                generated_time_s=1.0,
                origin_time=self._origin(),
                hypocenter=GeoPoint(35.0, -117.0, 8.0),
                horizontal_uncertainty_km=5.0,
                depth_uncertainty_km=5.0,
                magnitude_state="provisional_uncalibrated",
                magnitude=5.0,
                lifecycle="growing",
                evidence_class="synthetic_reference",
            )

    def test_finite_representation_requires_geometry(self) -> None:
        with pytest.raises(ValueError, match="requires a fault"):
            SourceRevision(
                product_id="e",
                revision=1,
                representation="rectangular_finite_fault",
                effective_time_s=1.0,
                generated_time_s=1.0,
                origin_time=self._origin(),
                hypocenter=GeoPoint(35.0, -117.0, 8.0),
                horizontal_uncertainty_km=5.0,
                depth_uncertainty_km=5.0,
                magnitude_state="unavailable",
                lifecycle="growing",
                evidence_class="synthetic_reference",
            )

    def test_origin_interval_must_bracket_nominal(self) -> None:
        with pytest.raises(ValueError, match="bracket"):
            OriginTimeDistribution(0.0, 0.5, 1.0)


class TestInjection:
    def _packets(self, count: int = 6) -> list[Packet]:
        return [
            Packet(
                packet_id=f"pkt-{index}",
                provider="alpha",
                station="S1",
                channel="HHZ",
                start_time_s=float(index),
                sample_rate_hz=100.0,
                samples=(1.0, 2.0, 3.0),
                metadata_epoch_id="epoch-1",
                orientation_azimuth_deg=0.0,
            )
            for index in range(count)
        ]

    def test_drop_removes_and_records(self) -> None:
        result = inject(self._packets(), [FaultOperation(kind="drop", stride=2)])
        assert len(result.packets) == 3
        assert len(result.ledger) == 3
        assert all(entry.kind == "drop" for entry in result.ledger)

    def test_duplicate_adds_a_marked_copy(self) -> None:
        result = inject(self._packets(2), [FaultOperation(kind="duplicate", stride=1)])
        assert len(result.packets) == 4
        assert any(packet.packet_id.endswith("-dup") for packet in result.packets)

    def test_gain_error_scales_samples_and_gain(self) -> None:
        result = inject(
            self._packets(1), [FaultOperation(kind="gain_error", magnitude=2.0)]
        )
        assert result.packets[0].samples == (2.0, 4.0, 6.0)
        assert result.packets[0].gain == pytest.approx(2.0)

    def test_clipping_counts_affected_samples(self) -> None:
        result = inject(
            self._packets(1), [FaultOperation(kind="clipping", magnitude=2.0)]
        )
        assert result.packets[0].samples == (1.0, 2.0, 2.0)
        assert result.ledger[0].detail["clipped_samples"] == 1

    def test_stuck_samples_hold_the_first_value(self) -> None:
        result = inject(self._packets(1), [FaultOperation(kind="stuck_samples")])
        assert result.packets[0].samples == (1.0, 1.0, 1.0)

    def test_wrong_orientation_keeps_the_true_azimuth_in_the_ledger(self) -> None:
        result = inject(
            self._packets(1),
            [FaultOperation(kind="wrong_orientation", magnitude=90.0)],
        )
        assert result.packets[0].orientation_azimuth_deg == pytest.approx(90.0)
        assert result.ledger[0].detail["true_azimuth_deg"] == pytest.approx(0.0)

    def test_clock_shift_moves_start_time(self) -> None:
        result = inject(
            self._packets(1), [FaultOperation(kind="clock_shift", magnitude=0.25)]
        )
        assert result.packets[0].start_time_s == pytest.approx(0.25)

    def test_reorder_moves_a_packet_within_the_window(self) -> None:
        result = inject(
            self._packets(6),
            [FaultOperation(kind="bounded_reorder", stride=6, magnitude=2)],
        )
        assert [packet.packet_id for packet in result.packets][:3] == [
            "pkt-1",
            "pkt-2",
            "pkt-0",
        ]
        assert result.ledger[0].kind == "bounded_reorder"

    def test_selection_can_target_one_station(self) -> None:
        packets = [
            *self._packets(2),
            Packet(
                packet_id="other",
                provider="beta",
                station="S2",
                channel="HHZ",
                start_time_s=0.0,
                sample_rate_hz=100.0,
                samples=(1.0,),
                metadata_epoch_id="epoch-1",
                orientation_azimuth_deg=0.0,
            ),
        ]
        result = inject(packets, [FaultOperation(kind="drop", station="S2")])
        assert [packet.packet_id for packet in result.packets] == ["pkt-0", "pkt-1"]

    def test_ledger_hash_is_deterministic_and_change_sensitive(self) -> None:
        first = inject(self._packets(), [FaultOperation(kind="drop", stride=2)])
        second = inject(self._packets(), [FaultOperation(kind="drop", stride=2)])
        third = inject(self._packets(), [FaultOperation(kind="drop", stride=3)])
        assert first.ledger_hash() == second.ledger_hash()
        assert first.ledger_hash() != third.ledger_hash()

    def test_no_operations_leaves_an_empty_ledger(self) -> None:
        result = inject(self._packets(), [])
        assert result.ledger == []
        assert result.ledger_hash() == inject(self._packets(), []).ledger_hash()


class TestScenario:
    def test_regeneration_is_byte_identical(self) -> None:
        first = build_scenario()
        second = build_scenario()
        assert first.canonical_hash == second.canonical_hash

    def test_meets_the_declared_vector_requirements(self) -> None:
        body = build_scenario().body
        assert len(body["stations"]) >= 6
        assert len(body["providers"]) >= 2
        representations = [r["representation"] for r in body["source_revisions"]]
        assert representations == [
            "point_source",
            "line_source",
            "rectangular_finite_fault",
        ]
        phases = {field["phase"] for field in body["arrival_fields"]}
        assert phases == {"P", "S"}

    def test_all_twelve_fault_kinds_are_exercised(self) -> None:
        body = build_scenario().body
        kinds = {entry["kind"] for entry in body["fault_injection_ledger"]}
        assert kinds == {
            "drop",
            "duplicate",
            "delay",
            "bounded_reorder",
            "clock_shift",
            "component_outage",
            "provider_outage",
            "gain_error",
            "wrong_orientation",
            "metadata_epoch_mismatch",
            "clipping",
            "stuck_samples",
        }

    def test_product_kinds_are_all_present_and_tagged(self) -> None:
        body = build_scenario().body
        kinds = [grid["product_kind"] for grid in body["ground_motion_grids"]]
        assert set(kinds) == {
            "source_prediction",
            "observation_updated",
            "direct_observed_nowcast",
            "fused",
        }
        assert all(grid["product_kind"] for grid in body["ground_motion_grids"])

    def test_has_extrapolated_and_stale_cells(self) -> None:
        body = build_scenario().body
        nowcast = next(
            grid
            for grid in body["ground_motion_grids"]
            if grid["product_kind"] == "direct_observed_nowcast"
        )
        assert any(nowcast["extrapolated"])
        assert any(
            observation["quality"] == "stale"
            for observation in body["station_observations"]
        )

    def test_rupture_is_partially_complete_at_the_frozen_time(self) -> None:
        body = build_scenario().body
        states = [patch["state"] for patch in body["rupture_progress"]["patches"]]
        assert "ruptured" in states
        assert "unruptured" in states
        assert body["rupture_progress"]["elapsed_s"] == FROZEN_ELAPSED_S

    def test_hypothesis_cancellation_is_represented(self) -> None:
        body = build_scenario().body
        lifecycles = {h["lifecycle"] for h in body["event_hypotheses"]}
        assert "cancelled" in lifecycles

    def test_claim_boundary_is_present_and_negative(self) -> None:
        boundary = build_scenario().body["claim_boundary"]
        assert boundary["experimental"] is True
        assert boundary["official_warning_source"] is False
        assert boundary["calibrated_regional_model"] is False

    def test_describe_attaches_the_hash(self) -> None:
        scenario = build_scenario()
        assert scenario.describe()["canonical_sha256"] == scenario.canonical_hash
