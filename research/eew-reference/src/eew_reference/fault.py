"""Fault and rupture reference geometry.

Coordinate convention
---------------------
Strike is measured clockwise from north in degrees. Dip is measured downward
from horizontal, to the right of the strike direction. Along-strike coordinate
``s`` and down-dip coordinate ``d`` are both measured in km from the fault
centre, so ``s`` spans ``[-length/2, +length/2]`` and ``d`` spans
``[-width/2, +width/2]``.

Rupture onset for a patch is the fault-plane distance from the hypocentre
divided by the rupture velocity. This is a deterministic reference for a
growing rupture; it is not an inferred kinematic rupture model.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Literal

from .geometry import GeoPoint, offset_to_geopoint

SourceRepresentation = Literal[
    "unknown_tentative",
    "point_source",
    "line_source",
    "rectangular_finite_fault",
    "multi_segment_finite_fault",
    "external_reviewed_source",
]


@dataclass(frozen=True, slots=True)
class FaultPatch:
    """One discretized element of a rectangular fault plane."""

    patch_id: str
    along_index: int
    down_index: int
    along_strike_km: float
    down_dip_km: float
    center: GeoPoint
    rupture_onset_s: float


@dataclass(frozen=True, slots=True)
class RectangularFault:
    """A planar rectangular rupture surface with a hypocentre on the plane."""

    center: GeoPoint
    strike_deg: float
    dip_deg: float
    length_km: float
    width_km: float
    hypocenter_along_fraction: float
    hypocenter_down_fraction: float
    rupture_velocity_km_s: float

    def __post_init__(self) -> None:
        """Reject geometries that cannot describe a physical rupture surface."""
        if self.length_km <= 0.0 or self.width_km <= 0.0:
            message = "fault length and width must be positive"
            raise ValueError(message)
        if not 0.0 <= self.dip_deg <= 90.0:
            message = f"dip must lie in [0, 90] degrees: {self.dip_deg}"
            raise ValueError(message)
        if self.rupture_velocity_km_s <= 0.0:
            message = "rupture velocity must be positive"
            raise ValueError(message)
        for name, fraction in (
            ("hypocenter_along_fraction", self.hypocenter_along_fraction),
            ("hypocenter_down_fraction", self.hypocenter_down_fraction),
        ):
            if not 0.0 <= fraction <= 1.0:
                message = f"{name} must lie in [0, 1]: {fraction}"
                raise ValueError(message)

    @property
    def hypocenter_along_km(self) -> float:
        """Along-strike hypocentre coordinate in km from the fault centre."""
        return (self.hypocenter_along_fraction - 0.5) * self.length_km

    @property
    def hypocenter_down_km(self) -> float:
        """Down-dip hypocentre coordinate in km from the fault centre."""
        return (self.hypocenter_down_fraction - 0.5) * self.width_km

    def plane_point(self, along_strike_km: float, down_dip_km: float) -> GeoPoint:
        """Map plane coordinates to a geographic position."""
        strike = math.radians(self.strike_deg)
        dip = math.radians(self.dip_deg)
        east = along_strike_km * math.sin(strike) + down_dip_km * math.cos(
            strike
        ) * math.cos(dip)
        north = along_strike_km * math.cos(strike) - down_dip_km * math.sin(
            strike
        ) * math.cos(dip)
        depth = self.center.depth_km + down_dip_km * math.sin(dip)
        if depth < 0.0:
            message = (
                "fault geometry places a patch above the free surface: "
                f"depth {depth:.6f} km"
            )
            raise ValueError(message)
        return offset_to_geopoint(self.center, east, north, depth)

    @property
    def hypocenter(self) -> GeoPoint:
        """Geographic position of the hypocentre on the fault plane."""
        return self.plane_point(self.hypocenter_along_km, self.hypocenter_down_km)

    def discretize(self, along_count: int, down_count: int) -> list[FaultPatch]:
        """Return patches in row-major order, down-dip rows outermost.

        Patch identity is stable for a given ``(along_count, down_count)`` pair
        so that a rupture-progress frame can reference the same patch across
        revisions.
        """
        if along_count < 1 or down_count < 1:
            message = "patch counts must be positive"
            raise ValueError(message)
        along_step = self.length_km / along_count
        down_step = self.width_km / down_count
        patches: list[FaultPatch] = []
        for down_index in range(down_count):
            down_km = -self.width_km / 2.0 + (down_index + 0.5) * down_step
            for along_index in range(along_count):
                along_km = -self.length_km / 2.0 + (along_index + 0.5) * along_step
                plane_distance = math.hypot(
                    along_km - self.hypocenter_along_km,
                    down_km - self.hypocenter_down_km,
                )
                patches.append(
                    FaultPatch(
                        patch_id=f"p{down_index:03d}-{along_index:03d}",
                        along_index=along_index,
                        down_index=down_index,
                        along_strike_km=along_km,
                        down_dip_km=down_km,
                        center=self.plane_point(along_km, down_km),
                        rupture_onset_s=plane_distance / self.rupture_velocity_km_s,
                    )
                )
        return patches


def ruptured_patches(
    patches: list[FaultPatch], elapsed_s: float
) -> list[tuple[str, Literal["ruptured", "unruptured"]]]:
    """Classify patches as ruptured or unruptured at ``elapsed_s``.

    The reference model has no onset uncertainty, so it never emits the
    ``uncertain`` state that the production contract also supports.
    """
    return [
        (
            patch.patch_id,
            "ruptured" if patch.rupture_onset_s <= elapsed_s else "unruptured",
        )
        for patch in patches
    ]
