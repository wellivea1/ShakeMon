"""The deterministic project-authored visualization scenario.

This scenario is a UI and contract fixture. Its rupture, ground motion, and
station values are project-authored synthetic constructs, and its attenuation
relation is deliberately synthetic. It establishes engineering and display
behavior only; it is not a scientific benchmark and carries no regional
validity.

Everything is computed from fixed inputs with no random sampling, so the
canonical hash is reproducible on any machine.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Any, Final

from .arrivals import (
    ArrivalField,
    VelocityModel,
    finite_fault_arrival_field,
    point_source_arrival_field,
)
from .canonical import canonical_sha256
from .fault import RectangularFault, ruptured_patches
from .fields import (
    GroundMotionGrid,
    StationObservation,
    SyntheticAttenuation,
    conservative_envelope_grid,
    direct_observed_nowcast_grid,
    observation_updated_grid,
    source_prediction_grid,
)
from .geometry import GeoPoint, great_circle_km
from .grids import Grid
from .injection import FaultOperation, Packet, inject
from .intensity import mmi_from_pga
from .sources import EventHypothesis, OriginTimeDistribution, SourceRevision

SCENARIO_ID: Final[str] = "eew.reference.scenario.finite-fault-demo/1"
SCENARIO_SCHEMA: Final[str] = "eew.reference.visualization-vector/1"

#: The frozen elapsed time at which rupture state and fields are captured.
#: Chosen so the rupture is genuinely partial: the front has travelled about
#: 21 km along a 40 km fault, leaving unruptured patches for the UI to show.
FROZEN_ELAPSED_S: Final[float] = 7.5

_STATIONS: Final[tuple[tuple[str, str, float, float], ...]] = (
    ("SYN01", "provider-alpha", 35.90, -117.75),
    ("SYN02", "provider-alpha", 35.70, -117.40),
    ("SYN03", "provider-alpha", 35.55, -117.85),
    ("SYN04", "provider-beta", 36.05, -117.35),
    ("SYN05", "provider-beta", 35.35, -117.55),
    ("SYN06", "provider-beta", 36.20, -117.95),
)

#: Fixed multiplicative departures from the prediction, so residuals are
#: non-zero and the observation update visibly changes the field.
_STATION_RESIDUAL_FACTOR: Final[tuple[float, ...]] = (
    1.45,
    0.72,
    1.10,
    0.88,
    1.62,
    0.65,
)

_STATION_DATA_AGE_S: Final[tuple[float, ...]] = (1.2, 1.8, 2.4, 3.1, 1.5, 9.6)


@dataclass(frozen=True, slots=True)
class Scenario:
    """A fully materialized deterministic scenario."""

    body: dict[str, Any]

    @property
    def canonical_hash(self) -> str:
        """Canonical SHA-256 over the scenario body."""
        return canonical_sha256(self.body)

    def describe(self) -> dict[str, Any]:
        """Return the scenario body with its canonical hash attached."""
        return {**self.body, "canonical_sha256": self.canonical_hash}


def _fault() -> RectangularFault:
    return RectangularFault(
        center=GeoPoint(35.77, -117.60, 8.0),
        strike_deg=320.0,
        dip_deg=85.0,
        length_km=40.0,
        width_km=12.0,
        hypocenter_along_fraction=0.30,
        hypocenter_down_fraction=0.55,
        rupture_velocity_km_s=2.8,
    )


def _grid() -> Grid:
    return Grid(
        grid_id="synthetic-demo-grid-24x24",
        min_latitude_deg=35.20,
        max_latitude_deg=36.30,
        min_longitude_deg=-118.20,
        max_longitude_deg=-117.10,
        rows=24,
        columns=24,
    )


def _velocity_model() -> VelocityModel:
    return VelocityModel(
        model_id="constant_regional_reference_v1",
        p_velocity_km_s=6.1,
        s_velocity_km_s=3.55,
        fractional_uncertainty=0.06,
    )


def _source_revisions(fault: RectangularFault) -> list[SourceRevision]:
    """Point, then line, then finite-fault revisions of one event."""
    hypocenter = fault.hypocenter
    origin = OriginTimeDistribution(nominal_s=0.0, earliest_s=-0.8, latest_s=0.5)
    patches = fault.discretize(20, 6)
    ruptured_now = [p for p in patches if p.rupture_onset_s <= FROZEN_ELAPSED_S]
    along = [p.along_strike_km for p in ruptured_now] or [0.0]
    endpoints = (
        fault.plane_point(min(along), fault.hypocenter_down_km),
        fault.plane_point(max(along), fault.hypocenter_down_km),
    )

    point = SourceRevision(
        product_id="synthetic-event-001",
        revision=1,
        representation="point_source",
        effective_time_s=2.5,
        generated_time_s=2.6,
        origin_time=origin,
        hypocenter=hypocenter,
        horizontal_uncertainty_km=6.0,
        depth_uncertainty_km=5.0,
        magnitude_state="lower_bound",
        magnitude=5.1,
        magnitude_scale="synthetic_reference_scale",
        magnitude_uncertainty=0.4,
        lifecycle="growing",
        evidence_class="synthetic_reference",
        model_hashes={"velocity_model": "constant_regional_reference_v1"},
        input_observation_ids=("obs-SYN01-1", "obs-SYN02-1"),
    )
    line = SourceRevision(
        product_id="synthetic-event-001",
        revision=2,
        representation="line_source",
        effective_time_s=4.5,
        generated_time_s=4.6,
        origin_time=origin,
        hypocenter=hypocenter,
        horizontal_uncertainty_km=4.0,
        depth_uncertainty_km=4.0,
        magnitude_state="provisional_uncalibrated",
        magnitude=6.2,
        magnitude_scale="synthetic_reference_scale",
        magnitude_uncertainty=0.3,
        lifecycle="growing",
        evidence_class="synthetic_reference",
        line_endpoints=endpoints,
        supersedes_revision=1,
        model_hashes={"velocity_model": "constant_regional_reference_v1"},
        input_observation_ids=("obs-SYN01-1", "obs-SYN02-1", "obs-SYN03-1"),
    )
    finite = SourceRevision(
        product_id="synthetic-event-001",
        revision=3,
        representation="rectangular_finite_fault",
        effective_time_s=7.0,
        generated_time_s=7.2,
        origin_time=origin,
        hypocenter=hypocenter,
        horizontal_uncertainty_km=3.0,
        depth_uncertainty_km=3.5,
        magnitude_state="provisional_uncalibrated",
        magnitude=6.6,
        magnitude_scale="synthetic_reference_scale",
        magnitude_uncertainty=0.25,
        lifecycle="stable",
        evidence_class="synthetic_reference",
        fault=fault,
        supersedes_revision=2,
        expiry_time_s=FROZEN_ELAPSED_S + 120.0,
        model_hashes={"velocity_model": "constant_regional_reference_v1"},
        input_observation_ids=tuple(f"obs-{name}-1" for name, _, _, _ in _STATIONS),
    )
    return [point, line, finite]


def _observations(
    fault: RectangularFault, model: SyntheticAttenuation, magnitude: float
) -> list[StationObservation]:
    """Station observations derived from the prediction times a fixed factor."""
    observations: list[StationObservation] = []
    for index, (name, _provider, latitude, longitude) in enumerate(_STATIONS):
        location = GeoPoint(latitude, longitude, 0.0)
        distance = great_circle_km(fault.hypocenter, location)
        predicted = math.exp(model.predict_ln(magnitude, distance))
        observations.append(
            StationObservation(
                observation_id=f"obs-{name}-1",
                station_id=name,
                location=location,
                measure="PGA",
                units="cm/s^2",
                value=predicted * _STATION_RESIDUAL_FACTOR[index],
                sigma_ln=0.35,
                data_age_s=_STATION_DATA_AGE_S[index],
                clipped=False,
                quality="ok" if _STATION_DATA_AGE_S[index] < 5.0 else "stale",
            )
        )
    return observations


def _packets_with_faults() -> tuple[list[Packet], list[dict[str, object]], str]:
    """Build a small packet stream and inject the declared faults."""
    packets: list[Packet] = []
    for name, provider, _latitude, _longitude in _STATIONS:
        for channel in ("HHE", "HHN", "HHZ"):
            for index in range(4):
                packets.append(
                    Packet(
                        packet_id=f"{name}-{channel}-{index}",
                        provider=provider,
                        station=name,
                        channel=channel,
                        start_time_s=float(index),
                        sample_rate_hz=100.0,
                        samples=tuple(
                            float(index * 100 + sample) for sample in range(10)
                        ),
                        metadata_epoch_id=f"{name}-epoch-1",
                        orientation_azimuth_deg=(90.0 if channel == "HHE" else 0.0),
                    )
                )

    operations = [
        FaultOperation(kind="drop", stride=23, offset=5),
        FaultOperation(kind="duplicate", stride=29, offset=7),
        FaultOperation(kind="delay", stride=19, offset=3, magnitude=0.75),
        FaultOperation(kind="bounded_reorder", stride=31, offset=11, magnitude=2),
        FaultOperation(kind="clock_shift", station="SYN05", magnitude=0.25),
        FaultOperation(kind="component_outage", station="SYN03", channel="HHN"),
        FaultOperation(
            kind="provider_outage", provider="provider-beta", stride=37, offset=9
        ),
        FaultOperation(
            kind="gain_error", station="SYN02", channel="HHZ", magnitude=2.0
        ),
        FaultOperation(
            kind="wrong_orientation", station="SYN04", channel="HHE", magnitude=90.0
        ),
        FaultOperation(kind="metadata_epoch_mismatch", station="SYN06", channel="HHZ"),
        FaultOperation(
            kind="clipping", station="SYN01", channel="HHN", magnitude=250.0
        ),
        FaultOperation(kind="stuck_samples", station="SYN05", channel="HHE"),
    ]

    result = inject(packets, operations)
    return result.packets, result.ledger_describe(), result.ledger_hash()


def _arrival_fields(
    fault: RectangularFault, grid: Grid, model: VelocityModel
) -> tuple[ArrivalField, ArrivalField, ArrivalField]:
    patches = fault.discretize(20, 6)
    finite_p = finite_fault_arrival_field(
        product_id="arrival-P-finite",
        source_revision_id="synthetic-event-001:3",
        phase="P",
        patches=patches,
        origin_time_s=0.0,
        model=model,
        grid=grid,
    )
    finite_s = finite_fault_arrival_field(
        product_id="arrival-S-finite",
        source_revision_id="synthetic-event-001:3",
        phase="S",
        patches=patches,
        origin_time_s=0.0,
        model=model,
        grid=grid,
    )
    fallback_p = point_source_arrival_field(
        product_id="arrival-P-point-fallback",
        source_revision_id="synthetic-event-001:1",
        phase="P",
        hypocenter=fault.hypocenter,
        origin_time_s=0.0,
        model=model,
        grid=grid,
    )
    return finite_p, finite_s, fallback_p


def _intensity_layer(grid_product: GroundMotionGrid) -> dict[str, object]:
    """Convert a PGA grid to MMI, keeping the conversion explicit."""
    estimates = [mmi_from_pga(max(value, 1e-6)) for value in grid_product.values]
    return {
        "schema_version": "eew.reference.intensity-grid/1",
        "product_id": f"{grid_product.product_id}-mmi",
        "derived_from_product_id": grid_product.product_id,
        "product_kind": grid_product.product_kind,
        "scale": "MMI",
        "basis_measure": "pga",
        "conversion_model": "worden2012_california_pga_to_mmi",
        "conversion_sigma": estimates[0].sigma,
        "values": [estimate.value for estimate in estimates],
        "clipped": [estimate.clipped for estimate in estimates],
        "grid": grid_product.grid.describe(),
        "qualification": "development_unqualified",
    }


def build_scenario() -> Scenario:
    """Construct the complete deterministic scenario."""
    fault = _fault()
    grid = _grid()
    velocity = _velocity_model()
    attenuation = SyntheticAttenuation()

    revisions = _source_revisions(fault)
    finite_revision = revisions[-1]
    magnitude = finite_revision.magnitude
    if magnitude is None:  # pragma: no cover - constructed with a magnitude
        message = "finite revision must carry a magnitude"
        raise ValueError(message)

    patches = fault.discretize(20, 6)
    rupture_state = ruptured_patches(patches, FROZEN_ELAPSED_S)

    finite_p, finite_s, fallback_p = _arrival_fields(fault, grid, velocity)

    observations = _observations(fault, attenuation, magnitude)
    prediction = source_prediction_grid(
        product_id="gm-source-prediction",
        source_revision_id="synthetic-event-001:3",
        hypocenter=fault.hypocenter,
        magnitude=magnitude,
        grid=grid,
        model=attenuation,
        data_age_s=1.0,
    )
    updated = observation_updated_grid(
        product_id="gm-observation-updated",
        prior=prediction,
        observations=observations,
        model=attenuation,
    )
    nowcast = direct_observed_nowcast_grid(
        product_id="gm-direct-nowcast",
        grid=grid,
        observations=observations,
    )
    envelope = conservative_envelope_grid(
        product_id="gm-conservative-envelope",
        grids=[prediction, updated, nowcast],
    )

    packets, ledger, ledger_hash = _packets_with_faults()

    hypotheses = [
        EventHypothesis(
            hypothesis_id="hyp-001",
            created_time_s=2.4,
            lifecycle="stable",
            revisions=(1, 2, 3),
            assigned_pick_ids=tuple(f"pick-{name}-P" for name, _, _, _ in _STATIONS),
        ),
        EventHypothesis(
            hypothesis_id="hyp-002",
            created_time_s=3.1,
            lifecycle="cancelled",
            revisions=(),
            assigned_pick_ids=("pick-SYN06-P",),
            cancelled_reason="merged_into_hyp-001_after_pick_reassignment",
        ),
    ]

    body: dict[str, Any] = {
        "schema_version": SCENARIO_SCHEMA,
        "scenario_id": SCENARIO_ID,
        "frozen_elapsed_s": FROZEN_ELAPSED_S,
        "claim_boundary": {
            "experimental": True,
            "official_warning_source": False,
            "calibrated_regional_model": False,
            "attenuation_relation": "project_authored_synthetic",
            "statement": (
                "EXPERIMENTAL REPLAY / RESEARCH SOFTWARE. "
                "NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE. "
                "DO NOT USE FOR PROTECTIVE ACTION."
            ),
        },
        "providers": sorted({provider for _n, provider, _a, _b in _STATIONS}),
        "stations": [
            {
                "station_id": name,
                "provider": provider,
                "latitude_deg": latitude,
                "longitude_deg": longitude,
            }
            for name, provider, latitude, longitude in _STATIONS
        ],
        "velocity_model": {
            "model_id": velocity.model_id,
            "p_velocity_km_s": velocity.p_velocity_km_s,
            "s_velocity_km_s": velocity.s_velocity_km_s,
            "fractional_uncertainty": velocity.fractional_uncertainty,
        },
        "source_revisions": [revision.describe() for revision in revisions],
        "event_hypotheses": [hypothesis.describe() for hypothesis in hypotheses],
        "rupture_progress": {
            "along_patch_count": 20,
            "down_patch_count": 6,
            "elapsed_s": FROZEN_ELAPSED_S,
            "patches": [
                {
                    "patch_id": patch.patch_id,
                    "along_index": patch.along_index,
                    "down_index": patch.down_index,
                    "latitude_deg": patch.center.latitude_deg,
                    "longitude_deg": patch.center.longitude_deg,
                    "depth_km": patch.center.depth_km,
                    "rupture_onset_s": patch.rupture_onset_s,
                    "state": state,
                }
                for patch, (_identity, state) in zip(
                    patches, rupture_state, strict=True
                )
            ],
        },
        "arrival_fields": [
            finite_p.describe(),
            finite_s.describe(),
            fallback_p.describe(),
        ],
        "station_observations": [
            observation.describe() for observation in observations
        ],
        "ground_motion_grids": [
            prediction.describe(),
            updated.describe(),
            nowcast.describe(),
            envelope.describe(),
        ],
        "intensity_grids": [
            _intensity_layer(prediction),
            _intensity_layer(updated),
        ],
        "packet_stream": {
            "packet_count": len(packets),
            "packets": [packet.describe() for packet in packets],
        },
        "fault_injection_ledger": ledger,
        "fault_injection_ledger_sha256": ledger_hash,
    }
    return Scenario(body=body)
