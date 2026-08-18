"""Bounded regular EPSG:4326 grid contract shared by field products."""

from __future__ import annotations

from collections.abc import Iterator
from dataclasses import dataclass
from typing import Final, Literal

#: Row 0 is the northernmost row; column 0 is the westernmost column. The
#: production contract must state the same order, because a silent flip would
#: mirror every field product.
ROW_ORDER: Final[Literal["north_to_south"]] = "north_to_south"
COLUMN_ORDER: Final[Literal["west_to_east"]] = "west_to_east"


@dataclass(frozen=True, slots=True)
class Grid:
    """A regular latitude/longitude grid with declared bounds and ordering."""

    grid_id: str
    min_latitude_deg: float
    max_latitude_deg: float
    min_longitude_deg: float
    max_longitude_deg: float
    rows: int
    columns: int
    crs: str = "EPSG:4326"

    def __post_init__(self) -> None:
        """Reject degenerate or inverted grid definitions."""
        if self.rows < 1 or self.columns < 1:
            message = "grid must have at least one row and one column"
            raise ValueError(message)
        if self.max_latitude_deg <= self.min_latitude_deg:
            message = "grid latitude bounds are inverted or degenerate"
            raise ValueError(message)
        if self.max_longitude_deg <= self.min_longitude_deg:
            message = "grid longitude bounds are inverted or degenerate"
            raise ValueError(message)

    @property
    def cell_count(self) -> int:
        """Total number of cells."""
        return self.rows * self.columns

    def cell_center(self, row: int, column: int) -> tuple[float, float]:
        """Return the (latitude, longitude) centre of one cell."""
        if not 0 <= row < self.rows or not 0 <= column < self.columns:
            message = f"cell index out of range: row {row}, column {column}"
            raise IndexError(message)
        lat_step = (self.max_latitude_deg - self.min_latitude_deg) / self.rows
        lon_step = (self.max_longitude_deg - self.min_longitude_deg) / self.columns
        latitude = self.max_latitude_deg - (row + 0.5) * lat_step
        longitude = self.min_longitude_deg + (column + 0.5) * lon_step
        return latitude, longitude

    def cells(self) -> Iterator[tuple[int, int, float, float]]:
        """Iterate cells in declared row-major order."""
        for row in range(self.rows):
            for column in range(self.columns):
                latitude, longitude = self.cell_center(row, column)
                yield row, column, latitude, longitude

    def describe(self) -> dict[str, object]:
        """Return the serializable grid identity block."""
        return {
            "grid_id": self.grid_id,
            "crs": self.crs,
            "min_latitude_deg": self.min_latitude_deg,
            "max_latitude_deg": self.max_latitude_deg,
            "min_longitude_deg": self.min_longitude_deg,
            "max_longitude_deg": self.max_longitude_deg,
            "rows": self.rows,
            "columns": self.columns,
            "row_order": ROW_ORDER,
            "column_order": COLUMN_ORDER,
        }
