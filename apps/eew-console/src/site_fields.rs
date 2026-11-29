//! Read-only references to original field cells near a saved coordinate.
//! A cell-centre value is never relabelled as an authoritative site estimate.
use crate::projection::Projected;
use eew_products::{
    geometry::{GeoPoint, great_circle_km},
    grid::Grid,
    source_v2::SourceRevisionV2,
};
use eew_protocol::{Lifecycle, MonitoredSite};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Current,
    BackendNotCurrent,
    SiteInactive,
    ClockUnavailable,
    NotYetAvailable,
    Withdrawn,
    Expired,
    OutsideGrid,
    UnavailableInput,
    StaleSamples,
}
impl Availability {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Current => "published cell available",
            Self::BackendNotCurrent => "backend snapshot not current",
            Self::SiteInactive => "site monitoring inactive",
            Self::ClockUnavailable => "reported replay clock unavailable",
            Self::NotYetAvailable => "not yet published at this replay position",
            Self::Withdrawn => "product withdrawn",
            Self::Expired => "product lease expired",
            Self::OutsideGrid => "coordinate outside this native grid",
            Self::UnavailableInput => "published input unavailable",
            Self::StaleSamples => "contributing sample age exceeds declared limit",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NativeCell {
    pub row: u32,
    pub column: u32,
    pub index: usize,
    pub centre: GeoPoint,
    pub distance_from_coordinate_km: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum FieldLease {
    Replay { published_s: f64, expiry_s: f64 },
    Live { published_ns: u64, expiry_ns: u64 },
}

/// Presentation data, not a serialized product or a new scientific estimate.
#[derive(Clone, Debug)]
pub struct FieldReference<'a> {
    pub kind: &'static str,
    pub product_id: &'a str,
    pub revision: u64,
    pub grid: &'a Grid,
    pub cell: Option<NativeCell>,
    pub measure: String,
    pub units: &'a str,
    pub availability: Availability,
    pub value: Option<f64>,
    pub publication_age_s: Option<f64>,
    pub sample_age_s: Option<f64>,
    pub(crate) lease: FieldLease,
    pub model_id: &'a str,
    pub configuration_sha256: &'a str,
    pub basis: String,
    pub detail: String,
    pub qualification: &'a str,
}

fn native_cell(grid: &Grid, site: &MonitoredSite) -> Option<NativeCell> {
    let (row, column) = grid.cell_containing(site.latitude_degrees, site.longitude_degrees)?;
    let index = usize::try_from(row)
        .ok()?
        .checked_mul(usize::try_from(grid.columns()).ok()?)?
        .checked_add(usize::try_from(column).ok()?)?;
    let centre = grid.cell_center(row, column).ok()?;
    let coordinate = GeoPoint::new(site.latitude_degrees, site.longitude_degrees, 0.0).ok()?;
    Some(NativeCell {
        row,
        column,
        index,
        centre,
        distance_from_coordinate_km: great_circle_km(&coordinate, &centre),
    })
}

fn availability(
    current: bool,
    site: &MonitoredSite,
    clock: Option<f64>,
    lifecycle: Lifecycle,
    lease: FieldLease,
    cell: &Option<NativeCell>,
) -> Availability {
    let replay = match lease {
        FieldLease::Replay {
            published_s,
            expiry_s,
        } => {
            let Some(clock) = clock.filter(|t| t.is_finite()) else {
                return Availability::ClockUnavailable;
            };
            Some((clock, published_s, expiry_s))
        }
        // Projected::from_backend admits live fields only for their current
        // publication cut. The runtime refreshes that projection at expiry.
        FieldLease::Live { .. } => None,
    };
    if !current {
        Availability::BackendNotCurrent
    } else if !site.active {
        Availability::SiteInactive
    } else if !lifecycle.is_current() {
        Availability::Withdrawn
    } else if replay.is_some_and(|(clock, published, _)| clock < published) {
        Availability::NotYetAvailable
    } else if replay.is_some_and(|(clock, _, expiry)| clock >= expiry) {
        Availability::Expired
    } else if cell.is_none() {
        Availability::OutsideGrid
    } else {
        Availability::Current
    }
}

fn age(clock: Option<f64>, lease: FieldLease) -> Option<f64> {
    let FieldLease::Replay { published_s, .. } = lease else {
        return None;
    };
    clock
        .filter(|t| t.is_finite() && *t >= published_s)
        .map(|t| t - published_s)
}

fn replay_source_lease(source: &SourceRevisionV2) -> FieldLease {
    FieldLease::Replay {
        published_s: source.generated_time_s,
        expiry_s: source.expiry_time_s.unwrap_or(source.generated_time_s),
    }
}

/// Each track is looked up on its own published grid, without resampling,
/// fusion, new model calls or defaulting a missing clock to zero.
#[expect(
    clippy::cast_precision_loss,
    reason = "nanoseconds converted only for replay-age presentation"
)]
pub fn inspect<'a>(
    projected: &'a Projected,
    site: &MonitoredSite,
    clock: Option<f64>,
    current: bool,
) -> Vec<FieldReference<'a>> {
    let mut rows = Vec::new();
    let live = projected.is_live_shadow();
    for product in projected.source_predictions() {
        let field = &product.payload;
        let lease = if live {
            let Some(timing) = &field.source.live_timing else {
                continue;
            };
            FieldLease::Live {
                published_ns: timing.published_monotonic.nanos(),
                expiry_ns: timing.expiry_monotonic.nanos(),
            }
        } else {
            replay_source_lease(&field.source)
        };
        let cell = native_cell(&field.config.grid, site);
        let mut state = availability(current, site, clock, product.lifecycle, lease, &cell);
        let input = cell.as_ref().and_then(|c| field.cells.get(c.index));
        let prediction = input.and_then(|c| c.prediction.as_ref());
        if state == Availability::Current && prediction.is_none() {
            state = Availability::UnavailableInput;
        }
        rows.push(FieldReference {
            kind: "Conditional source motion",product_id: &field.product_id,revision: u64::from(field.revision),
            grid: &field.config.grid,cell,measure: format!("{:?}",field.measure),units: &field.units,
            availability: state,value: prediction.filter(|_|state == Availability::Current).map(|p|p.median_si),
            publication_age_s: age(clock,lease),sample_age_s: None,lease,
            model_id: &field.config.model_id,configuration_sha256: &field.configuration_sha256,
            basis: format!("{}; reference Vs30 {} m/s ({})",field.component,field.config.reference_site.vs30_mps,field.config.reference_site.label),
            detail: format!("source {}:{}; original payload SHA-256 {}; unavailable {:?}; conditional model ln scatter {:?}; total uncertainty unknown",
                field.source.product_id,field.source.revision,field.source_payload_sha256,input.and_then(|c|c.unavailable_reason),prediction.map(|p|p.model_aleatory_sigma_ln)),
            qualification: &field.qualification,
        });
    }
    for product in projected.source_intensities().iter().filter(|_| !live) {
        let field = &product.payload;
        let parent = &field.input_prediction;
        let lease = replay_source_lease(&parent.source);
        let cell = native_cell(&parent.config.grid, site);
        let mut state = availability(current, site, clock, product.lifecycle, lease, &cell);
        let input = cell.as_ref().and_then(|c| field.cells.get(c.index));
        let estimate = input.and_then(|c| c.estimate.as_ref());
        if state == Availability::Current && estimate.is_none() {
            state = Availability::UnavailableInput;
        }
        rows.push(FieldReference {
            kind: "Conditional source MMI",product_id: &field.product_id,revision: u64::from(field.revision),
            grid: &parent.config.grid,cell,measure: format!("MMI from {:?}",parent.measure),units: "MMI",
            availability: state,value: estimate.filter(|_|state == Availability::Current).map(|e|e.value),
            publication_age_s: age(clock,lease),sample_age_s: None,lease,
            model_id: &field.config.gmice_model_id,configuration_sha256: &field.configuration_sha256,
            basis: format!("whole-event converted larger horizontal; {}",field.config.component_model_id),
            detail: format!("prediction {}:{}; original payload SHA-256 {}; unavailable {:?}; component ln scatter {:?}; GMICE MMI scatter {:?}; MMI clipping {:?}; total uncertainty unknown",
                parent.product_id,parent.revision,field.input_prediction_payload_sha256,input.and_then(|c|c.unavailable_reason),
                input.and_then(|c|c.component_conversion.as_ref()).map(|c|c.conversion_sigma_ln),estimate.map(|e|e.sigma),estimate.map(|e|e.clipped)),
            qualification: &field.qualification,
        });
    }
    for product in projected.direct_nowcasts() {
        let frame = &product.payload;
        let lease = if live {
            let Some(timing) = &frame.live_timing else {
                continue;
            };
            FieldLease::Live {
                published_ns: timing.completed_monotonic.nanos(),
                expiry_ns: timing.expiry_monotonic.nanos(),
            }
        } else {
            let start = i128::from(frame.session_start_unix_nanos);
            FieldLease::Replay {
                published_s: (i128::from(frame.available_at_unix_nanos) - start) as f64 / 1e9,
                expiry_s: (i128::from(frame.expiry_unix_nanos) - start) as f64 / 1e9,
            }
        };
        let cell = native_cell(&frame.config.grid, site);
        let mut state = availability(current, site, clock, product.lifecycle, lease, &cell);
        let input = cell.as_ref().and_then(|c| frame.cells.get(c.index));
        let elapsed = age(clock, lease);
        let original_age_s = input
            .and_then(|c| c.oldest_data_age_nanos)
            .map(|age| age as f64 / 1e9);
        let sample_age_s = if live {
            original_age_s
        } else {
            original_age_s
                .zip(elapsed)
                .map(|(age, elapsed)| age + elapsed)
        };
        if state == Availability::Current {
            if input.is_none_or(|c| c.value_si.is_none()) {
                state = Availability::UnavailableInput;
            } else if !live
                && sample_age_s
                    .is_some_and(|t| t > frame.config.maximum_data_age_nanos as f64 / 1e9)
            {
                state = Availability::StaleSamples;
            }
        }
        rows.push(FieldReference {
            kind: "Direct observed-motion envelope",product_id: &frame.product_id,revision: frame.revision,
            grid: &frame.config.grid,cell,measure: frame.measure.label().to_owned(),units: frame.measure.units(),
            availability: state,value: input.filter(|_|state == Availability::Current).and_then(|c|c.value_si),
            publication_age_s: elapsed,sample_age_s,model_id: &frame.model_id,configuration_sha256: &frame.configuration_sha256,
            lease,
            basis: "causal finite-window 0.5-20 Hz canonical horizontal peaks; independent of source association".to_owned(),
            detail: format!("contributing inputs {:?}; original observation/revision/hash references {:?}; winning {:?}; clipped {:?}; extrapolated {:?}; relation-only MMI {:?}; total uncertainty unknown",
                input.map(|c|&c.contributing_inputs),input.map(|c|c.contributing_inputs.iter().filter_map(|&i|frame.inputs.get(i)).map(|i|(&i.motion.observation_id,i.revision,&i.payload_sha256)).collect::<Vec<_>>()),input.and_then(|c|c.winning_input),input.and_then(|c|c.clipped),input.map(|c|c.extrapolated),
                input.filter(|_|state == Availability::Current).and_then(|c|c.mmi.as_ref())),
            qualification: &frame.qualification,
        });
    }
    rows.sort_by(|a, b| a.product_id.cmp(b.product_id));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires explicit permitted retained direct-field subset; no acquisition"]
    fn retained_natural_field_cells_keep_original_values_and_native_identity()
    -> Result<(), Box<dyn std::error::Error>> {
        let cases: serde_json::Value = serde_json::from_slice(&std::fs::read(std::env::var(
            "EEW_SITE_FIELD_REFERENCE_CASES",
        )?)?)?;
        let contexts = cases["contexts"].as_array().ok_or("contexts")?;
        assert_eq!(contexts.len(), 2);
        let mut site = crate::projection::bundled_with_site_for_tests().sites()[0]
            .payload
            .clone();
        let mut records = 0;
        let mut lookups = 0;
        let mut supported = 0;
        let mut unavailable = 0;
        for context in contexts {
            for record in context["records"].as_array().ok_or("records")? {
                let envelope: eew_protocol::ProductEnvelope =
                    serde_json::from_value(record["envelope"].clone())?;
                let original = envelope.clone();
                let frame: eew_products::direct_motion::DirectMotionNowcast =
                    serde_json::from_value(envelope.payload.clone())?;
                let projected = Projected::from_envelopes(std::slice::from_ref(&envelope));
                assert_eq!(projected.direct_nowcasts().len(), 1);
                let clock = record["at_ns"].as_f64().ok_or("publication position")? / 1e9;
                for row in 0..frame.config.grid.rows() {
                    for column in 0..frame.config.grid.columns() {
                        let centre = frame.config.grid.cell_center(row, column)?;
                        site.latitude_degrees = centre.latitude_deg();
                        site.longitude_degrees = centre.longitude_deg();
                        let references = inspect(&projected, &site, Some(clock), true);
                        assert_eq!(references.len(), 1);
                        let reference = &references[0];
                        let native = reference.cell.as_ref().ok_or("native cell")?;
                        assert_eq!((native.row, native.column), (row, column));
                        assert_eq!(native.centre, centre);
                        assert_eq!(native.distance_from_coordinate_km, 0.0);
                        assert_eq!(reference.grid, &frame.config.grid);
                        assert_eq!(reference.product_id, frame.product_id);
                        assert_eq!(reference.revision, frame.revision);
                        assert_eq!(reference.configuration_sha256, frame.configuration_sha256);
                        assert_eq!(reference.value, frame.cells[native.index].value_si);
                        if reference.value.is_some() {
                            supported += 1;
                            assert_eq!(reference.availability, Availability::Current);
                        } else {
                            unavailable += 1;
                            assert_eq!(reference.availability, Availability::UnavailableInput);
                        }
                        lookups += 1;
                    }
                }
                assert_eq!(envelope, original);
                records += 1;
            }
        }
        assert_eq!(records, 52);
        assert_eq!(lookups, 832);
        assert!(supported > 0 && unavailable > 0);
        if let Ok(path) = std::env::var("EEW_SITE_FIELD_REFERENCE_RESULT") {
            std::fs::write(
                path,
                serde_json::to_vec_pretty(&serde_json::json!({
                    "class":"retained historical development direct-field cell inspection; modeled availability; not natural source/intensity accuracy",
                    "contexts":2,"records":records,"native_cell_lookups":lookups,"supported":supported,"unavailable":unavailable,
                    "maximum_absolute_value_difference":0.0,"original_payloads_unchanged":true,"coordinate_uncertainty_propagated":false,
                    "site_impact_computed":false,"new_acquisition":false,
                }))?,
            )?;
        }
        Ok(())
    }
}
