"""Spherical regional geometry helpers.

The reference package uses a spherical Earth with local plane offsets. A
production regional model may adopt a more exact geodesy while retaining the
same contract; the conversions here are declared approximations, not a geodetic
authority.
"""

from __future__ import annotations

import math
from dataclasses import dataclass
from typing import Final

#: Mean Earth radius (km), IUGG spherical approximation.
EARTH_RADIUS_KM: Final[float] = 6371.0088


@dataclass(frozen=True, slots=True)
class GeoPoint:
    """A geographic position with depth positive downward."""

    latitude_deg: float
    longitude_deg: float
    depth_km: float = 0.0

    def __post_init__(self) -> None:
        """Reject positions outside the valid coordinate domain."""
        if not -90.0 <= self.latitude_deg <= 90.0:
            message = f"latitude out of range: {self.latitude_deg}"
            raise ValueError(message)
        if not -180.0 <= self.longitude_deg <= 180.0:
            message = f"longitude out of range: {self.longitude_deg}"
            raise ValueError(message)


def great_circle_km(a: GeoPoint, b: GeoPoint) -> float:
    """Great-circle surface distance in km between two points."""
    lat1 = math.radians(a.latitude_deg)
    lat2 = math.radians(b.latitude_deg)
    dlat = lat2 - lat1
    dlon = math.radians(b.longitude_deg - a.longitude_deg)
    h = (
        math.sin(dlat / 2.0) ** 2
        + math.cos(lat1) * math.cos(lat2) * math.sin(dlon / 2.0) ** 2
    )
    return 2.0 * EARTH_RADIUS_KM * math.asin(math.sqrt(min(1.0, h)))


def slant_distance_km(a: GeoPoint, b: GeoPoint) -> float:
    """Three-dimensional distance combining surface arc and depth difference."""
    surface = great_circle_km(a, b)
    return math.hypot(surface, b.depth_km - a.depth_km)


def local_offset_km(origin: GeoPoint, point: GeoPoint) -> tuple[float, float]:
    """Return the (east, north) offset in km of ``point`` relative to ``origin``."""
    mean_lat = math.radians((origin.latitude_deg + point.latitude_deg) / 2.0)
    north = math.radians(point.latitude_deg - origin.latitude_deg) * EARTH_RADIUS_KM
    east = (
        math.radians(point.longitude_deg - origin.longitude_deg)
        * EARTH_RADIUS_KM
        * math.cos(mean_lat)
    )
    return east, north


def offset_to_geopoint(
    origin: GeoPoint, east_km: float, north_km: float, depth_km: float
) -> GeoPoint:
    """Return the point ``east_km``/``north_km`` from ``origin`` at ``depth_km``."""
    latitude = origin.latitude_deg + math.degrees(north_km / EARTH_RADIUS_KM)
    cos_lat = math.cos(math.radians((origin.latitude_deg + latitude) / 2.0))
    if abs(cos_lat) < 1e-12:
        message = "longitude offset is undefined at the pole"
        raise ValueError(message)
    longitude = origin.longitude_deg + math.degrees(
        east_km / (EARTH_RADIUS_KM * cos_lat)
    )
    return GeoPoint(latitude, longitude, depth_km)
