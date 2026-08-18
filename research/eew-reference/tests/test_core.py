"""Tests for canonical encoding, geometry, fault geometry, and grids."""

from __future__ import annotations

import math

import pytest

from eew_reference.canonical import canonical_json, canonical_sha256, canonicalize
from eew_reference.fault import RectangularFault, ruptured_patches
from eew_reference.geometry import (
    GeoPoint,
    great_circle_km,
    local_offset_km,
    offset_to_geopoint,
    slant_distance_km,
)
from eew_reference.grids import Grid


class TestCanonical:
    def test_keys_are_sorted_and_floats_rounded(self) -> None:
        text = canonical_json({"b": 1.0000000000001, "a": 2})
        assert text == '{"a":2,"b":1.0}'

    def test_negative_zero_normalizes(self) -> None:
        assert canonical_json({"v": -0.0}) == '{"v":0.0}'

    def test_non_finite_is_rejected(self) -> None:
        with pytest.raises(ValueError, match="non-finite"):
            canonicalize({"v": float("nan")})
        with pytest.raises(ValueError, match="non-finite"):
            canonicalize({"v": float("inf")})

    def test_hash_is_stable_across_key_insertion_order(self) -> None:
        first = canonical_sha256({"a": 1, "b": [1.5, 2.5]})
        second = canonical_sha256({"b": [1.5, 2.5], "a": 1})
        assert first == second

    def test_unsupported_type_rejected(self) -> None:
        with pytest.raises(TypeError, match="unsupported type"):
            canonicalize({"v": object()})


class TestGeometry:
    def test_great_circle_known_separation(self) -> None:
        # One degree of latitude is close to 111.19 km on this sphere.
        a = GeoPoint(35.0, -117.0)
        b = GeoPoint(36.0, -117.0)
        assert great_circle_km(a, b) == pytest.approx(111.195, abs=0.01)

    def test_identical_points_are_zero(self) -> None:
        a = GeoPoint(34.5, -118.2)
        assert great_circle_km(a, a) == pytest.approx(0.0, abs=1e-12)

    def test_slant_distance_uses_depth(self) -> None:
        a = GeoPoint(35.0, -117.0, 0.0)
        b = GeoPoint(35.0, -117.0, 10.0)
        assert slant_distance_km(a, b) == pytest.approx(10.0, abs=1e-9)

    def test_offset_round_trip(self) -> None:
        origin = GeoPoint(35.77, -117.60)
        target = offset_to_geopoint(origin, 12.0, -8.0, 3.0)
        east, north = local_offset_km(origin, target)
        assert east == pytest.approx(12.0, abs=1e-6)
        assert north == pytest.approx(-8.0, abs=1e-6)

    def test_invalid_coordinates_rejected(self) -> None:
        with pytest.raises(ValueError, match="latitude"):
            GeoPoint(91.0, 0.0)
        with pytest.raises(ValueError, match="longitude"):
            GeoPoint(0.0, 181.0)


class TestRectangularFault:
    def _fault(self) -> RectangularFault:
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

    def test_patch_count_and_stable_identity(self) -> None:
        patches = self._fault().discretize(20, 6)
        assert len(patches) == 120
        assert patches[0].patch_id == "p000-000"
        assert patches[-1].patch_id == "p005-019"
        assert len({patch.patch_id for patch in patches}) == 120

    def test_identity_is_reproducible(self) -> None:
        first = self._fault().discretize(20, 6)
        second = self._fault().discretize(20, 6)
        assert [p.patch_id for p in first] == [p.patch_id for p in second]
        assert [p.rupture_onset_s for p in first] == [p.rupture_onset_s for p in second]

    def test_rupture_onset_grows_with_plane_distance(self) -> None:
        fault = self._fault()
        patches = fault.discretize(20, 6)
        onsets = {p.patch_id: p.rupture_onset_s for p in patches}
        assert min(onsets.values()) >= 0.0
        # The patch nearest the hypocentre ruptures first.
        nearest = min(
            patches,
            key=lambda p: math.hypot(
                p.along_strike_km - fault.hypocenter_along_km,
                p.down_dip_km - fault.hypocenter_down_km,
            ),
        )
        assert nearest.rupture_onset_s == pytest.approx(min(onsets.values()))

    def test_onset_matches_plane_distance_over_velocity(self) -> None:
        fault = self._fault()
        for patch in fault.discretize(5, 3):
            expected = (
                math.hypot(
                    patch.along_strike_km - fault.hypocenter_along_km,
                    patch.down_dip_km - fault.hypocenter_down_km,
                )
                / fault.rupture_velocity_km_s
            )
            assert patch.rupture_onset_s == pytest.approx(expected, rel=1e-12)

    def test_vertical_fault_down_dip_is_straight_down(self) -> None:
        fault = RectangularFault(
            center=GeoPoint(35.0, -117.0, 10.0),
            strike_deg=0.0,
            dip_deg=90.0,
            length_km=10.0,
            width_km=4.0,
            hypocenter_along_fraction=0.5,
            hypocenter_down_fraction=0.5,
            rupture_velocity_km_s=3.0,
        )
        deeper = fault.plane_point(0.0, 2.0)
        assert deeper.depth_km == pytest.approx(12.0, abs=1e-9)
        assert deeper.latitude_deg == pytest.approx(35.0, abs=1e-9)

    def test_rupture_state_partitions_patches(self) -> None:
        fault = self._fault()
        patches = fault.discretize(20, 6)
        state = ruptured_patches(patches, 4.0)
        assert len(state) == len(patches)
        for patch, (identity, label) in zip(patches, state, strict=True):
            assert identity == patch.patch_id
            expected = "ruptured" if patch.rupture_onset_s <= 4.0 else "unruptured"
            assert label == expected

    def test_invalid_geometry_rejected(self) -> None:
        with pytest.raises(ValueError, match="positive"):
            RectangularFault(
                center=GeoPoint(35.0, -117.0, 5.0),
                strike_deg=0.0,
                dip_deg=90.0,
                length_km=0.0,
                width_km=4.0,
                hypocenter_along_fraction=0.5,
                hypocenter_down_fraction=0.5,
                rupture_velocity_km_s=3.0,
            )

    def test_patch_above_free_surface_rejected(self) -> None:
        fault = RectangularFault(
            center=GeoPoint(35.0, -117.0, 1.0),
            strike_deg=0.0,
            dip_deg=90.0,
            length_km=10.0,
            width_km=10.0,
            hypocenter_along_fraction=0.5,
            hypocenter_down_fraction=0.5,
            rupture_velocity_km_s=3.0,
        )
        with pytest.raises(ValueError, match="free surface"):
            fault.discretize(2, 2)


class TestGrid:
    def _grid(self) -> Grid:
        return Grid(
            grid_id="test",
            min_latitude_deg=35.0,
            max_latitude_deg=36.0,
            min_longitude_deg=-118.0,
            max_longitude_deg=-117.0,
            rows=4,
            columns=4,
        )

    def test_row_zero_is_northernmost(self) -> None:
        grid = self._grid()
        top, _ = grid.cell_center(0, 0)
        bottom, _ = grid.cell_center(3, 0)
        assert top > bottom
        assert top == pytest.approx(35.875)
        assert bottom == pytest.approx(35.125)

    def test_column_zero_is_westernmost(self) -> None:
        grid = self._grid()
        _, west = grid.cell_center(0, 0)
        _, east = grid.cell_center(0, 3)
        assert west < east
        assert west == pytest.approx(-117.875)

    def test_cells_iterate_in_row_major_order(self) -> None:
        grid = self._grid()
        cells = list(grid.cells())
        assert len(cells) == grid.cell_count == 16
        assert cells[0][:2] == (0, 0)
        assert cells[1][:2] == (0, 1)
        assert cells[4][:2] == (1, 0)

    def test_out_of_range_cell_rejected(self) -> None:
        with pytest.raises(IndexError):
            self._grid().cell_center(4, 0)

    def test_inverted_bounds_rejected(self) -> None:
        with pytest.raises(ValueError, match="latitude bounds"):
            Grid(
                grid_id="bad",
                min_latitude_deg=36.0,
                max_latitude_deg=35.0,
                min_longitude_deg=-118.0,
                max_longitude_deg=-117.0,
                rows=2,
                columns=2,
            )

    def test_describe_declares_ordering(self) -> None:
        described = self._grid().describe()
        assert described["row_order"] == "north_to_south"
        assert described["column_order"] == "west_to_east"
