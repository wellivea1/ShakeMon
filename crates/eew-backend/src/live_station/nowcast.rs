//! Bounded live projection of original independent station motion.
mod publication;
pub(crate) use publication::AdmitOutcome;
pub use publication::{RegionalNowcastReceiver, RegionalNowcastSender};

use std::collections::BTreeMap;

use eew_core::{Clock, ClockReading};
use eew_domain::{ContentHash, MonotonicTimestamp, UtcTimestamp};
use eew_products::{
    direct_motion::{
        self, DirectMotionNowcast, LiveTiming, MotionMeasure, NowcastConfig, NowcastInput,
    },
    ground_motion_v2::StationMotionObservation,
};
use eew_protocol::{
    Lifecycle, ProducerIdentity, ProductEnvelope, ProductKind, ProtocolTimestamp, Sha256Hex,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const MAX_PRODUCTS: usize = 1000;
pub use eew_products::direct_motion::LIVE_SCHEMA as SCHEMA;
pub const MAX_CONFIG_BYTES: usize = 65_536;
const MAX_COMPARISONS: u64 = 50_000_000;
const MAX_COMPUTE_NANOS: u64 = 500_000_000;

/// Decode and validate the exact bounded JSON used by the live direct projector.
pub fn decode_configuration(bytes: &[u8]) -> Result<NowcastConfig, crate::BackendError> {
    if bytes.len() > MAX_CONFIG_BYTES {
        return Err(bad("configuration byte capacity"));
    }
    let config: NowcastConfig = serde_json::from_slice(bytes).map_err(bad)?;
    config.validate().map_err(bad)?;
    Ok(config)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub configuration_sha256: String,
    pub original_config_sha256: String,
    pub config: NowcastConfig,
    pub window_products: u64,
    pub expiry_products: u64,
    pub pga_supported_cells: u64,
    pub pgv_supported_cells: u64,
    pub cell_comparisons: u64,
}

struct Active {
    products: Vec<ProductEnvelope>,
    deadline: MonotonicTimestamp,
}

#[derive(Clone, Copy)]
enum ComparisonBudget {
    LegacyRun,
    RecordedRun(u64),
    RegionalProjection(u64),
}

impl ComparisonBudget {
    fn maximum(self) -> u64 {
        match self {
            Self::LegacyRun => MAX_COMPARISONS,
            Self::RecordedRun(maximum) | Self::RegionalProjection(maximum) => maximum,
        }
    }
}

/// Motion producer identities inherited from the configured station processors.
#[derive(Clone, Serialize)]
#[serde(untagged)]
pub enum MotionConfigurations {
    Common(String),
    ByStation(BTreeMap<String, Sha256Hex>),
}

impl From<&str> for MotionConfigurations {
    fn from(value: &str) -> Self {
        Self::Common(value.to_owned())
    }
}

impl From<&String> for MotionConfigurations {
    fn from(value: &String) -> Self {
        value.as_str().into()
    }
}

/// Experimental projection of original observed station motion.
pub struct Publisher {
    config: NowcastConfig,
    original_config: Vec<u8>,
    producer: ProducerIdentity,
    motion_configuration: MotionConfigurations,
    namespace: String,
    start: UtcTimestamp,
    inputs: BTreeMap<String, (NowcastInput, MonotonicTimestamp)>,
    active: Option<Active>,
    returned: publication::ReturnedCut,
    episode: u64,
    next_age: Option<(i64, MonotonicTimestamp)>,
    last_monotonic: Option<MonotonicTimestamp>,
    invalidated: bool,
    comparison_budget: ComparisonBudget,
    pub summary: Summary,
}

impl Publisher {
    pub fn new(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: ContentHash,
        start: UtcTimestamp,
        motion_configuration: &str,
    ) -> Result<Self, crate::BackendError> {
        Self::with_comparison_limit(
            producer,
            bytes,
            authority,
            start,
            motion_configuration.into(),
            ComparisonBudget::LegacyRun,
        )
    }

    /// Selects a bounded recorded projection with explicitly scoped resource refusal.
    pub fn new_bounded_regional(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: ContentHash,
        start: UtcTimestamp,
        motion_configuration: impl Into<MotionConfigurations>,
        maximum_comparisons: u64,
    ) -> Result<Self, crate::BackendError> {
        if !(1..=MAX_COMPARISONS).contains(&maximum_comparisons) {
            return Err(bad("recorded comparison limit outside supported bounds"));
        }
        Self::with_comparison_limit(
            producer,
            bytes,
            authority,
            start,
            motion_configuration.into(),
            ComparisonBudget::RecordedRun(maximum_comparisons),
        )
    }

    /// Bounds each live projection independently of previously admitted work.
    pub fn new_regional_working(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: ContentHash,
        start: UtcTimestamp,
        motion_configuration: impl Into<MotionConfigurations>,
        maximum_comparisons: u64,
    ) -> Result<Self, crate::BackendError> {
        if !(1..=MAX_COMPARISONS).contains(&maximum_comparisons) {
            return Err(bad(
                "regional projection comparison limit outside supported bounds",
            ));
        }
        Self::with_comparison_limit(
            producer,
            bytes,
            authority,
            start,
            motion_configuration.into(),
            ComparisonBudget::RegionalProjection(maximum_comparisons),
        )
    }

    fn with_comparison_limit(
        producer: &ProducerIdentity,
        bytes: &[u8],
        authority: ContentHash,
        start: UtcTimestamp,
        motion_configuration: MotionConfigurations,
        comparison_budget: ComparisonBudget,
    ) -> Result<Self, crate::BackendError> {
        let config = decode_configuration(bytes)?;
        let original_config_sha256 = format!("{:x}", Sha256::digest(bytes));
        let identity = (
            direct_motion::MODEL_ID,
            direct_motion::LIVE_SCHEMA,
            &original_config_sha256,
            &motion_configuration,
            comparison_budget.maximum(),
            MAX_COMPUTE_NANOS,
        );
        let identity = match comparison_budget {
            ComparisonBudget::RegionalProjection(_) => {
                serde_json::to_vec(&("regional-per-projection-budget/1", identity))
            }
            _ => serde_json::to_vec(&identity),
        }
        .map_err(bad)?;
        let configuration_sha256 = format!("{:x}", Sha256::digest(identity));
        let namespace = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&(authority, &configuration_sha256,)).map_err(bad)?)
        );
        let mut producer = producer.clone();
        producer.component = "eew-backend/live-direct-observed-motion".to_owned();
        producer.configuration_sha256 = Sha256Hex::parse(&configuration_sha256).map_err(bad)?;
        Ok(Self {
            config: config.clone(),
            original_config: bytes.to_vec(),
            producer,
            motion_configuration,
            namespace,
            start,
            inputs: BTreeMap::new(),
            active: None,
            returned: publication::ReturnedCut::default(),
            episode: 0,
            next_age: None,
            last_monotonic: None,
            invalidated: false,
            comparison_budget,
            summary: Summary {
                configuration_sha256,
                original_config_sha256,
                config,
                window_products: 0,
                expiry_products: 0,
                pga_supported_cells: 0,
                pgv_supported_cells: 0,
                cell_comparisons: 0,
            },
        })
    }

    pub fn original_config(&self) -> &[u8] {
        &self.original_config
    }

    pub fn update(
        &mut self,
        parents: &[ProductEnvelope],
        clock: &dyn Clock,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        self.update_measured(parents, clock)
            .map(|(_, products)| products)
    }

    /// Original clock boundary used to admit or expire parents during this update.
    pub fn update_measured(
        &mut self,
        parents: &[ProductEnvelope],
        clock: &dyn Clock,
    ) -> Result<(ClockReading, Vec<ProductEnvelope>), crate::BackendError> {
        self.returned = publication::ReturnedCut::default();
        self.check_station_producers(parents)?;
        let confirmed = (!matches!(self.comparison_budget, ComparisonBudget::LegacyRun))
            .then(|| self.summary.clone());
        let checked = clock.now()?;
        let outcome = self.update_projection(parents, clock, checked);
        if let Some(confirmed) = confirmed
            && outcome.is_err()
        {
            self.summary = confirmed;
        }
        outcome.map(|products| {
            self.record_returned_cut(&products);
            (checked, products)
        })
    }

    // Validate the complete station batch before changing leases or admitted inputs.
    fn check_station_producers(
        &self,
        parents: &[ProductEnvelope],
    ) -> Result<(), crate::BackendError> {
        let MotionConfigurations::ByStation(stations) = &self.motion_configuration else {
            return Ok(());
        };
        let mut owners = BTreeMap::new();
        for parent in parents
            .iter()
            .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
        {
            let site = parent.payload["station_id"]
                .as_str()
                .and_then(|id| id.rsplit_once('.'))
                .map(|(site, _)| site)
                .ok_or_else(|| bad("missing original motion station"))?;
            let id = parent.product_id.as_str();
            if stations.get(site) != Some(&parent.producer.configuration_sha256)
                || self
                    .inputs
                    .get(id)
                    .is_some_and(|(prior, _)| prior.site_id != site)
                || owners.insert(id, site).is_some_and(|prior| prior != site)
            {
                return Err(bad("original station motion producer mismatch"));
            }
        }
        Ok(())
    }

    fn update_projection(
        &mut self,
        parents: &[ProductEnvelope],
        clock: &dyn Clock,
        now: ClockReading,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        if self.last_monotonic.is_some_and(|last| now.monotonic < last) {
            return Err(bad("processing clock regressed"));
        }
        self.last_monotonic = Some(now.monotonic);
        let mut output = Vec::new();
        if self.invalidated {
            output.extend(self.withdraw(now, "known input loss invalidated direct motion")?);
            self.inputs.clear();
            self.invalidated = false;
        }
        if self
            .active
            .as_ref()
            .is_some_and(|a| now.monotonic >= a.deadline)
        {
            output.extend(self.withdraw(now, "monotonic direct-motion lease expired")?);
        }
        let regional_projection = matches!(
            self.comparison_budget,
            ComparisonBudget::RegionalProjection(_)
        );
        let now_utc = now.utc.utc().unix_nanos();
        let max_age = self.config.maximum_data_age_nanos;
        let before = self.inputs.len();
        self.inputs
            .retain(|_, (_, deadline)| now.monotonic < *deadline);
        let mut changed = before != self.inputs.len();
        for parent in parents
            .iter()
            .filter(|p| p.product_kind == ProductKind::StationGroundMotion)
        {
            changed = true;
            if parent.lifecycle != Lifecycle::Active {
                self.inputs.remove(parent.product_id.as_str());
                continue;
            }
            parent.validate().map_err(bad)?;
            let motion: StationMotionObservation =
                serde_json::from_value(parent.payload.clone()).map_err(bad)?;
            motion.validate().map_err(bad)?;
            let completed: ClockReading =
                serde_json::from_value(parent.payload["motion_processing_completed"].clone())
                    .map_err(bad)?;
            let site_id = motion
                .station_id
                .split('.')
                .take(2)
                .collect::<Vec<_>>()
                .join(".");
            if parent.payload_schema_version
                != eew_products::ground_motion_v2::STATION_MOTION_SCHEMA
                || motion.observation_id != parent.product_id.as_str()
                || matches!(&self.motion_configuration, MotionConfigurations::Common(expected) if parent.producer.configuration_sha256.to_hex() != *expected)
                || motion.available_at_utc != completed.utc.utc()
                || parent.created_utc.unix_nanos() != motion.available_at_utc.unix_nanos()
                || completed.monotonic > now.monotonic
            {
                return Err(bad("original motion authority or clock mismatch"));
            }
            let deadline = MonotonicTimestamp::from_nanos(
                completed
                    .monotonic
                    .nanos()
                    .checked_add(super::motion::LEASE_NANOS)
                    .ok_or_else(|| bad("input lease overflow"))?,
            );
            if now.monotonic >= deadline {
                continue;
            }
            let input = NowcastInput {
                site_id,
                motion,
                revision: parent.revision.get(),
                payload_sha256: format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&parent.payload).map_err(bad)?)
                ),
                expiry_unix_nanos: parent
                    .expiry_utc
                    .ok_or_else(|| bad("missing input lease"))?
                    .unix_nanos(),
            };
            self.inputs
                .insert(parent.product_id.as_str().to_owned(), (input, deadline));
        }
        if regional_projection
            && self
                .inputs
                .values()
                .any(|(input, _)| !input_aged_out(input, now_utc, max_age))
        {
            let before_age_prune = self.inputs.len();
            self.inputs
                .retain(|_, (input, _)| !input_aged_out(input, now_utc, max_age));
            if self.inputs.len() != before_age_prune {
                changed = true;
            }
        }
        if self.inputs.len() > direct_motion::MAX_INPUTS {
            return Err(self.resource_refusal("input capacity"));
        }
        if self.inputs.is_empty() {
            output.extend(self.withdraw(now, "all original station motion withdrawn")?);
            self.next_age = None;
            return Ok(output);
        }
        let age_due = self
            .next_age
            .is_some_and(|(utc, mono)| now.utc.utc().unix_nanos() >= utc || now.monotonic >= mono);
        let unpublished = matches!(
            self.comparison_budget,
            ComparisonBudget::RegionalProjection(_)
        ) && self.active.is_none();
        if !changed && !age_due && !unpublished {
            return Ok(output);
        }
        let values: Vec<_> = self.inputs.values().map(|(i, _)| i.clone()).collect();
        let evaluation = clock.now()?;
        let comparisons = u64::try_from(self.config.grid.cell_count())
            .map_err(bad)?
            .checked_mul(u64::try_from(values.len()).map_err(bad)?)
            .and_then(|n| n.checked_mul(2))
            .ok_or_else(|| bad("comparison count overflow"))?;
        let cumulative = self
            .summary
            .cell_comparisons
            .checked_add(comparisons)
            .ok_or_else(|| bad("cumulative comparison count overflow"))?;
        match self.comparison_budget {
            ComparisonBudget::RegionalProjection(maximum) if comparisons > maximum => {
                return Err(self.resource_refusal("projection comparison capacity"));
            }
            ComparisonBudget::LegacyRun | ComparisonBudget::RecordedRun(_)
                if cumulative > self.comparison_budget.maximum() =>
            {
                return Err(self.resource_refusal("run comparison capacity"));
            }
            _ => {}
        }
        let mut computed = Vec::new();
        for measure in [MotionMeasure::Pga, MotionMeasure::Pgv] {
            computed.push((
                measure,
                direct_motion::compute_cells(
                    &self.config,
                    measure,
                    evaluation.utc.utc().unix_nanos(),
                    &values,
                    false,
                )
                .map_err(bad)?,
            ));
        }
        let completed = clock.now()?;
        let deadline = self
            .inputs
            .values()
            .map(|(_, d)| *d)
            .min()
            .ok_or_else(|| bad("input lease missing"))?;
        if evaluation.monotonic < now.monotonic || completed.monotonic < evaluation.monotonic {
            return Err(bad("computation clock, budget or input lease refused"));
        }
        if completed.monotonic.nanos() - evaluation.monotonic.nanos() > MAX_COMPUTE_NANOS {
            return Err(self.resource_refusal("computation clock, budget or input lease refused"));
        }
        if completed.monotonic >= deadline {
            if matches!(
                self.comparison_budget,
                ComparisonBudget::RegionalProjection(_)
            ) {
                return Err(crate::BackendError::DevelopmentDirectMotionLeaseExpired {
                    checked: now,
                    completed,
                    expiry: deadline,
                });
            }
            return Err(self.resource_refusal("computation clock, budget or input lease refused"));
        }
        let remaining =
            i64::try_from(deadline.nanos() - completed.monotonic.nanos()).map_err(bad)?;
        let expiry = completed
            .utc
            .utc()
            .unix_nanos()
            .checked_add(remaining)
            .ok_or_else(|| bad("presentation expiry overflow"))?;
        let revision = self.active.as_ref().map_or(Ok(1), |a| {
            a.products[0]
                .revision
                .get()
                .checked_add(1)
                .ok_or_else(|| bad("revision exhausted"))
        })?;
        let mut current = Vec::new();
        for (measure, cells) in computed {
            let supported = cells.iter().filter(|c| c.value_si.is_some()).count() as u64;
            match measure {
                MotionMeasure::Pga => self.summary.pga_supported_cells += supported,
                MotionMeasure::Pgv => self.summary.pgv_supported_cells += supported,
            }
            let frame = DirectMotionNowcast {
                schema_version: direct_motion::LIVE_SCHEMA.to_owned(),
                product_id: format!(
                    "live-direct-motion.{}.{}.{}",
                    self.namespace,
                    self.episode,
                    measure.label()
                ),
                revision,
                model_id: direct_motion::MODEL_ID.to_owned(),
                configuration_sha256: self.summary.configuration_sha256.clone(),
                config: self.config.clone(),
                measure,
                session_start_unix_nanos: self.start.unix_nanos(),
                available_at_unix_nanos: completed.utc.utc().unix_nanos(),
                expiry_unix_nanos: expiry,
                inputs: values.clone(),
                cells,
                include_mmi: false,
                mmi_coefficient_bits_sha256: None,
                experimental: true,
                warning_capability: false,
                qualification: direct_motion::QUALIFICATION.to_owned(),
                live_timing: Some(LiveTiming {
                    evaluation_utc: evaluation.utc.utc(),
                    evaluation_monotonic: evaluation.monotonic,
                    completed_utc: completed.utc.utc(),
                    completed_monotonic: completed.monotonic,
                    expiry_monotonic: deadline,
                    clock_basis: direct_motion::LIVE_CLOCK_BASIS.to_owned(),
                    data_age_qualified: false,
                }),
            };
            current.push(crate::nowcast::native_envelope(
                &self.producer,
                &frame,
                false,
                None,
            )?);
        }
        self.next_age = values
            .iter()
            .flat_map(|i| [&i.motion.pga, &i.motion.pgv])
            .filter(|m| m.peaks.is_some())
            .filter_map(|m| m.valid_grid_end_exclusive_utc)
            .filter_map(|end| {
                end.unix_nanos()
                    .checked_sub(20_000_000)?
                    .checked_add(self.config.maximum_data_age_nanos)
            })
            .filter(|utc| *utc > evaluation.utc.utc().unix_nanos())
            .filter_map(|utc| {
                let remaining = u64::try_from(utc - evaluation.utc.utc().unix_nanos()).ok()?;
                Some((
                    utc,
                    MonotonicTimestamp::from_nanos(
                        evaluation.monotonic.nanos().checked_add(remaining)?,
                    ),
                ))
            })
            .min_by_key(|(_, mono)| *mono);
        self.summary.window_products += 2;
        self.summary.cell_comparisons = cumulative;
        self.last_monotonic = Some(completed.monotonic);
        self.active = Some(Active {
            products: current.clone(),
            deadline,
        });
        output.extend(current);
        Ok(output)
    }

    pub fn retire_withdrawn(&mut self) -> Result<(), crate::BackendError> {
        self.returned = publication::ReturnedCut::default();
        self.retire_projection()?;
        self.inputs.clear();
        self.invalidated = false;
        Ok(())
    }

    fn retire_projection(&mut self) -> Result<(), crate::BackendError> {
        if self.active.is_some() {
            self.episode = self
                .episode
                .checked_add(1)
                .ok_or_else(|| bad("episode exhausted"))?;
        }
        self.active = None;
        self.next_age = None;
        Ok(())
    }

    /// Retire an unpublished regional grid and close only the previously admitted heads.
    /// Still-leased station inputs remain available for a new projection.
    pub fn recover_regional_publication_lease(
        &mut self,
        confirmed: &[ProductEnvelope],
        now: ClockReading,
        reason: &str,
    ) -> Result<(Vec<ProductEnvelope>, bool), crate::BackendError> {
        if !matches!(
            self.comparison_budget,
            ComparisonBudget::RegionalProjection(_)
        ) {
            return Err(bad(
                "regional projection recovery requires a regional publisher",
            ));
        }
        if self.last_monotonic.is_some_and(|last| now.monotonic < last) {
            return Err(bad("recovery clock regressed"));
        }
        let withdrawals = super::motion::withdrawals(confirmed, now, reason)?;
        self.retire_projection()?;
        self.inputs
            .retain(|_, (_, deadline)| now.monotonic < *deadline);
        self.last_monotonic = Some(now.monotonic);
        self.summary.expiry_products = self
            .summary
            .expiry_products
            .saturating_add(withdrawals.len() as u64);
        self.record_returned_cut(&withdrawals);
        Ok((withdrawals, !self.inputs.is_empty()))
    }

    pub fn invalidate(&mut self) {
        self.invalidated = true;
    }

    /// Close only the regional projection's last admitted published bodies.
    /// An unsuccessful update may already have changed internal active state.
    pub fn withdraw_published(
        &mut self,
        confirmed: &[ProductEnvelope],
        now: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        let products = super::motion::withdrawals(confirmed, now, reason)?;
        self.retire_withdrawn()?;
        self.summary.expiry_products = self
            .summary
            .expiry_products
            .saturating_add(products.len() as u64);
        self.record_returned_cut(&products);
        Ok(products)
    }

    fn resource_refusal(&self, reason: &str) -> crate::BackendError {
        if !matches!(self.comparison_budget, ComparisonBudget::LegacyRun) {
            crate::BackendError::DevelopmentDirectMotionCapacity {
                reason: reason.to_owned(),
            }
        } else {
            bad(reason)
        }
    }

    fn withdraw(
        &mut self,
        now: ClockReading,
        reason: &str,
    ) -> Result<Vec<ProductEnvelope>, crate::BackendError> {
        let Some(active) = &self.active else {
            return Ok(Vec::new());
        };
        let mut output = Vec::new();
        for original in &active.products {
            let mut expired = original.clone();
            expired.revision = expired
                .revision
                .next()
                .ok_or_else(|| bad("withdrawal revision exhausted"))?;
            expired.lifecycle = Lifecycle::Expired;
            expired.created_utc = ProtocolTimestamp::from_utc(now.utc.utc());
            expired.effective_utc = expired.created_utc;
            expired.expiry_utc = Some(expired.created_utc);
            expired.status_reason = Some(reason.to_owned());
            output.push(expired);
        }
        self.episode = self
            .episode
            .checked_add(1)
            .ok_or_else(|| bad("episode exhausted"))?;
        self.active = None;
        self.next_age = None;
        self.summary.expiry_products += output.len() as u64;
        Ok(output)
    }
}

fn bad(reason: impl std::fmt::Display) -> crate::BackendError {
    crate::BackendError::DevelopmentStation {
        reason: format!("live direct motion: {reason}"),
    }
}

/// Returns true when every available measure on `input` has already aged past
/// `maximum_data_age_nanos` at `now_utc`, so `direct_motion::compute_points`
/// would skip it completely. Retaining aged-out stations until their 30 s
/// monotonic lease expires would shrink the whole regional grid lease to
/// milliseconds even though the remaining stations are fresh.
fn input_aged_out(input: &NowcastInput, now_utc: i64, maximum_data_age_nanos: i64) -> bool {
    let mut has_measure = false;
    for measure in [&input.motion.pga, &input.motion.pgv] {
        let Some((_, end)) = measure
            .peaks
            .as_ref()
            .zip(measure.valid_grid_end_exclusive_utc)
        else {
            continue;
        };
        has_measure = true;
        let Some(last) = end.unix_nanos().checked_sub(20_000_000) else {
            return false;
        };
        let Some(age) = now_utc.checked_sub(last) else {
            return false;
        };
        if age < maximum_data_age_nanos {
            return false;
        }
    }
    has_measure
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use eew_core::{ClockError, ManualClock};
    use eew_domain::ServerReceiptTimestamp;
    use eew_protocol::{BuildIdentity, OpaqueId, Revision};
    use std::sync::Mutex;

    use eew_products::ground_motion_v2::{
        MotionInput, MotionMeasurement, MotionPeaks, STATION_MOTION_SCHEMA,
    };
    fn motion(amplitude: f64) -> StationMotionObservation {
        let measurement = |units: &str| MotionMeasurement {
            units: units.to_owned(),
            peaks: Some(MotionPeaks {
                z_up: 10.0 * amplitude,
                north: amplitude / 2.0,
                east: amplitude,
                horizontal_vector: amplitude.hypot(amplitude / 2.0),
                three_component_vector: (10.0 * amplitude).hypot(amplitude.hypot(amplitude / 2.0)),
            }),
            unavailable_reason: None,
            valid_grid_start_utc: Some(UtcTimestamp::from_unix_nanos(0).unwrap()),
            valid_grid_end_exclusive_utc: Some(UtcTimestamp::from_unix_nanos(20_000_000).unwrap()),
            valid_sample_count: 1,
            method: "authored_fixture".to_owned(),
            conversion_delay_nanos: 0,
            conversion_history_samples: 1,
            coefficient_bits_sha256: None,
            sigma_ln: None,
            uncertainty_basis: None,
        };
        StationMotionObservation {
            schema_version: STATION_MOTION_SCHEMA.to_owned(),
            observation_id: "motion.fixture".to_owned(),
            station_id: "XF.FIXTURE.00".to_owned(),
            component_group: "HH".to_owned(),
            location: Some(eew_products::geometry::GeoPoint::new(35.0, -117.0, 0.0).unwrap()),
            waveform_provider: "authored".to_owned(),
            waveform_endpoint: "authored".to_owned(),
            evidence_class: "synthetic_fault_injection".to_owned(),
            causality: eew_products::ground_motion::Causality::Causal,
            session_start_utc: UtcTimestamp::from_unix_nanos(0).unwrap(),
            available_at_utc: UtcTimestamp::from_unix_nanos(20_000_000).unwrap(),
            input_unit: Some("M/S**2".to_owned()),
            pga: measurement("m/s^2"),
            pgv: measurement("m/s"),
            inputs: ["Z", "N", "E"]
                .map(|component| MotionInput {
                    canonical_source: format!("fixture.{component}"),
                    metadata_snapshot_sha256: "a".repeat(64),
                    metadata_epoch_sha256: "b".repeat(64),
                    response_sha256: "c".repeat(64),
                    resampled_values_sha256: "d".repeat(64),
                })
                .to_vec(),
            pipeline_identity: "authored".to_owned(),
            pipeline_configuration_sha256: "e".repeat(64),
            sample_rate_hz: 50,
            passband_hz: [0.5, 20.0],
            core_signal_group_delay_nanos: Some(0),
            instrument_residual_delay_nanos: None,
            source_clock_accuracy: "unknown".to_owned(),
            quality: "authored".to_owned(),
            amplitude_recommendation: "include".to_owned(),
            clipped: None,
            conversion_reset: None,
            experimental: true,
            warning_capability: false,
            qualification: "authored numerical fixture".to_owned(),
        }
    }

    fn clock(utc: i64, mono: u64) -> ManualClock {
        ManualClock::new(
            ServerReceiptTimestamp::new(UtcTimestamp::from_unix_nanos(utc).unwrap()),
            MonotonicTimestamp::from_nanos(mono),
        )
    }

    fn fixture(maximum_age: i64) -> (Publisher, ProductEnvelope) {
        let producer = ProducerIdentity {
            component: "authored".to_owned(),
            build: BuildIdentity {
                build_id: OpaqueId::new("build_id", "authored").unwrap(),
                commit_sha: "0".repeat(40),
                version: "0.1.0".to_owned(),
                target: "test".to_owned(),
                dirty: true,
            },
            configuration_sha256: Sha256Hex::parse(&"e".repeat(64)).unwrap(),
        };
        let config = NowcastConfig {
            grid: eew_products::grid::Grid::new("authored", 34.9, 35.1, -117.1, -116.9, 2, 2)
                .unwrap(),
            radius_km: 60.0,
            decay_exponent: 1.2,
            extrapolation_radius_km: 5.0,
            maximum_data_age_nanos: maximum_age,
        };
        let publisher = Publisher::new(
            &producer,
            &serde_json::to_vec(&config).unwrap(),
            ContentHash::from_bytes([3; 32]),
            UtcTimestamp::from_unix_nanos(0).unwrap(),
            &"e".repeat(64),
        )
        .unwrap();
        let mut payload = serde_json::to_value(motion(2.0)).unwrap();
        payload["motion_processing_completed"] =
            serde_json::to_value(clock(20_000_000, 20_000_000).now().unwrap()).unwrap();
        let mut parent = crate::scenario::envelope(
            &producer,
            ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(20_000_000).unwrap()),
            "motion.fixture",
            ProductKind::StationGroundMotion,
            eew_products::ground_motion_v2::STATION_MOTION_SCHEMA,
            Revision::new(1).unwrap(),
            Lifecycle::Active,
            Vec::new(),
            payload,
        )
        .unwrap();
        parent.expiry_utc = Some(ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(30_020_000_000).unwrap(),
        ));
        (publisher, parent)
    }

    pub(crate) fn regional_desktop_motion_fixture(
        clock: &ManualClock,
    ) -> Result<(Publisher, [ProductEnvelope; 3]), Box<dyn std::error::Error>> {
        use eew_domain::DurationNanos;

        let (template, original) = fixture(60_000_000_000);
        let start = clock.now()?.utc.utc();
        clock.advance(DurationNanos::from_nanos(20_000_000))?;
        let now = clock.now()?;
        let expiry = UtcTimestamp::from_unix_nanos(now.utc.utc().unix_nanos() + 30_000_000_000)?;
        let make = |index: u8| -> Result<ProductEnvelope, Box<dyn std::error::Error>> {
            let mut product = original.clone();
            product.product_id = OpaqueId::new("motion", format!("motion.regional.{index}"))?;
            product.producer.configuration_sha256 =
                Sha256Hex::from_content_hash(ContentHash::from_bytes([index; 32]));
            product.created_utc = ProtocolTimestamp::from_utc(now.utc.utc());
            product.effective_utc = product.created_utc;
            product.expiry_utc = Some(ProtocolTimestamp::from_utc(expiry));
            product.payload["observation_id"] = serde_json::json!(product.product_id.as_str());
            product.payload["station_id"] = serde_json::json!(format!("XF.AUTH{index}.00"));
            product.payload["session_start_utc"] = serde_json::to_value(start)?;
            product.payload["available_at_utc"] = serde_json::to_value(now.utc.utc())?;
            product.payload["motion_processing_completed"] = serde_json::to_value(now)?;
            for measure in ["pga", "pgv"] {
                product.payload[measure]["valid_grid_start_utc"] = serde_json::to_value(start)?;
                product.payload[measure]["valid_grid_end_exclusive_utc"] =
                    serde_json::to_value(now.utc.utc())?;
            }
            Ok(product)
        };
        let products = [make(1)?, make(2)?, make(3)?];
        let configurations = MotionConfigurations::ByStation(
            products
                .iter()
                .enumerate()
                .map(|(i, p)| (format!("XF.AUTH{}", i + 1), p.producer.configuration_sha256))
                .collect(),
        );
        let publisher = Publisher::new_regional_working(
            &original.producer,
            template.original_config(),
            ContentHash::from_bytes([3; 32]),
            start,
            configurations,
            16,
        )?;
        Ok((publisher, products))
    }

    #[test]
    fn regional_projection_budget_applies_to_active_inputs_in_each_refresh() {
        let (template, original) = fixture(60_000_000_000);
        let start = UtcTimestamp::from_unix_nanos(0).unwrap();
        let authority = ContentHash::from_bytes([3; 32]);
        let mut live = Publisher::new_regional_working(
            &original.producer,
            template.original_config(),
            authority,
            start,
            &"e".repeat(64),
            8,
        )
        .unwrap();
        let mut recorded = Publisher::new_bounded_regional(
            &original.producer,
            template.original_config(),
            authority,
            start,
            &"e".repeat(64),
            8,
        )
        .unwrap();
        assert_ne!(
            live.summary.configuration_sha256,
            recorded.summary.configuration_sha256
        );
        assert_eq!(live.original_config(), recorded.original_config());

        let first = clock(20_000_000, 20_000_000);
        for owner in [&mut live, &mut recorded] {
            assert_eq!(
                owner
                    .update(std::slice::from_ref(&original), &first)
                    .unwrap()
                    .len(),
                2
            );
        }
        let next = clock(40_000_000, 40_000_000);
        let reading = next.now().unwrap();
        let mut revision = original;
        revision.revision = revision.revision.next().unwrap();
        revision.created_utc = ProtocolTimestamp::from_utc(reading.utc.utc());
        revision.effective_utc = revision.created_utc;
        revision.payload["available_at_utc"] = serde_json::to_value(reading.utc.utc()).unwrap();
        revision.payload["motion_processing_completed"] = serde_json::to_value(reading).unwrap();
        let confirmed = live.update(std::slice::from_ref(&revision), &next).unwrap();
        assert_eq!(confirmed.len(), 2);
        assert_eq!(live.summary.cell_comparisons, 16);
        assert!(
            recorded
                .update(std::slice::from_ref(&revision), &next)
                .unwrap_err()
                .to_string()
                .contains("run comparison capacity")
        );

        let mut other = revision;
        other.product_id = OpaqueId::new("motion", "motion.other").unwrap();
        other.revision = Revision::new(1).unwrap();
        other.payload["observation_id"] = serde_json::json!("motion.other");
        other.payload["station_id"] = serde_json::json!("XX.OTHER..HH");
        assert!(
            live.update(&[other], &next)
                .unwrap_err()
                .to_string()
                .contains("projection comparison capacity")
        );
        assert_eq!(live.summary.cell_comparisons, 16);
        let terminal = live
            .withdraw_published(&confirmed, reading, "authored projection pressure")
            .unwrap();
        assert_eq!(terminal.len(), confirmed.len());
        for (active, expired) in confirmed.iter().zip(terminal) {
            assert_eq!(expired.product_id, active.product_id);
            assert_eq!(expired.revision, active.revision.next().unwrap());
            assert_eq!(expired.payload, active.payload);
            assert_eq!(expired.lifecycle, Lifecycle::Expired);
        }
    }

    #[test]
    fn regional_motion_checks_each_station_producer_before_admission_or_withdrawal() {
        let (template, first) = fixture(60_000_000_000);
        let second_hash = Sha256Hex::parse(&"b".repeat(64)).unwrap();
        let identities = MotionConfigurations::ByStation(BTreeMap::from([
            ("XF.FIXTURE".to_owned(), first.producer.configuration_sha256),
            ("XF.OTHER".to_owned(), second_hash),
        ]));
        let mut publisher = Publisher::new_regional_working(
            &first.producer,
            template.original_config(),
            ContentHash::from_bytes([3; 32]),
            UtcTimestamp::from_unix_nanos(0).unwrap(),
            identities,
            64,
        )
        .unwrap();
        let now = clock(20_000_000, 20_000_000);
        let mut second = first.clone();
        second.product_id = OpaqueId::new("motion", "motion.other").unwrap();
        second.payload["observation_id"] = serde_json::json!(second.product_id);
        second.payload["station_id"] = serde_json::json!("XF.OTHER.00");
        let error = publisher
            .update(&[first.clone(), second.clone()], &now)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("station motion producer mismatch")
        );
        assert!(publisher.inputs.is_empty());
        second.producer.configuration_sha256 = second_hash;
        assert_eq!(
            publisher
                .update(&[first.clone(), second.clone()], &now)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(publisher.inputs.len(), 2);
        let mut terminal = super::super::motion::withdrawals(
            &[second],
            now.now().unwrap(),
            "authored station loss",
        )
        .unwrap()
        .pop()
        .unwrap();
        let correct = terminal.clone();
        terminal.producer.configuration_sha256 = first.producer.configuration_sha256;
        assert!(publisher.update(&[terminal], &now).is_err());
        assert_eq!(publisher.inputs.len(), 2);
        publisher.update(&[correct], &now).unwrap();
        assert_eq!(publisher.inputs.len(), 1);
        assert!(publisher.inputs.contains_key(first.product_id.as_str()));
    }

    #[test]
    fn pressure_at_the_lease_boundary_counts_only_the_returned_terminal_grids() {
        let (template, parent) = fixture(60_000_000_000);
        let mut publisher = Publisher::new_bounded_regional(
            &parent.producer,
            template.original_config(),
            ContentHash::from_bytes([3; 32]),
            UtcTimestamp::from_unix_nanos(0).unwrap(),
            &"e".repeat(64),
            8,
        )
        .unwrap();
        let confirmed = publisher
            .update(
                std::slice::from_ref(&parent),
                &clock(20_000_000, 20_000_000),
            )
            .unwrap();
        assert_eq!(confirmed.len(), 2);

        let now = clock(30_020_000_000, 30_020_000_000);
        let reading = now.now().unwrap();
        let mut later = parent;
        later.revision = later.revision.next().unwrap();
        later.created_utc = ProtocolTimestamp::from_utc(reading.utc.utc());
        later.expiry_utc = Some(ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(60_020_000_000).unwrap(),
        ));
        later.payload["available_at_utc"] = serde_json::to_value(reading.utc.utc()).unwrap();
        later.payload["motion_processing_completed"] = serde_json::to_value(reading).unwrap();
        assert!(matches!(
            publisher.update(&[later], &now),
            Err(crate::BackendError::DevelopmentDirectMotionCapacity { .. })
        ));
        assert_eq!(publisher.summary.expiry_products, 0);
        assert_eq!(publisher.summary.cell_comparisons, 8);
        let terminal = publisher
            .withdraw_published(&confirmed, reading, "authored cap")
            .unwrap();
        assert_eq!(terminal.len(), 2);
        assert_eq!(publisher.summary.expiry_products, 2);
        for (prior, withdrawn) in confirmed.iter().zip(&terminal) {
            assert_eq!(withdrawn.product_id, prior.product_id);
            assert_eq!(withdrawn.revision, prior.revision.next().unwrap());
            assert_eq!(withdrawn.lifecycle, Lifecycle::Expired);
            assert_eq!(withdrawn.payload, prior.payload);
        }
    }

    #[test]
    fn live_nowcast_age_cut_has_no_idle_churn_and_preserves_missing_values() {
        let (mut p, parent) = fixture(1_000_000_000);
        let initial = p.update(&[parent], &clock(20_000_000, 20_000_000)).unwrap();
        assert_eq!(initial.len(), 2);
        assert!(
            p.update(&[], &clock(500_000_000, 500_000_000))
                .unwrap()
                .is_empty()
        );
        let stale = p.update(&[], &clock(1_000_000_000, 1_000_000_000)).unwrap();
        assert_eq!(stale.len(), 2);
        for (a, b) in initial.iter().zip(&stale) {
            assert_eq!(a.product_id, b.product_id);
            assert_eq!(b.revision.get(), 2);
            let frame: DirectMotionNowcast = serde_json::from_value(b.payload.clone()).unwrap();
            frame.validate().unwrap();
            assert!(frame.cells.iter().all(|c| c.value_si.is_none()));
        }
        assert!(
            p.update(&[], &clock(2_000_000_000, 2_000_000_000))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn live_nowcast_partial_expiry_retains_other_input_and_original_withdrawal() {
        let (mut p, parent) = fixture(60_000_000_000);
        p.update(
            std::slice::from_ref(&parent),
            &clock(20_000_000, 20_000_000),
        )
        .unwrap();
        let mut second = parent;
        second.product_id = OpaqueId::new("product_id", "motion.second").unwrap();
        second.payload["observation_id"] = serde_json::json!("motion.second");
        second.payload["station_id"] = serde_json::json!("XF.SECOND.00");
        second.payload["available_at_utc"] = serde_json::json!(10_000_000_000_i64);
        second.payload["motion_processing_completed"] =
            serde_json::to_value(clock(10_000_000_000, 10_000_000_000).now().unwrap()).unwrap();
        second.created_utc =
            ProtocolTimestamp::from_utc(UtcTimestamp::from_unix_nanos(10_000_000_000).unwrap());
        second.expiry_utc = Some(ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(40_000_000_000).unwrap(),
        ));
        let previous = p
            .update(&[second], &clock(20_000_000_000, 10_000_000_000))
            .unwrap();
        // A backward presentation clock cannot extend the same-process lease.
        let cut = p
            .update(&[], &clock(10_000_000_000, 30_020_000_000))
            .unwrap();
        assert_eq!(cut.len(), 4);
        for (old, expired) in previous.iter().zip(&cut[..2]) {
            assert_eq!(expired.lifecycle, Lifecycle::Expired);
            assert_eq!(old.payload, expired.payload);
            assert_eq!(expired.revision.get(), old.revision.get() + 1);
        }
        for current in &cut[2..] {
            assert_eq!(current.lifecycle, Lifecycle::Active);
            assert_eq!(current.revision.get(), 1);
            assert_ne!(current.product_id, previous[0].product_id);
            let frame: DirectMotionNowcast =
                serde_json::from_value(current.payload.clone()).unwrap();
            frame.validate().unwrap();
            assert_eq!(frame.inputs.len(), 1);
            assert_eq!(frame.inputs[0].motion.observation_id, "motion.second");
        }
        p.retire_withdrawn().unwrap();
        assert!(
            p.update(&[], &clock(10_000_000_000, 30_020_000_001))
                .unwrap()
                .is_empty()
        );
    }

    struct ScriptedClock(Mutex<std::collections::VecDeque<ClockReading>>);
    impl Clock for ScriptedClock {
        fn now(&self) -> Result<ClockReading, ClockError> {
            self.0
                .lock()
                .unwrap()
                .pop_front()
                .ok_or(ClockError::Overflow)
        }
    }

    #[test]
    fn regional_lease_recovery_expires_only_admitted_grids_and_retains_fresh_inputs() {
        for missed_during_computation in [false, true] {
            let (template, parent) = fixture(60_000_000_000);
            let mut publisher = Publisher::new_regional_working(
                &parent.producer,
                template.original_config(),
                ContentHash::from_bytes([3; 32]),
                UtcTimestamp::from_unix_nanos(0).unwrap(),
                &"e".repeat(64),
                16,
            )
            .unwrap();
            let confirmed = publisher
                .update(
                    std::slice::from_ref(&parent),
                    &clock(20_000_000, 20_000_000),
                )
                .unwrap();
            let fresh_at = clock(10_000_000_000, 10_000_000_000).now().unwrap();
            let mut fresh = parent;
            fresh.product_id = OpaqueId::new("product_id", "motion.second").unwrap();
            fresh.payload["observation_id"] = serde_json::json!("motion.second");
            fresh.payload["station_id"] = serde_json::json!("XF.SECOND.00");
            fresh.payload["available_at_utc"] = serde_json::to_value(fresh_at.utc.utc()).unwrap();
            fresh.payload["motion_processing_completed"] = serde_json::to_value(fresh_at).unwrap();
            fresh.created_utc = ProtocolTimestamp::from_utc(fresh_at.utc.utc());
            fresh.effective_utc = fresh.created_utc;
            fresh.expiry_utc = Some(ProtocolTimestamp::from_utc(
                UtcTimestamp::from_unix_nanos(40_000_000_000).unwrap(),
            ));
            let before = clock(30_019_999_999, 30_019_999_999).now().unwrap();
            let expiry = clock(30_020_000_000, 30_020_000_000).now().unwrap();
            if missed_during_computation {
                let stepped = ScriptedClock(Mutex::new([before, before, expiry].into()));
                assert_eq!(
                    publisher.update_measured(&[fresh], &stepped),
                    Err(crate::BackendError::DevelopmentDirectMotionLeaseExpired {
                        checked: before,
                        completed: expiry,
                        expiry: expiry.monotonic,
                    })
                );
            } else {
                let stepped = ScriptedClock(Mutex::new([before; 3].into()));
                let tentative = publisher.update(&[fresh], &stepped).unwrap();
                assert_eq!(tentative.len(), 2);
                assert!(tentative.iter().all(|product| product.revision.get() == 2));
            }

            let (withdrawn, retry) = publisher
                .recover_regional_publication_lease(&confirmed, expiry, "authored lease race")
                .unwrap();
            assert!(retry);
            assert_eq!(withdrawn.len(), 2);
            for product in &withdrawn {
                let prior = confirmed
                    .iter()
                    .find(|prior| product.product_id == prior.product_id)
                    .unwrap();
                assert_eq!(product.lifecycle, Lifecycle::Expired);
                assert_eq!(product.revision, prior.revision.next().unwrap());
                assert_eq!(product.payload, prior.payload);
            }
            let resumed = publisher
                .update(&[], &clock(30_020_000_000, 30_020_000_000))
                .unwrap();
            assert_eq!(resumed.len(), 2);
            for product in resumed {
                assert!(
                    confirmed
                        .iter()
                        .all(|prior| prior.product_id != product.product_id)
                );
                assert_eq!(product.lifecycle, Lifecycle::Active);
                assert_eq!(product.revision.get(), 1);
                let grid: DirectMotionNowcast = serde_json::from_value(product.payload).unwrap();
                assert_eq!(grid.inputs.len(), 1);
                assert_eq!(grid.inputs[0].motion.observation_id, "motion.second");
                assert_eq!(
                    grid.live_timing.unwrap().expiry_monotonic,
                    MonotonicTimestamp::from_nanos(40_000_000_000)
                );
            }
        }
    }

    #[test]
    fn live_nowcast_brackets_computation_and_refuses_clock_and_capacity_faults() {
        let readings = |values: [(i64, u64); 3]| {
            ScriptedClock(Mutex::new(
                values
                    .into_iter()
                    .map(|(utc, mono)| clock(utc, mono).now().unwrap())
                    .collect(),
            ))
        };
        let (mut p, parent) = fixture(60_000_000_000);
        let cut = p
            .update(
                std::slice::from_ref(&parent),
                &readings([
                    (20_000_000, 20_000_000),
                    (30_000_000, 30_000_000),
                    (40_000_000, 40_000_000),
                ]),
            )
            .unwrap();
        let frame: DirectMotionNowcast = serde_json::from_value(cut[0].payload.clone()).unwrap();
        frame.validate().unwrap();
        let timing = frame.live_timing.unwrap();
        assert_eq!(timing.evaluation_monotonic.nanos(), 30_000_000);
        assert_eq!(timing.completed_monotonic.nanos(), 40_000_000);
        for completion in [19_000_000, 530_000_001, 30_020_000_000] {
            let (mut refused, _) = fixture(60_000_000_000);
            assert!(
                refused
                    .update(
                        std::slice::from_ref(&parent),
                        &readings([
                            (20_000_000, 20_000_000),
                            (30_000_000, 30_000_000),
                            (40_000_000, completion)
                        ])
                    )
                    .is_err()
            );
            assert!(refused.active.is_none());
            assert_eq!(refused.summary.window_products, 0);
        }
        let (mut refused, _) = fixture(60_000_000_000);
        refused.summary.cell_comparisons = MAX_COMPARISONS;
        assert!(
            refused
                .update(&[parent], &clock(20_000_000, 20_000_000))
                .is_err()
        );
        assert!(refused.active.is_none());
        assert!(p.update(&[], &clock(40_000_000, 39_000_000)).is_err());
        p.invalidate();
        let withdrawn = p.update(&[], &clock(40_000_000, 40_000_000)).unwrap();
        assert_eq!(withdrawn.len(), 2);
        assert_eq!(withdrawn[0].payload, cut[0].payload);
    }

    #[test]
    fn regional_projection_prunes_aged_out_inputs_before_they_poison_grid_lease() {
        let (template, old_station) = fixture(25_000_000_000);
        let mut publisher = Publisher::new_regional_working(
            &old_station.producer,
            template.original_config(),
            ContentHash::from_bytes([7; 32]),
            UtcTimestamp::from_unix_nanos(0).unwrap(),
            &"e".repeat(64),
            16,
        )
        .unwrap();
        let first = publisher
            .update(
                std::slice::from_ref(&old_station),
                &clock(20_000_000, 20_000_000),
            )
            .unwrap();
        assert_eq!(first.len(), 2);

        // At t = 25 s, old_station's samples (end = 20 ms -> last = 0) hit the
        // 25 s data-age ceiling while its 30 s monotonic lease still has 5 s
        // remaining. A second station arrives fresh at t = 25 s.
        let fresh_at = clock(25_000_000_000, 25_000_000_000).now().unwrap();
        let mut fresh_station = old_station;
        fresh_station.product_id = OpaqueId::new("product_id", "motion.second").unwrap();
        fresh_station.payload["observation_id"] = serde_json::json!("motion.second");
        fresh_station.payload["station_id"] = serde_json::json!("XF.SECOND.00");
        fresh_station.payload["available_at_utc"] =
            serde_json::to_value(fresh_at.utc.utc()).unwrap();
        fresh_station.payload["motion_processing_completed"] =
            serde_json::to_value(fresh_at).unwrap();
        fresh_station.created_utc = ProtocolTimestamp::from_utc(fresh_at.utc.utc());
        fresh_station.effective_utc = fresh_station.created_utc;
        fresh_station.expiry_utc = Some(ProtocolTimestamp::from_utc(
            UtcTimestamp::from_unix_nanos(55_000_000_000).unwrap(),
        ));
        for measure in ["pga", "pgv"] {
            fresh_station.payload[measure]["valid_grid_start_utc"] =
                serde_json::to_value(UtcTimestamp::from_unix_nanos(24_980_000_000).unwrap())
                    .unwrap();
            fresh_station.payload[measure]["valid_grid_end_exclusive_utc"] =
                serde_json::to_value(fresh_at.utc.utc()).unwrap();
        }

        // At t = 29.999 s, old_station would have only 21 ms left on its 30 s
        // lease if retained, poisoning the entire grid. Instead it is pruned at
        // 25 s and the grid keeps fresh_station's full remaining 25 s lease.
        let cut = publisher
            .update(&[fresh_station], &clock(29_999_000_000, 29_999_000_000))
            .unwrap();
        assert_eq!(cut.len(), 2);
        let frame: DirectMotionNowcast = serde_json::from_value(cut[0].payload.clone()).unwrap();
        frame.validate().unwrap();
        assert_eq!(frame.inputs.len(), 1);
        assert_eq!(frame.inputs[0].motion.observation_id, "motion.second");
        assert_eq!(
            frame.live_timing.unwrap().expiry_monotonic,
            MonotonicTimestamp::from_nanos(55_000_000_000)
        );
    }

    #[test]
    #[ignore = "retained native development motion; set EEW_LIVE_NOWCAST_ORIGINAL_HISTORY"]
    fn live_nowcast_consumes_retained_original_native_motion_revisions()
    -> Result<(), Box<dyn std::error::Error>> {
        let history_bytes = std::fs::read(std::env::var("EEW_LIVE_NOWCAST_ORIGINAL_HISTORY")?)?;
        let history: serde_json::Value = serde_json::from_slice(&history_bytes)?;
        let parents: Vec<ProductEnvelope> =
            serde_json::from_value(history["motion_products"].clone())?;
        let first = parents.first().ok_or("no native motion")?;
        let start: UtcTimestamp =
            serde_json::from_value(first.payload["session_start_utc"].clone())?;
        let config = std::fs::read(std::env::var("EEW_LIVE_DIRECT_NOWCAST_CONFIG")?)?;
        let run = || -> Result<(Vec<ProductEnvelope>, Summary), Box<dyn std::error::Error>> {
            let mut publisher = Publisher::new(
                &first.producer,
                &config,
                ContentHash::from_bytes(Sha256::digest(&history_bytes).into()),
                start,
                &first.producer.configuration_sha256.to_hex(),
            )?;
            let mut output = Vec::new();
            for parent in &parents {
                let completed: ClockReading =
                    serde_json::from_value(parent.payload["motion_processing_completed"].clone())?;
                let delta = u64::try_from(
                    parent.created_utc.unix_nanos() - completed.utc.utc().unix_nanos(),
                )?;
                let current = clock(
                    parent.created_utc.unix_nanos(),
                    completed
                        .monotonic
                        .nanos()
                        .checked_add(delta)
                        .ok_or("clock overflow")?,
                );
                output.extend(publisher.update(std::slice::from_ref(parent), &current)?);
            }
            Ok((output, publisher.summary))
        };
        let (products, summary) = run()?;
        assert_eq!((products.clone(), summary.clone()), run()?);
        let mut latest = BTreeMap::new();
        for product in &products {
            let frame: DirectMotionNowcast = serde_json::from_value(product.payload.clone())?;
            frame.validate()?;
            latest.insert(product.product_id.clone(), product);
        }
        assert!(!latest.is_empty());
        assert!(latest.values().all(|p| p.lifecycle == Lifecycle::Expired));
        if let Ok(path) = std::env::var("EEW_LIVE_NOWCAST_NATIVE_RESULT") {
            std::fs::write(
                path,
                serde_json::to_vec_pretty(&serde_json::json!({
                    "evidence": "component consumption of original retained native motion revisions one at a time; original authored processing clocks, not batched live availability or qualified latency",
                    "motion_products": parents, "nowcast_products": products, "nowcast_summary": summary,
                "records_selected": history["records_selected"],
                    "repeat_exact": true, "warning_capability": false
                }))?,
            )?;
        }
        Ok(())
    }
}
