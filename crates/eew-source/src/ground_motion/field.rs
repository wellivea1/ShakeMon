//! Bounded conditional model grids from an original source revision.
use super::{Input, Measure, predict};
use eew_products::{
    ProductError,
    geometry::{GeoPoint, great_circle_km},
    source::SourceGeometry,
    source_prediction::{
        COEFFICIENT_BITS_SHA256, COMPONENT, FIELD_QUALIFICATION, FIELD_SCHEMA, FieldConfig,
        PredictionCell, SourcePredictionField, UnavailableReason,
    },
    source_v2::SourceRevisionV2,
};

pub fn predict_field(
    config: &FieldConfig,
    source: &SourceRevisionV2,
    source_payload_sha256: &str,
    configuration_sha256: &str,
    measure: Measure,
) -> Result<SourcePredictionField, ProductError> {
    config.validate()?;
    source.validate()?;
    measure.validate()?;
    let points = config.grid.cell_centers()?;
    let mut cells = Vec::with_capacity(points.len());
    for point in &points {
        cells.push(point_cell(config, source, point, measure)?);
    }
    let suffix = match measure {
        Measure::Pga => "pga".to_owned(),
        Measure::Pgv => "pgv".to_owned(),
        Measure::Sa { period_s } => format!("sa.{:016x}", period_s.to_bits()),
    };
    let field = SourcePredictionField {
        schema_version: FIELD_SCHEMA.to_owned(),
        product_id: format!("{}.prediction.{suffix}", source.product_id),
        revision: source.revision,
        source: source.clone(),
        source_payload_sha256: source_payload_sha256.to_owned(),
        configuration_sha256: configuration_sha256.to_owned(),
        coefficient_bits_sha256: COEFFICIENT_BITS_SHA256.to_owned(),
        config: config.clone(),
        measure,
        units: measure.units_si().to_owned(),
        component: COMPONENT.to_owned(),
        cells,
        experimental: true,
        warning_capability: false,
        qualification: FIELD_QUALIFICATION.to_owned(),
    };
    field.validate()?;
    Ok(field)
}

/// Same conditional operator at a declared nominal surface coordinate.
/// The original field grid is not sampled or changed.
pub fn predict_point(
    config: &FieldConfig,
    source: &SourceRevisionV2,
    point: &GeoPoint,
    measure: Measure,
) -> Result<PredictionCell, ProductError> {
    config.validate()?;
    source.validate()?;
    measure.validate()?;
    GeoPoint::new(
        point.latitude_deg(),
        point.longitude_deg(),
        point.depth_km(),
    )?;
    if point.depth_km() != 0.0 {
        return Err(super::invalid(
            "nominal target must be a surface coordinate",
        ));
    }
    if !config.measures().contains(&measure) {
        return Err(ProductError::Invalid {
            field: "source point measure".to_owned(),
            requirement: "must be selected by the original configuration".to_owned(),
        });
    }
    point_cell(config, source, point, measure)
}

fn point_cell(
    config: &FieldConfig,
    source: &SourceRevisionV2,
    point: &GeoPoint,
    measure: Measure,
) -> Result<PredictionCell, ProductError> {
    let distance = match &source.geometry {
        SourceGeometry::PointSource { hypocenter } => Some(great_circle_km(hypocenter, point)),
        _ => None,
    };
    let input = Input {
        magnitude: source.magnitude.clone(),
        r_jb_km: distance.unwrap_or(0.0),
        vs30_mps: config.reference_site.vs30_mps,
        fault_style: config.fault_style,
        region: config.region,
    };
    let reason = if !source.lifecycle.may_drive_display() {
        Some(UnavailableReason::SourceWithdrawn)
    } else if distance.is_none() {
        Some(UnavailableReason::UnsupportedGeometry)
    } else if input.r_jb_km >= 200.0 {
        Some(UnavailableReason::OutsideDistanceScope)
    } else if input.validate().is_err() {
        Some(UnavailableReason::IncompatibleMagnitude)
    } else {
        None
    };
    Ok(PredictionCell {
        point_surface_projection_distance_km: distance,
        prediction: if reason.is_none() {
            Some(predict(&input, measure)?)
        } else {
            None
        },
        unavailable_reason: reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_products::{
        geometry::GeoPoint,
        grid::Grid,
        source::{LifecycleState, MagnitudeEstimate},
        source_prediction::{DistanceBasis, FaultStyle, MODEL_ID, ReferenceSiteScenario, Region},
        source_v2::OriginTimeEstimate,
    };

    pub fn fixture() -> Result<(FieldConfig, SourceRevisionV2), ProductError> {
        Ok((
            FieldConfig {
                model_id: MODEL_ID.to_owned(),
                grid: Grid::new("scenario", 34.0, 35.0, -118.0, -117.0, 2, 2)?,
                region: Region::WesternNorthAmericaActiveShallowCrust,
                fault_style: FaultStyle::Unspecified,
                distance_basis: DistanceBasis::PointSurfaceProjectionScenario,
                reference_site: ReferenceSiteScenario {
                    vs30_mps: 760.0,
                    label: "authored uniform reference rock scenario".to_owned(),
                },
                selected_sa_periods_s: vec![0.2, 1.0, 3.0],
            },
            SourceRevisionV2 {
                live_timing: None,
                schema_version: SourceRevisionV2::SCHEMA.to_owned(),
                product_id: "event.authored.source".to_owned(),
                revision: 1,
                geometry: SourceGeometry::PointSource {
                    hypocenter: GeoPoint::new(34.5, -117.5, 10.0)?,
                },
                effective_time_s: 2.0,
                generated_time_s: 2.0,
                origin_time: OriginTimeEstimate {
                    nominal_s: 0.0,
                    earliest_s: None,
                    latest_s: None,
                },
                horizontal_uncertainty_km: None,
                depth_uncertainty_km: None,
                magnitude: MagnitudeEstimate::ProvisionalUncalibrated {
                    value: 6.0,
                    scale: "Mw".to_owned(),
                    uncertainty: None,
                },
                lifecycle: LifecycleState::Growing,
                evidence_class: "synthetic_fault_injection".to_owned(),
                supersedes_revision: None,
                expiry_time_s: Some(10.0),
                model_hashes: vec![],
                input_observation_ids: vec![],
                qualification: "authored Mw scenario; no natural inference".to_owned(),
            },
        ))
    }

    #[test]
    fn native_grid_source_and_all_selected_measures_are_preserved() -> Result<(), ProductError> {
        let (config, source) = fixture()?;
        for measure in config.measures() {
            let field = predict_field(&config, &source, &"a".repeat(64), &"b".repeat(64), measure)?;
            assert_eq!(field.source, source);
            assert_eq!(field.config.grid, config.grid);
            for (cell, point) in field.cells.iter().zip(config.grid.cell_centers()?) {
                let distance = great_circle_km(
                    source
                        .geometry
                        .hypocenter()
                        .ok_or_else(|| super::super::invalid("hypocenter"))?,
                    &point,
                );
                assert_eq!(cell.point_surface_projection_distance_km, Some(distance));
                assert_eq!(cell.unavailable_reason, None);
                assert_eq!(
                    cell.prediction.as_ref().and_then(|p| p.total_sigma_ln),
                    None
                );
            }
        }
        Ok(())
    }

    #[test]
    fn nominal_point_matches_native_centres_and_independent_ten_km_target()
    -> Result<(), ProductError> {
        let (config, source) = fixture()?;
        for measure in config.measures() {
            let field = predict_field(&config, &source, &"a".repeat(64), &"b".repeat(64), measure)?;
            for (point, expected) in config.grid.cell_centers()?.iter().zip(&field.cells) {
                assert_eq!(&predict_point(&config, &source, point, measure)?, expected);
            }
        }
        // Independent spherical one-meridian offset: 10/R radians.
        let point = GeoPoint::new(34.5 + (10.0 / 6371.0088_f64).to_degrees(), -117.5, 0.0)?;
        let cell = predict_point(&config, &source, &point, Measure::Pga)?;
        assert!(
            (cell
                .point_surface_projection_distance_km
                .ok_or_else(|| super::super::invalid("distance"))?
                - 10.0)
                .abs()
                < 1e-10
        );
        let expected = predict(
            &Input {
                magnitude: source.magnitude.clone(),
                r_jb_km: 10.0,
                vs30_mps: 760.0,
                fault_style: config.fault_style,
                region: config.region,
            },
            Measure::Pga,
        )?;
        assert!(
            (cell
                .prediction
                .ok_or_else(|| super::super::invalid("prediction"))?
                .median_si
                - expected.median_si)
                .abs()
                < 1e-12
        );
        assert!(predict_point(&config, &source, &point, Measure::Sa { period_s: 0.3 }).is_err());
        Ok(())
    }

    #[test]
    fn incompatible_native_magnitude_geometry_range_and_withdrawal_have_no_numbers()
    -> Result<(), ProductError> {
        let (mut config, mut source) = fixture()?;
        for (magnitude, geometry, lifecycle, reason) in [
            (
                MagnitudeEstimate::Unavailable,
                source.geometry.clone(),
                LifecycleState::Growing,
                UnavailableReason::IncompatibleMagnitude,
            ),
            (
                MagnitudeEstimate::ProvisionalUncalibrated {
                    value: 6.0,
                    scale: "ML_hutton_boore1987_development".to_owned(),
                    uncertainty: None,
                },
                source.geometry.clone(),
                LifecycleState::Growing,
                UnavailableReason::IncompatibleMagnitude,
            ),
            (
                source.magnitude.clone(),
                SourceGeometry::UnknownTentative,
                LifecycleState::Growing,
                UnavailableReason::UnsupportedGeometry,
            ),
            (
                source.magnitude.clone(),
                source.geometry.clone(),
                LifecycleState::Expired,
                UnavailableReason::SourceWithdrawn,
            ),
        ] {
            source.magnitude = magnitude;
            source.geometry = geometry;
            source.lifecycle = lifecycle;
            let field = predict_field(
                &config,
                &source,
                &"a".repeat(64),
                &"b".repeat(64),
                Measure::Pga,
            )?;
            assert!(
                field
                    .cells
                    .iter()
                    .all(|c| c.prediction.is_none() && c.unavailable_reason == Some(reason))
            );
        }
        let (_, original) = fixture()?;
        source = original;
        config.grid = Grid::new("distant", 39.0, 40.0, -120.0, -119.0, 2, 2)?;
        let field = predict_field(
            &config,
            &source,
            &"a".repeat(64),
            &"b".repeat(64),
            Measure::Pgv,
        )?;
        assert!(field.cells.iter().all(|c| c.prediction.is_none()
            && c.unavailable_reason == Some(UnavailableReason::OutsideDistanceScope)));
        Ok(())
    }
    #[test]
    fn reader_refuses_false_precision_units_and_inconsistent_source() -> Result<(), ProductError> {
        let (config, source) = fixture()?;
        let original = predict_field(
            &config,
            &source,
            &"a".repeat(64),
            &"b".repeat(64),
            Measure::Pga,
        )?;
        let mut bad = original.clone();
        bad.units = "g".to_owned();
        assert!(bad.validate().is_err());
        let mut bad = original.clone();
        bad.revision += 1;
        assert!(bad.validate().is_err());
        let mut bad = original.clone();
        bad.cells[0].unavailable_reason = Some(UnavailableReason::IncompatibleMagnitude);
        assert!(bad.validate().is_err());
        let mut bad = original.clone();
        if let Some(p) = bad.cells[0].prediction.as_mut() {
            p.total_sigma_ln = Some(p.model_aleatory_sigma_ln);
        }
        assert!(bad.validate().is_err());
        let mut bad = original;
        bad.source.magnitude = MagnitudeEstimate::Unavailable;
        assert!(bad.validate().is_err());
        Ok(())
    }

    #[test]
    fn conditional_intensity_preserves_parent_scatter_basis_and_refusals()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_products::{
            intensity,
            source_intensity::{self, SourceIntensityField},
        };
        use sha2::{Digest, Sha256};
        let bits: Vec<u8> = source_intensity::COMPONENT_COEFFICIENTS
            .iter()
            .flatten()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(
            format!("{:x}", Sha256::digest(bits)),
            source_intensity::COMPONENT_COEFFICIENT_BITS_SHA256
        );
        let config = source_intensity::FieldConfig {
            component_model_id: source_intensity::COMPONENT_MODEL_ID.to_owned(),
            gmice_model_id: intensity::WORDEN_BILINEAR_ID.to_owned(),
            region: source_intensity::Region::California,
            distance_basis: source_intensity::DistanceBasis::PointHypocentralRuptureScenario,
        };
        let (prediction_config, mut source) = fixture()?;
        for measure in [Measure::Pga, Measure::Pgv] {
            let prediction = predict_field(
                &prediction_config,
                &source,
                &"a".repeat(64),
                &"b".repeat(64),
                measure,
            )?;
            let field = SourceIntensityField::from_prediction(
                prediction.clone(),
                "c".repeat(64),
                "d".repeat(64),
                config.clone(),
            )?;
            assert_eq!(field.input_prediction, prediction);
            assert_eq!(field.revision, source.revision);
            for cell in &field.cells {
                assert!(cell.estimate.is_some());
                assert!(cell.component_conversion.is_some());
                assert_eq!(cell.total_sigma_mmi, None);
                assert_eq!(cell.unavailable_reason, None);
            }
            let wire: SourceIntensityField = serde_json::from_slice(&serde_json::to_vec(&field)?)?;
            wire.validate()?;
            let mut bad = field.clone();
            bad.cells[0].total_sigma_mmi = Some(0.66);
            assert!(bad.validate().is_err());
            let mut bad = field.clone();
            if let Some(converted) = &mut bad.cells[0].component_conversion {
                converted.conversion_sigma_ln = 0.0;
            }
            assert!(bad.validate().is_err());
            let mut bad = field;
            if let Some(estimate) = &mut bad.cells[0].estimate {
                estimate.value += 0.5;
            }
            assert!(bad.validate().is_err());
        }
        for magnitude in [
            MagnitudeEstimate::Unavailable,
            MagnitudeEstimate::ProvisionalUncalibrated {
                value: 6.0,
                scale: "ML_hutton_boore1987_development".to_owned(),
                uncertainty: None,
            },
        ] {
            source.magnitude = magnitude;
            let prediction = predict_field(
                &prediction_config,
                &source,
                &"a".repeat(64),
                &"b".repeat(64),
                Measure::Pga,
            )?;
            let field = SourceIntensityField::from_prediction(
                prediction,
                "c".repeat(64),
                "d".repeat(64),
                config.clone(),
            )?;
            assert!(field.cells.iter().all(|c| c.estimate.is_none()
                && c.component_conversion.is_none()
                && c.unavailable_reason
                    == Some(source_intensity::IntensityUnavailable::InputPrediction {
                        reason: UnavailableReason::IncompatibleMagnitude
                    })));
        }
        let (_, mut source) = fixture()?;
        source.lifecycle = LifecycleState::Expired;
        let prediction = predict_field(
            &prediction_config,
            &source,
            &"a".repeat(64),
            &"b".repeat(64),
            Measure::Pga,
        )?;
        let field = SourceIntensityField::from_prediction(
            prediction,
            "c".repeat(64),
            "d".repeat(64),
            config.clone(),
        )?;
        assert!(field.cells.iter().all(|c| c.estimate.is_none()
            && c.unavailable_reason
                == Some(source_intensity::IntensityUnavailable::InputPrediction {
                    reason: UnavailableReason::SourceWithdrawn
                })));
        let (_, source) = fixture()?;
        let prediction = predict_field(
            &prediction_config,
            &source,
            &"a".repeat(64),
            &"b".repeat(64),
            Measure::Sa { period_s: 1.0 },
        )?;
        assert!(
            SourceIntensityField::from_prediction(
                prediction,
                "c".repeat(64),
                "d".repeat(64),
                config
            )
            .is_err()
        );
        Ok(())
    }
}
