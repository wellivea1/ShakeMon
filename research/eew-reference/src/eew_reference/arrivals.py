"""P- and S-arrival time fields.

The authoritative product is an arrival-time field, not a drawn circle. For a
finite fault the first arrival at a site is the minimum over rupture patches of
the patch rupture onset plus the phase travel time from that patch to the site.
A point-source constant-velocity circle is an early display fallback only.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Literal

from .fault import FaultPatch, SourceRepresentation
from .geometry import GeoPoint, slant_distance_km
from .grids import Grid

Phase = Literal["P", "S"]


@dataclass(frozen=True, slots=True)
class VelocityModel:
    """A constant-velocity regional reference model with declared uncertainty.

    This is deliberately the simplest defensible model. It exists to pin units,
    ordering, and uncertainty plumbing, not to represent Southern California
    structure. A production model replaces it while keeping the contract.
    """

    model_id: str
    p_velocity_km_s: float
    s_velocity_km_s: float
    fractional_uncertainty: float

    def __post_init__(self) -> None:
        """Reject non-physical velocities or uncertainties."""
        if self.p_velocity_km_s <= 0.0 or self.s_velocity_km_s <= 0.0:
            message = "phase velocities must be positive"
            raise ValueError(message)
        if self.s_velocity_km_s >= self.p_velocity_km_s:
            message = "S velocity must be lower than P velocity"
            raise ValueError(message)
        if not 0.0 <= self.fractional_uncertainty < 1.0:
            message = "fractional uncertainty must lie in [0, 1)"
            raise ValueError(message)

    def velocity(self, phase: Phase) -> float:
        """Nominal velocity for the given phase in km/s."""
        return self.p_velocity_km_s if phase == "P" else self.s_velocity_km_s


@dataclass(frozen=True, slots=True)
class ArrivalField:
    """An arrival-time field with earliest, nominal, and latest surfaces."""

    product_id: str
    source_revision_id: str
    phase: Phase
    source_representation: SourceRepresentation
    velocity_model_id: str
    grid: Grid
    earliest_s: list[float]
    nominal_s: list[float]
    latest_s: list[float]
    controlling_patch_id: list[str | None]
    extrapolated: list[bool]
    evidence_class: str

    def describe(self) -> dict[str, object]:
        """Return the serializable arrival-field product."""
        return {
            "schema_version": "eew.reference.arrival-field/1",
            "product_id": self.product_id,
            "source_revision_id": self.source_revision_id,
            "phase": self.phase,
            "source_representation": self.source_representation,
            "velocity_model_id": self.velocity_model_id,
            "grid": self.grid.describe(),
            "earliest_s": self.earliest_s,
            "nominal_s": self.nominal_s,
            "latest_s": self.latest_s,
            "controlling_patch_id": self.controlling_patch_id,
            "extrapolated": self.extrapolated,
            "evidence_class": self.evidence_class,
            "uncertainty_basis": "constant fractional velocity uncertainty",
            "interpretation": (
                "first-arrival time estimate with uncertainty; not a shaking "
                "contour and not an equal-amplitude front"
            ),
        }


def point_source_arrival_field(
    *,
    product_id: str,
    source_revision_id: str,
    phase: Phase,
    hypocenter: GeoPoint,
    origin_time_s: float,
    model: VelocityModel,
    grid: Grid,
    evidence_class: str = "synthetic_reference",
) -> ArrivalField:
    """Arrival field for a point source under a constant-velocity model."""
    nominal_velocity = model.velocity(phase)
    fast = nominal_velocity * (1.0 + model.fractional_uncertainty)
    slow = nominal_velocity * (1.0 - model.fractional_uncertainty)

    earliest: list[float] = []
    nominal: list[float] = []
    latest: list[float] = []
    for _row, _column, latitude, longitude in grid.cells():
        site = GeoPoint(latitude, longitude, 0.0)
        distance = slant_distance_km(hypocenter, site)
        earliest.append(origin_time_s + distance / fast)
        nominal.append(origin_time_s + distance / nominal_velocity)
        latest.append(origin_time_s + distance / slow)

    return ArrivalField(
        product_id=product_id,
        source_revision_id=source_revision_id,
        phase=phase,
        source_representation="point_source",
        velocity_model_id=model.model_id,
        grid=grid,
        earliest_s=earliest,
        nominal_s=nominal,
        latest_s=latest,
        controlling_patch_id=[None] * grid.cell_count,
        extrapolated=[False] * grid.cell_count,
        evidence_class=evidence_class,
    )


def finite_fault_arrival_field(
    *,
    product_id: str,
    source_revision_id: str,
    phase: Phase,
    patches: list[FaultPatch],
    origin_time_s: float,
    model: VelocityModel,
    grid: Grid,
    evidence_class: str = "synthetic_reference",
) -> ArrivalField:
    """Arrival field for a finite fault, minimizing over rupture patches.

    The controlling patch is recorded per cell so the UI can make the
    responsible source element inspectable rather than presenting an
    unexplained noncircular front.
    """
    if not patches:
        message = "finite-fault arrival field requires at least one patch"
        raise ValueError(message)

    nominal_velocity = model.velocity(phase)
    fast = nominal_velocity * (1.0 + model.fractional_uncertainty)
    slow = nominal_velocity * (1.0 - model.fractional_uncertainty)

    earliest: list[float] = []
    nominal: list[float] = []
    latest: list[float] = []
    controlling: list[str | None] = []

    for _row, _column, latitude, longitude in grid.cells():
        site = GeoPoint(latitude, longitude, 0.0)
        best_nominal = float("inf")
        best_patch = patches[0].patch_id
        best_earliest = float("inf")
        best_latest = float("inf")
        for patch in patches:
            distance = slant_distance_km(patch.center, site)
            candidate = patch.rupture_onset_s + distance / nominal_velocity
            if candidate < best_nominal:
                best_nominal = candidate
                best_patch = patch.patch_id
            best_earliest = min(best_earliest, patch.rupture_onset_s + distance / fast)
            best_latest = min(best_latest, patch.rupture_onset_s + distance / slow)
        earliest.append(origin_time_s + best_earliest)
        nominal.append(origin_time_s + best_nominal)
        latest.append(origin_time_s + best_latest)
        controlling.append(best_patch)

    return ArrivalField(
        product_id=product_id,
        source_revision_id=source_revision_id,
        phase=phase,
        source_representation="rectangular_finite_fault",
        velocity_model_id=model.model_id,
        grid=grid,
        earliest_s=earliest,
        nominal_s=nominal,
        latest_s=latest,
        controlling_patch_id=controlling,
        extrapolated=[False] * grid.cell_count,
        evidence_class=evidence_class,
    )
