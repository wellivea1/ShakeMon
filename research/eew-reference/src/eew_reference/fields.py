"""Ground-motion and intensity field products.

Product kinds are kept structurally distinct. There is deliberately no
untagged "intensity field": every grid declares what produced it, because a
source prediction, a field derived only from observations, and a posterior that
combines them carry different evidence and must not be confused on a map.

The attenuation relation used by the source prediction here is explicitly
synthetic. It is a placeholder for plumbing and display tests and must never be
presented as a calibrated Southern California ground-motion model.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Literal

import numpy as np
import numpy.typing as npt

from .geometry import GeoPoint, great_circle_km
from .grids import Grid

ProductKind = Literal[
    "source_prediction",
    "direct_observed_nowcast",
    "observation_updated",
    "fused",
    "finalized_reference",
]

#: Cells farther than this from any contributing observation are flagged as
#: extrapolated. It is a display-honesty threshold, not a physical range.
DEFAULT_EXTRAPOLATION_RADIUS_KM = 40.0


@dataclass(frozen=True, slots=True)
class StationObservation:
    """One causal station ground-motion observation."""

    observation_id: str
    station_id: str
    location: GeoPoint
    measure: str
    units: str
    value: float
    sigma_ln: float
    data_age_s: float
    clipped: bool = False
    quality: str = "ok"

    def describe(self) -> dict[str, object]:
        """Return the serializable observation."""
        return {
            "observation_id": self.observation_id,
            "station_id": self.station_id,
            "latitude_deg": self.location.latitude_deg,
            "longitude_deg": self.location.longitude_deg,
            "measure": self.measure,
            "units": self.units,
            "value": self.value,
            "sigma_ln": self.sigma_ln,
            "data_age_s": self.data_age_s,
            "clipped": self.clipped,
            "quality": self.quality,
            "causality": "causal",
        }


@dataclass(frozen=True, slots=True)
class GroundMotionGrid:
    """A ground-motion or intensity grid with full provenance."""

    product_id: str
    product_kind: ProductKind
    measure: str
    units: str
    source_revision_id: str | None
    grid: Grid
    values: list[float]
    sigma_ln: list[float]
    support_count: list[int]
    nearest_observation_km: list[float | None]
    data_age_s: list[float]
    extrapolated: list[bool]
    model_id: str

    def describe(self) -> dict[str, object]:
        """Return the serializable grid product."""
        return {
            "schema_version": "eew.reference.ground-motion-grid/1",
            "product_id": self.product_id,
            "product_kind": self.product_kind,
            "measure": self.measure,
            "units": self.units,
            "source_revision_id": self.source_revision_id,
            "grid": self.grid.describe(),
            "values": self.values,
            "sigma_ln": self.sigma_ln,
            "support_count": self.support_count,
            "nearest_observation_km": self.nearest_observation_km,
            "data_age_s": self.data_age_s,
            "extrapolated": self.extrapolated,
            "model_id": self.model_id,
            "qualification": "development_unqualified",
        }


@dataclass(frozen=True, slots=True)
class SyntheticAttenuation:
    """A deliberately synthetic log-amplitude attenuation relation.

    ``ln(PGA) = a + b * magnitude - c * ln(distance + h) - d * distance``

    The coefficients are project-authored. This is not a published GMPE and
    carries no regional validity whatsoever.
    """

    model_id: str = "synthetic_reference_attenuation_v1"
    a: float = 2.20
    b: float = 1.10
    c: float = 1.30
    d: float = 0.0035
    near_field_km: float = 8.0
    sigma_ln: float = 0.65

    def predict_ln(self, magnitude: float, distance_km: float) -> float:
        """Predicted natural-log PGA in cm/s^2."""
        if distance_km < 0.0:
            message = "distance must be non-negative"
            raise ValueError(message)
        return (
            self.a
            + self.b * magnitude
            - self.c * math.log(distance_km + self.near_field_km)
            - self.d * distance_km
        )


def source_prediction_grid(
    *,
    product_id: str,
    source_revision_id: str,
    hypocenter: GeoPoint,
    magnitude: float,
    grid: Grid,
    model: SyntheticAttenuation,
    data_age_s: float,
) -> GroundMotionGrid:
    """Source-based prediction over a grid, with no observations involved."""
    values: list[float] = []
    sigmas: list[float] = []
    for _row, _column, latitude, longitude in grid.cells():
        site = GeoPoint(latitude, longitude, 0.0)
        distance = great_circle_km(hypocenter, site)
        values.append(math.exp(model.predict_ln(magnitude, distance)))
        sigmas.append(model.sigma_ln)
    count = grid.cell_count
    return GroundMotionGrid(
        product_id=product_id,
        product_kind="source_prediction",
        measure="PGA",
        units="cm/s^2",
        source_revision_id=source_revision_id,
        grid=grid,
        values=values,
        sigma_ln=sigmas,
        support_count=[0] * count,
        nearest_observation_km=[None] * count,
        data_age_s=[data_age_s] * count,
        extrapolated=[False] * count,
        model_id=model.model_id,
    )


def _observation_geometry(
    grid: Grid, observations: list[StationObservation]
) -> tuple[npt.NDArray[np.float64], npt.NDArray[np.float64]]:
    """Return cell-to-observation and observation-to-observation distances."""
    cell_points = [
        GeoPoint(latitude, longitude, 0.0)
        for _row, _column, latitude, longitude in grid.cells()
    ]
    cell_to_obs = np.array(
        [
            [
                great_circle_km(cell, observation.location)
                for observation in observations
            ]
            for cell in cell_points
        ],
        dtype=np.float64,
    )
    obs_to_obs = np.array(
        [
            [great_circle_km(a.location, b.location) for b in observations]
            for a in observations
        ],
        dtype=np.float64,
    )
    return cell_to_obs, obs_to_obs


def observation_updated_grid(
    *,
    product_id: str,
    prior: GroundMotionGrid,
    observations: list[StationObservation],
    correlation_length_km: float = 25.0,
    model: SyntheticAttenuation | None = None,
    extrapolation_radius_km: float = DEFAULT_EXTRAPOLATION_RADIUS_KM,
) -> GroundMotionGrid:
    """Update a log ground-motion prior with station residuals.

    This is a transparent Gaussian baseline with an exponential spatial
    covariance. It is scored separately from the prior and must not be called a
    calibrated fusion merely because it combines a prior with observations.
    """
    if not observations:
        message = "observation update requires at least one observation"
        raise ValueError(message)
    if correlation_length_km <= 0.0:
        message = "correlation length must be positive"
        raise ValueError(message)

    prior_sigma = model.sigma_ln if model is not None else prior.sigma_ln[0]
    cell_to_obs, obs_to_obs = _observation_geometry(prior.grid, observations)

    prior_values = np.asarray(prior.values, dtype=np.float64)
    prior_ln = np.log(prior_values)

    # Residual of each observation against the prior at its own location.
    residuals = np.empty(len(observations), dtype=np.float64)
    obs_sigma = np.empty(len(observations), dtype=np.float64)
    for index, observation in enumerate(observations):
        nearest_cell = int(np.argmin(cell_to_obs[:, index]))
        residuals[index] = math.log(observation.value) - prior_ln[nearest_cell]
        obs_sigma[index] = observation.sigma_ln

    covariance = prior_sigma**2 * np.exp(-obs_to_obs / correlation_length_km)
    covariance = covariance + np.diag(obs_sigma**2)
    cross = prior_sigma**2 * np.exp(-cell_to_obs / correlation_length_km)

    solved = np.linalg.solve(covariance, residuals)
    posterior_ln = prior_ln + cross @ solved

    weights = np.linalg.solve(covariance, cross.T)
    reduction = np.einsum("ij,ji->i", cross, weights)
    posterior_variance = np.maximum(prior_sigma**2 - reduction, 0.0)

    nearest = cell_to_obs.min(axis=1)
    support = (cell_to_obs <= extrapolation_radius_km).sum(axis=1)
    ages = np.array([observation.data_age_s for observation in observations])
    nearest_index = cell_to_obs.argmin(axis=1)

    return GroundMotionGrid(
        product_id=product_id,
        product_kind="observation_updated",
        measure=prior.measure,
        units=prior.units,
        source_revision_id=prior.source_revision_id,
        grid=prior.grid,
        values=[float(value) for value in np.exp(posterior_ln)],
        sigma_ln=[float(math.sqrt(value)) for value in posterior_variance],
        support_count=[int(value) for value in support],
        nearest_observation_km=[float(value) for value in nearest],
        data_age_s=[float(ages[index]) for index in nearest_index],
        extrapolated=[bool(value > extrapolation_radius_km) for value in nearest],
        model_id=f"gaussian_residual_update_L{correlation_length_km:g}km",
    )


def direct_observed_nowcast_grid(
    *,
    product_id: str,
    grid: Grid,
    observations: list[StationObservation],
    radius_km: float = 60.0,
    decay_exponent: float = 1.2,
    sigma_ln: float = 0.8,
    extrapolation_radius_km: float = DEFAULT_EXTRAPOLATION_RADIUS_KM,
) -> GroundMotionGrid:
    """Propagate observed shaking without requiring a source estimate.

    The method is PLUM-inspired. It is not JMA PLUM and must not be labeled as
    such unless it is independently shown to implement that method.
    """
    if not observations:
        message = "direct nowcast requires at least one observation"
        raise ValueError(message)
    if radius_km <= 0.0:
        message = "nowcast radius must be positive"
        raise ValueError(message)

    values: list[float] = []
    support: list[int] = []
    nearest: list[float | None] = []
    ages: list[float] = []
    extrapolated: list[bool] = []

    for _row, _column, latitude, longitude in grid.cells():
        site = GeoPoint(latitude, longitude, 0.0)
        best_value = 0.0
        best_age = 0.0
        nearest_km = math.inf
        count = 0
        for observation in observations:
            distance = great_circle_km(site, observation.location)
            nearest_km = min(nearest_km, distance)
            if distance > radius_km:
                continue
            count += 1
            attenuated = observation.value * (
                (max(distance, 1.0) / 1.0) ** (-decay_exponent)
            )
            if attenuated > best_value:
                best_value = attenuated
                best_age = observation.data_age_s
        values.append(best_value)
        support.append(count)
        nearest.append(float(nearest_km))
        ages.append(best_age)
        extrapolated.append(nearest_km > extrapolation_radius_km)

    return GroundMotionGrid(
        product_id=product_id,
        product_kind="direct_observed_nowcast",
        measure="PGA",
        units="cm/s^2",
        source_revision_id=None,
        grid=grid,
        values=values,
        sigma_ln=[sigma_ln] * grid.cell_count,
        support_count=support,
        nearest_observation_km=nearest,
        data_age_s=ages,
        extrapolated=extrapolated,
        model_id=f"plum_inspired_nowcast_r{radius_km:g}km_p{decay_exponent:g}",
    )


def conservative_envelope_grid(
    *, product_id: str, grids: list[GroundMotionGrid]
) -> GroundMotionGrid:
    """Cell-wise maximum across products, named as an envelope.

    This is deliberately **not** called a posterior or a calibrated fusion. It
    is a named conservative envelope, and the disagreement it hides must remain
    inspectable through the contributing products.
    """
    if len(grids) < 2:
        message = "an envelope requires at least two contributing grids"
        raise ValueError(message)
    reference = grids[0]
    for other in grids[1:]:
        if other.grid != reference.grid:
            message = "envelope inputs must share one grid definition"
            raise ValueError(message)
        if other.measure != reference.measure or other.units != reference.units:
            message = "envelope inputs must share measure and units"
            raise ValueError(message)

    count = reference.grid.cell_count
    values: list[float] = []
    sigmas: list[float] = []
    ages: list[float] = []
    support: list[int] = []
    extrapolated: list[bool] = []
    nearest: list[float | None] = []
    for index in range(count):
        best = max(range(len(grids)), key=lambda g: grids[g].values[index])
        values.append(grids[best].values[index])
        sigmas.append(grids[best].sigma_ln[index])
        ages.append(grids[best].data_age_s[index])
        support.append(grids[best].support_count[index])
        extrapolated.append(all(grid.extrapolated[index] for grid in grids))
        nearest.append(grids[best].nearest_observation_km[index])

    return GroundMotionGrid(
        product_id=product_id,
        product_kind="fused",
        measure=reference.measure,
        units=reference.units,
        source_revision_id=reference.source_revision_id,
        grid=reference.grid,
        values=values,
        sigma_ln=sigmas,
        support_count=support,
        nearest_observation_km=nearest,
        data_age_s=ages,
        extrapolated=extrapolated,
        model_id="named_conservative_envelope_max",
    )
