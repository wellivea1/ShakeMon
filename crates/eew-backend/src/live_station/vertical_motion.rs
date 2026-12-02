//! Latest vertical-only PGA/PGV windows of declared vertical-only stations
//! (ADR-0114 stage 1b). Display evidence only: no intensity, site decision,
//! warning or horizontal equivalent is derived from these values.

use eew_core::{VERTICAL_MOTION_IDENTITY, VerticalMotionLane, VerticalWindowMotion};
use eew_domain::UtcTimestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const SCHEMA: &str = "eew.product.regional-vertical-motion/1";
pub const PRODUCT_ID: &str = "development.regional.vertical-motion";
pub const MAX_WINDOWS: usize = eew_core::MAX_RECENT_VERTICAL_WINDOWS;
pub const MAX_LANES: usize = 64;
pub const COMPONENT_BASIS: &str = "vertical_only";

/// One published product: every in-scope vertical-only station, by source.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Details {
    pub schema_version: String,
    pub lanes: Vec<Lane>,
}

impl Details {
    #[must_use]
    pub fn valid(&self) -> bool {
        self.schema_version == SCHEMA
            && self.lanes.len() <= MAX_LANES
            && self
                .lanes
                .windows(2)
                .all(|pair| pair[0].canonical_source < pair[1].canonical_source)
            && self.lanes.iter().all(Lane::valid)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    pub canonical_source: String,
    pub component_basis: String,
    pub response_profile: Value,
    pub method: String,
    pub counters: Counters,
    /// Oldest first, at most [`MAX_WINDOWS`].
    pub windows: Vec<Window>,
    pub warning_capability: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Counters {
    pub records_admitted: u64,
    pub records_other_source: u64,
    pub windows: u64,
    pub pga_available: u64,
    pub pgv_available: u64,
    pub resets: u64,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub window_index: i64,
    pub window_start_utc: UtcTimestamp,
    pub window_end_exclusive_utc: UtcTimestamp,
    pub reference_capture_record_id: String,
    pub pga: Peak,
    pub pgv: Peak,
    /// The observer restarted its conversion history at this window.
    pub reset: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Peak {
    pub unit: Value,
    /// Absolute peak of the vertical channel; never horizontal or converted.
    pub value: Option<f64>,
    pub unavailable: Option<Value>,
    pub method: String,
    pub valid_sample_count: usize,
}

impl Peak {
    fn from_core(motion: &VerticalWindowMotion) -> Result<Self, serde_json::Error> {
        Ok(Self {
            unit: serde_json::to_value(motion.unit)?,
            value: motion.vertical_peak,
            unavailable: motion.unavailable.map(serde_json::to_value).transpose()?,
            method: motion.method.to_owned(),
            valid_sample_count: motion.valid_sample_count,
        })
    }

    fn valid(&self) -> bool {
        match (self.value, &self.unavailable) {
            (Some(value), None) => value.is_finite() && value >= 0.0,
            (None, Some(_)) => true,
            _ => false,
        }
    }
}

impl Lane {
    /// Snapshot of a lane's recent windows and counters.
    pub fn from_lane(lane: &VerticalMotionLane) -> Result<Self, serde_json::Error> {
        let counters = lane.counters();
        Ok(Self {
            canonical_source: lane.declared().source().to_owned(),
            component_basis: COMPONENT_BASIS.to_owned(),
            response_profile: serde_json::to_value(lane.response())?,
            method: VERTICAL_MOTION_IDENTITY.to_owned(),
            counters: Counters {
                records_admitted: counters.records_admitted,
                records_other_source: counters.records_other_source,
                windows: counters.windows,
                pga_available: counters.pga_available,
                pgv_available: counters.pgv_available,
                resets: counters.resets,
            },
            windows: lane
                .recent()
                .map(|window| {
                    Ok(Window {
                        window_index: window.window_index,
                        window_start_utc: window.window_start_utc,
                        window_end_exclusive_utc: window.window_end_exclusive_utc,
                        reference_capture_record_id: window.reference_capture_record_id.clone(),
                        pga: Peak::from_core(&window.motion.pga)?,
                        pgv: Peak::from_core(&window.motion.pgv)?,
                        reset: window.motion.reset.is_some(),
                    })
                })
                .collect::<Result<_, serde_json::Error>>()?,
            warning_capability: false,
        })
    }

    /// Structural checks a reader applies before display.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.component_basis == COMPONENT_BASIS
            && !self.warning_capability
            && !self.canonical_source.is_empty()
            && self.windows.len() <= MAX_WINDOWS
            && u64::try_from(self.windows.len()).is_ok_and(|len| len <= self.counters.windows)
            && self.counters.pga_available <= self.counters.windows
            && self.counters.pgv_available <= self.counters.windows
            && self
                .windows
                .windows(2)
                .all(|pair| pair[0].window_index < pair[1].window_index)
            && self.windows.iter().all(|window| {
                window.window_start_utc < window.window_end_exclusive_utc
                    && !window.reference_capture_record_id.is_empty()
                    && window.pga.valid()
                    && window.pgv.valid()
            })
    }

    /// The newest window, if any.
    #[must_use]
    pub fn latest(&self) -> Option<&Window> {
        self.windows.last()
    }
}

#[cfg(test)]
mod tests {
    use super::{COMPONENT_BASIS, Counters, Details, Lane, MAX_WINDOWS, Peak, SCHEMA, Window};
    use eew_domain::UtcTimestamp;
    use serde_json::json;

    fn peak(value: Option<f64>) -> Peak {
        Peak {
            unit: json!("metres_per_second_squared"),
            value,
            unavailable: value.is_none().then(|| json!("conversion_warmup")),
            method: "native".to_owned(),
            valid_sample_count: 50,
        }
    }

    fn lane(source: &str, count: usize) -> Result<Lane, Box<dyn std::error::Error>> {
        let windows = (0..count)
            .map(|index| {
                let start = i64::try_from(index)? * 1_000_000_000;
                Ok(Window {
                    window_index: i64::try_from(index)?,
                    window_start_utc: UtcTimestamp::from_unix_nanos(start)?,
                    window_end_exclusive_utc: UtcTimestamp::from_unix_nanos(start + 1_000_000_000)?,
                    reference_capture_record_id: format!("record-{index}"),
                    pga: peak(Some(0.01)),
                    pgv: peak(None),
                    reset: index == 0,
                })
            })
            .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
        Ok(Lane {
            canonical_source: source.to_owned(),
            component_basis: COMPONENT_BASIS.to_owned(),
            response_profile: json!("compensated_anchor_v5"),
            method: eew_core::VERTICAL_MOTION_IDENTITY.to_owned(),
            counters: Counters {
                windows: u64::try_from(count)?,
                pga_available: u64::try_from(count)?,
                ..Counters::default()
            },
            windows,
            warning_capability: false,
        })
    }

    #[test]
    fn a_valid_product_round_trips_and_mislabelled_lanes_are_refused()
    -> Result<(), Box<dyn std::error::Error>> {
        let product = Details {
            schema_version: SCHEMA.to_owned(),
            lanes: vec![
                lane("FDSN:CI_ABC__H_H_Z", 3)?,
                lane("FDSN:CI_XYZ__H_N_Z", 1)?,
            ],
        };
        assert!(product.valid());
        let decoded: Details = serde_json::from_value(serde_json::to_value(&product)?)?;
        assert_eq!(decoded, product);
        assert_eq!(decoded.lanes[0].latest().map(|w| w.window_index), Some(2));

        let mut unsorted = product.clone();
        unsorted.lanes.reverse();
        assert!(!unsorted.valid());

        let one = lane("FDSN:CI_ABC__H_H_Z", 3)?;
        let mut warning = one.clone();
        warning.warning_capability = true;
        let mut horizontal = one.clone();
        horizontal.component_basis = "three_component".to_owned();
        let mut both = one.clone();
        both.windows[1].pga.unavailable = Some(json!("no_valid_samples"));
        let mut negative = one.clone();
        negative.windows[0].pga.value = Some(-1.0);
        let mut reordered = one.clone();
        reordered.windows.swap(0, 1);
        let mut anonymous = one.clone();
        anonymous.windows[2].reference_capture_record_id.clear();
        let mut overfull = lane("FDSN:CI_ABC__H_H_Z", MAX_WINDOWS + 1)?;
        overfull.counters.windows = u64::MAX;
        for refused in [
            warning, horizontal, both, negative, reordered, anonymous, overfull,
        ] {
            assert!(!refused.valid());
        }
        let mut extra = serde_json::to_value(&one)?;
        extra["horizontal_peak"] = json!(1.0);
        assert!(serde_json::from_value::<Lane>(extra).is_err());
        Ok(())
    }
}
