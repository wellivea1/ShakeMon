"""Source revisions and event hypotheses.

A source revision is an immutable statement about what the system believed at a
point in time. Revisions supersede one another explicitly; the UI may animate a
display transition between them but must never imply that a point source
smoothly became a finite fault as a matter of physics.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Literal

from .fault import RectangularFault, SourceRepresentation
from .geometry import GeoPoint

MagnitudeState = Literal[
    "unavailable",
    "lower_bound",
    "provisional_uncalibrated",
    "calibrated",
]

LifecycleState = Literal["growing", "stable", "final", "cancelled", "expired"]


@dataclass(frozen=True, slots=True)
class OriginTimeDistribution:
    """Origin time with a symmetric uncertainty interval."""

    nominal_s: float
    earliest_s: float
    latest_s: float

    def __post_init__(self) -> None:
        """Reject an interval that does not bracket the nominal value."""
        if not self.earliest_s <= self.nominal_s <= self.latest_s:
            message = "origin-time interval must bracket the nominal value"
            raise ValueError(message)

    def describe(self) -> dict[str, object]:
        """Return the serializable origin-time distribution."""
        return {
            "nominal_s": self.nominal_s,
            "earliest_s": self.earliest_s,
            "latest_s": self.latest_s,
        }


@dataclass(frozen=True, slots=True)
class SourceRevision:
    """One immutable revision of an event source estimate."""

    product_id: str
    revision: int
    representation: SourceRepresentation
    effective_time_s: float
    generated_time_s: float
    origin_time: OriginTimeDistribution
    hypocenter: GeoPoint
    horizontal_uncertainty_km: float
    depth_uncertainty_km: float
    magnitude_state: MagnitudeState
    lifecycle: LifecycleState
    evidence_class: str
    magnitude: float | None = None
    magnitude_scale: str | None = None
    magnitude_uncertainty: float | None = None
    line_endpoints: tuple[GeoPoint, GeoPoint] | None = None
    fault: RectangularFault | None = None
    supersedes_revision: int | None = None
    expiry_time_s: float | None = None
    model_hashes: dict[str, str] = field(default_factory=dict)
    input_observation_ids: tuple[str, ...] = ()

    def __post_init__(self) -> None:
        """Reject revisions whose magnitude state and value disagree."""
        if self.magnitude_state == "unavailable" and self.magnitude is not None:
            message = "magnitude_state 'unavailable' cannot carry a magnitude value"
            raise ValueError(message)
        if self.magnitude_state != "unavailable" and self.magnitude is None:
            message = f"magnitude_state {self.magnitude_state!r} requires a value"
            raise ValueError(message)
        if self.magnitude is not None and self.magnitude_scale is None:
            message = "a magnitude value requires an explicit scale"
            raise ValueError(message)
        if self.representation == "line_source" and self.line_endpoints is None:
            message = "line_source revision requires endpoints"
            raise ValueError(message)
        if self.representation == "rectangular_finite_fault" and self.fault is None:
            message = "rectangular_finite_fault revision requires a fault"
            raise ValueError(message)

    def describe(self) -> dict[str, object]:
        """Return the serializable source revision."""
        body: dict[str, object] = {
            "schema_version": "eew.reference.source-revision/1",
            "product_id": self.product_id,
            "revision": self.revision,
            "representation": self.representation,
            "effective_time_s": self.effective_time_s,
            "generated_time_s": self.generated_time_s,
            "origin_time": self.origin_time.describe(),
            "hypocenter": {
                "latitude_deg": self.hypocenter.latitude_deg,
                "longitude_deg": self.hypocenter.longitude_deg,
                "depth_km": self.hypocenter.depth_km,
            },
            "horizontal_uncertainty_km": self.horizontal_uncertainty_km,
            "depth_uncertainty_km": self.depth_uncertainty_km,
            "magnitude_state": self.magnitude_state,
            "magnitude": self.magnitude,
            "magnitude_scale": self.magnitude_scale,
            "magnitude_uncertainty": self.magnitude_uncertainty,
            "lifecycle": self.lifecycle,
            "evidence_class": self.evidence_class,
            "supersedes_revision": self.supersedes_revision,
            "expiry_time_s": self.expiry_time_s,
            "model_hashes": dict(self.model_hashes),
            "input_observation_ids": list(self.input_observation_ids),
        }
        if self.line_endpoints is not None:
            body["line_endpoints"] = [
                {
                    "latitude_deg": point.latitude_deg,
                    "longitude_deg": point.longitude_deg,
                    "depth_km": point.depth_km,
                }
                for point in self.line_endpoints
            ]
        if self.fault is not None:
            body["fault"] = {
                "center": {
                    "latitude_deg": self.fault.center.latitude_deg,
                    "longitude_deg": self.fault.center.longitude_deg,
                    "depth_km": self.fault.center.depth_km,
                },
                "strike_deg": self.fault.strike_deg,
                "dip_deg": self.fault.dip_deg,
                "length_km": self.fault.length_km,
                "width_km": self.fault.width_km,
                "hypocenter_along_fraction": self.fault.hypocenter_along_fraction,
                "hypocenter_down_fraction": self.fault.hypocenter_down_fraction,
                "rupture_velocity_km_s": self.fault.rupture_velocity_km_s,
            }
        return body


@dataclass(frozen=True, slots=True)
class EventHypothesis:
    """A bounded incremental event hypothesis with an explicit lifecycle."""

    hypothesis_id: str
    created_time_s: float
    lifecycle: LifecycleState
    revisions: tuple[int, ...]
    assigned_pick_ids: tuple[str, ...] = ()
    cancelled_reason: str | None = None

    def describe(self) -> dict[str, object]:
        """Return the serializable hypothesis."""
        return {
            "hypothesis_id": self.hypothesis_id,
            "created_time_s": self.created_time_s,
            "lifecycle": self.lifecycle,
            "revisions": list(self.revisions),
            "assigned_pick_ids": list(self.assigned_pick_ids),
            "cancelled_reason": self.cancelled_reason,
        }
