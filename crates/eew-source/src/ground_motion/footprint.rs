//! Geographic support of the admitted zero-area rupture scenario.

use eew_products::{
    ProductError,
    geometry::{EARTH_RADIUS_KM, GeoPoint},
    grid::Grid,
    source::SourceGeometry,
    source_prediction::{FieldConfig, FieldRequest, Input, MAX_R_JB_KM},
    source_v2::SourceRevisionV2,
};

/// Resolve each revision before publishing its original cells. An explicit
/// grid is the fixed scenario declared by older descriptors.
pub fn resolve_field_config(
    request: &FieldRequest,
    source: &SourceRevisionV2,
    search_grid: &Grid,
) -> Result<FieldConfig, ProductError> {
    request.validate_parameters()?;
    source.validate()?;
    let grid = if let Some(grid) = &request.grid {
        grid.clone()
    } else if let SourceGeometry::PointSource { hypocenter } = &source.geometry
        && source.lifecycle.may_drive_display()
        && (Input {
            magnitude: source.magnitude.clone(),
            r_jb_km: 0.0,
            vs30_mps: request.reference_site.vs30_mps,
            fault_style: request.fault_style,
            region: request.region,
        })
        .validate()
        .is_ok()
    {
        point_support(hypocenter)?
    } else {
        // A child revision must still replace a previously available field.
        // Its bounded, unpainted grid carries the original reason for refusal.
        Grid::new(
            "ba08-unavailable",
            search_grid.min_latitude_deg(),
            search_grid.max_latitude_deg(),
            search_grid.min_longitude_deg(),
            search_grid.max_longitude_deg(),
            1,
            1,
        )?
    };
    let config = request.on_grid(grid);
    config.validate()?;
    Ok(config)
}

fn point_support(source: &GeoPoint) -> Result<Grid, ProductError> {
    // Odd dimensions sample the epicentre itself. The additional row and
    // column on each side put the perimeter beyond the model's support.
    const SIDE: u32 = 15;
    let lat = source.latitude_deg();
    let lon = source.longitude_deg();
    let angle = MAX_R_JB_KM / EARTH_RADIUS_KM;
    let latitude_span = angle.to_degrees();
    // Longitude extremes of a spherical cap occur at the tangent meridians,
    // which generally do not meet the cap at the latitude of its centre.
    if lat.abs() + latitude_span >= 90.0 {
        return Err(super::invalid(
            "model support reaches a pole outside the regional grid profile",
        ));
    }
    let longitude_span = (angle.sin() / lat.to_radians().cos()).asin().to_degrees();
    if lon - longitude_span < -180.0 || lon + longitude_span > 180.0 {
        return Err(super::invalid(
            "model support crosses the antimeridian outside the regional grid profile",
        ));
    }
    let guard = f64::from(SIDE) / f64::from(SIDE - 2);
    let half_lat = (latitude_span * guard).min(90.0 - lat.abs());
    let half_lon = (longitude_span * guard).min(180.0 - lon.abs());
    Grid::new(
        format!(
            "ba08-point-support-v1-{:016x}-{:016x}",
            lat.to_bits(),
            lon.to_bits()
        ),
        lat - half_lat,
        lat + half_lat,
        lon - half_lon,
        lon + half_lon,
        SIDE,
        SIDE,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_regional_grid_can_lose_padding_but_never_model_support() -> Result<(), ProductError> {
        let edge = GeoPoint::new(60.0, -176.3, 5.0)?;
        let grid = point_support(&edge)?;
        let middle = grid.cell_center(grid.rows() / 2, grid.columns() / 2)?;
        assert!((edge.longitude_deg() - middle.longitude_deg()).abs() < 1e-10);
        assert_eq!(grid.min_longitude_deg(), -180.0);
        // These footprints cannot be represented by a single regional EPSG:4326 grid.
        assert!(point_support(&GeoPoint::new(60.0, -179.5, 5.0)?).is_err());
        assert!(point_support(&GeoPoint::new(89.0, 0.0, 5.0)?).is_err());
        Ok(())
    }
}
