//! Bounded regular EPSG:4326 grid shared by every field product.
//!
//! Row and column order are part of the contract, not an implementation
//! detail: a silent flip would mirror every field product on the map without
//! any value changing.

use serde::{Deserialize, Serialize};

use crate::{ProductError, geometry::GeoPoint};

/// Row 0 is the northernmost row.
pub const ROW_ORDER: &str = "north_to_south";
/// Column 0 is the westernmost column.
pub const COLUMN_ORDER: &str = "west_to_east";

/// A regular latitude/longitude grid with declared bounds and ordering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grid {
    /// Stable grid identity.
    pub grid_id: String,
    /// Coordinate reference system.
    pub crs: String,
    min_latitude_deg: f64,
    max_latitude_deg: f64,
    min_longitude_deg: f64,
    max_longitude_deg: f64,
    rows: u32,
    columns: u32,
}

impl Grid {
    /// Builds a grid, rejecting degenerate or inverted bounds.
    pub fn new(
        grid_id: impl Into<String>,
        min_latitude_deg: f64,
        max_latitude_deg: f64,
        min_longitude_deg: f64,
        max_longitude_deg: f64,
        rows: u32,
        columns: u32,
    ) -> Result<Self, ProductError> {
        if rows == 0 || columns == 0 {
            return Err(ProductError::invalid(
                "grid",
                "must have at least one row and one column",
            ));
        }
        if !min_latitude_deg.is_finite()
            || !max_latitude_deg.is_finite()
            || max_latitude_deg <= min_latitude_deg
        {
            return Err(ProductError::invalid(
                "grid latitude bounds",
                "are inverted, degenerate, or not finite",
            ));
        }
        if !min_longitude_deg.is_finite()
            || !max_longitude_deg.is_finite()
            || max_longitude_deg <= min_longitude_deg
        {
            return Err(ProductError::invalid(
                "grid longitude bounds",
                "are inverted, degenerate, or not finite",
            ));
        }
        Ok(Self {
            grid_id: grid_id.into(),
            crs: "EPSG:4326".to_owned(),
            min_latitude_deg,
            max_latitude_deg,
            min_longitude_deg,
            max_longitude_deg,
            rows,
            columns,
        })
    }

    /// Southern bound in degrees.
    #[must_use]
    pub const fn min_latitude_deg(&self) -> f64 {
        self.min_latitude_deg
    }

    /// Northern bound in degrees.
    #[must_use]
    pub const fn max_latitude_deg(&self) -> f64 {
        self.max_latitude_deg
    }

    /// Western bound in degrees.
    #[must_use]
    pub const fn min_longitude_deg(&self) -> f64 {
        self.min_longitude_deg
    }

    /// Eastern bound in degrees.
    #[must_use]
    pub const fn max_longitude_deg(&self) -> f64 {
        self.max_longitude_deg
    }

    /// Number of rows.
    #[must_use]
    pub const fn rows(&self) -> u32 {
        self.rows
    }

    /// Number of columns.
    #[must_use]
    pub const fn columns(&self) -> u32 {
        self.columns
    }

    /// Total number of cells.
    #[must_use]
    pub const fn cell_count(&self) -> usize {
        (self.rows as usize) * (self.columns as usize)
    }

    /// Returns the centre of one cell.
    pub fn cell_center(&self, row: u32, column: u32) -> Result<GeoPoint, ProductError> {
        if row >= self.rows || column >= self.columns {
            return Err(ProductError::invalid("cell index", "is out of range"));
        }
        let lat_step = (self.max_latitude_deg - self.min_latitude_deg) / f64::from(self.rows);
        let lon_step = (self.max_longitude_deg - self.min_longitude_deg) / f64::from(self.columns);
        let latitude = self.max_latitude_deg - (f64::from(row) + 0.5) * lat_step;
        let longitude = self.min_longitude_deg + (f64::from(column) + 0.5) * lon_step;
        GeoPoint::new(latitude, longitude, 0.0)
    }

    /// Returns every cell centre in declared row-major order.
    pub fn cell_centers(&self) -> Result<Vec<GeoPoint>, ProductError> {
        let mut points = Vec::with_capacity(self.cell_count());
        for row in 0..self.rows {
            for column in 0..self.columns {
                points.push(self.cell_center(row, column)?);
            }
        }
        Ok(points)
    }

    /// Native cell containing an EPSG:4326 coordinate; no interpolation.
    /// Internal edges belong to the southern/eastern cell, while the outer
    /// southern/eastern edge belongs to the last cell. Values remain defined
    /// at that cell's centre, not at the supplied coordinate.
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "finite nonnegative floored indices are clamped below u32 grid dimensions"
    )]
    pub fn cell_containing(&self, latitude_deg: f64, longitude_deg: f64) -> Option<(u32, u32)> {
        if self.crs != "EPSG:4326"
            || self.rows == 0
            || self.columns == 0
            || !latitude_deg.is_finite()
            || !longitude_deg.is_finite()
            || !(self.min_latitude_deg..=self.max_latitude_deg).contains(&latitude_deg)
            || !(self.min_longitude_deg..=self.max_longitude_deg).contains(&longitude_deg)
        {
            return None;
        }
        let row = ((self.max_latitude_deg - latitude_deg)
            / (self.max_latitude_deg - self.min_latitude_deg)
            * f64::from(self.rows))
        .floor();
        let column = ((longitude_deg - self.min_longitude_deg)
            / (self.max_longitude_deg - self.min_longitude_deg)
            * f64::from(self.columns))
        .floor();
        if !row.is_finite() || !column.is_finite() {
            return None;
        }
        Some((
            row.min(f64::from(self.rows - 1)) as u32,
            column.min(f64::from(self.columns - 1)) as u32,
        ))
    }

    /// Checks that a per-cell array has exactly one entry per cell.
    pub fn require_cell_length(&self, length: usize, field: &str) -> Result<(), ProductError> {
        if length == self.cell_count() {
            Ok(())
        } else {
            Err(ProductError::CellCountMismatch {
                field: field.to_owned(),
                expected: self.cell_count(),
                actual: length,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grid() -> Grid {
        Grid::new("test", 35.0, 36.0, -118.0, -117.0, 4, 4).unwrap()
    }

    #[test]
    fn coordinate_lookup_preserves_native_centres_order_edges_and_missing() {
        let grid = grid();
        for row in 0..grid.rows() {
            for column in 0..grid.columns() {
                let point = grid.cell_center(row, column).expect("native centre");
                assert_eq!(
                    grid.cell_containing(point.latitude_deg(), point.longitude_deg()),
                    Some((row, column))
                );
            }
        }
        assert_eq!(grid.cell_containing(36.0, -118.0), Some((0, 0)));
        assert_eq!(grid.cell_containing(35.0, -117.0), Some((3, 3)));
        assert_eq!(grid.cell_containing(35.5, -117.5), Some((2, 2)));
        for (lat, lon) in [
            (36.000_001, -118.0),
            (35.0, -116.999_999),
            (f64::NAN, -118.0),
            (35.0, f64::INFINITY),
        ] {
            assert_eq!(grid.cell_containing(lat, lon), None);
        }
        let mut invalid = grid;
        invalid.rows = 0;
        assert_eq!(invalid.cell_containing(35.5, -117.5), None);
    }

    #[test]
    fn row_zero_is_northernmost() {
        let grid = grid();
        let top = grid.cell_center(0, 0).unwrap();
        let bottom = grid.cell_center(3, 0).unwrap();
        assert!(top.latitude_deg() > bottom.latitude_deg());
        assert!((top.latitude_deg() - 35.875).abs() < 1e-12);
        assert!((bottom.latitude_deg() - 35.125).abs() < 1e-12);
    }

    #[test]
    fn column_zero_is_westernmost() {
        let grid = grid();
        let west = grid.cell_center(0, 0).unwrap();
        let east = grid.cell_center(0, 3).unwrap();
        assert!(west.longitude_deg() < east.longitude_deg());
        assert!((west.longitude_deg() + 117.875).abs() < 1e-12);
    }

    #[test]
    fn cell_centers_are_row_major() {
        let grid = grid();
        let centers = grid.cell_centers().unwrap();
        assert_eq!(centers.len(), 16);
        assert_eq!(centers[1].latitude_deg(), centers[0].latitude_deg());
        assert!(centers[4].latitude_deg() < centers[0].latitude_deg());
    }

    #[test]
    fn out_of_range_cells_are_rejected() {
        assert!(grid().cell_center(4, 0).is_err());
        assert!(grid().cell_center(0, 4).is_err());
    }

    #[test]
    fn inverted_or_empty_grids_are_rejected() {
        assert!(Grid::new("bad", 36.0, 35.0, -118.0, -117.0, 2, 2).is_err());
        assert!(Grid::new("bad", 35.0, 36.0, -117.0, -118.0, 2, 2).is_err());
        assert!(Grid::new("bad", 35.0, 36.0, -118.0, -117.0, 0, 2).is_err());
    }

    #[test]
    fn cell_length_mismatch_is_reported_with_both_counts() {
        let error = grid().require_cell_length(15, "values").unwrap_err();
        let text = error.to_string();
        assert!(text.contains("values"));
        assert!(text.contains("16"));
        assert!(text.contains("15"));
    }
}
