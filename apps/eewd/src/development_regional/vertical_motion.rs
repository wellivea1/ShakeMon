//! Opt-in vertical-only PGA/PGV for declared vertical-only stations
//! (ADR-0114 stage 1b). Each station names its own response profile. The lane
//! never feeds intensity, site decisions, sources or warnings.

use std::{collections::BTreeMap, sync::Arc};

use anyhow::{Context, Result, ensure};
use eew_backend::live_station::{development_input_config, vertical_motion};
use eew_core::{
    Clock, ComponentAssembler, DeclaredVerticalChannel, NormalizedWaveformRecord,
    ResponseCorrectionProfile, VerticalMotionLane, VerticalMotionWindow, VerticalRelease,
};
use eew_ingest::{SeedLinkStationKey, WaveformSourceIdentity};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(super) const MAX_STATIONS: usize = 64;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    stations: Vec<StationSelection>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StationSelection {
    source: String,
    response: Response,
    release: VerticalRelease,
    maximum_wait_nanos: u64,
}

/// The two physical corrections the vertical observer supports.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Response {
    CompensatedAnchorV5,
    NyquistRegularizedV6,
}

impl Response {
    const fn profile(self) -> ResponseCorrectionProfile {
        match self {
            Self::CompensatedAnchorV5 => ResponseCorrectionProfile::CompensatedAnchorV5,
            Self::NyquistRegularizedV6 => ResponseCorrectionProfile::NyquistRegularizedV6,
        }
    }
}

#[derive(Clone)]
pub(super) struct ResolvedSource {
    pub source: String,
    response: Response,
    release: VerticalRelease,
    maximum_wait_nanos: u64,
}

impl Selection {
    pub fn resolve(&self) -> Result<BTreeMap<SeedLinkStationKey, ResolvedSource>> {
        ensure!(
            (1..=MAX_STATIONS).contains(&self.stations.len()),
            "regional vertical motion requires a bounded nonempty station list"
        );
        let mut stations = BTreeMap::new();
        for selected in &self.stations {
            ensure!(
                (1..=ComponentAssembler::MAX_SINGLE_CHANNEL_COVERAGE_WAIT_NANOS)
                    .contains(&selected.maximum_wait_nanos),
                "regional vertical motion wait must be positive and within the single-channel bound"
            );
            DeclaredVerticalChannel::new(selected.source.clone())
                .context("regional vertical motion source is not an FDSN source identifier")?;
            let identity = WaveformSourceIdentity::from_fdsn_source_id(&selected.source)?;
            let key = SeedLinkStationKey::new(identity.network(), identity.station())?;
            ensure!(
                stations
                    .insert(
                        key,
                        ResolvedSource {
                            source: selected.source.clone(),
                            response: selected.response,
                            release: selected.release,
                            maximum_wait_nanos: selected.maximum_wait_nanos,
                        },
                    )
                    .is_none(),
                "duplicate regional vertical motion station"
            );
        }
        Ok(stations)
    }
}

/// The declared channel must be part of the station's selected subscription.
pub(super) fn check_subscription(source: &str, selectors: &[String]) -> Result<()> {
    let (_, wire) = source
        .split_once('_')
        .and_then(|(_, remainder)| remainder.split_once('_'))
        .context("regional vertical motion source is malformed")?;
    ensure!(
        selectors.iter().any(|selector| selector
            .split_once('.')
            .map_or(selector.as_str(), |(bare, _)| bare)
            == wire),
        "regional vertical motion source is absent from the selected subscription: {source}"
    );
    Ok(())
}

pub(super) struct Lane {
    resolved: ResolvedSource,
    inner: VerticalMotionLane,
    rebuilds: u64,
    failure: Option<String>,
    failure_reported: bool,
}

impl Lane {
    pub fn new(resolved: ResolvedSource) -> Result<Self> {
        let inner = Self::build(&resolved)?;
        Ok(Self {
            resolved,
            inner,
            rebuilds: 0,
            failure: None,
            failure_reported: false,
        })
    }

    fn build(resolved: &ResolvedSource) -> Result<VerticalMotionLane> {
        let config = development_input_config()?
            .with_response_correction_profile(resolved.response.profile());
        Ok(VerticalMotionLane::new(
            config,
            DeclaredVerticalChannel::new(resolved.source.clone())?,
            resolved.release,
            resolved.maximum_wait_nanos,
        )?)
    }

    pub fn source(&self) -> &str {
        &self.resolved.source
    }

    /// A failed lane stays failed and visible until the station resets.
    fn run(
        &mut self,
        step: impl FnOnce(
            &mut VerticalMotionLane,
        ) -> Result<Vec<VerticalMotionWindow>, eew_core::VerticalLaneError>,
    ) -> Vec<VerticalMotionWindow> {
        if self.failure.is_some() {
            return Vec::new();
        }
        match step(&mut self.inner) {
            Ok(windows) => windows,
            Err(error) => {
                self.failure = Some(error.to_string());
                Vec::new()
            }
        }
    }

    pub fn ingest(
        &mut self,
        record: &Arc<NormalizedWaveformRecord>,
        clock: &dyn Clock,
    ) -> Vec<VerticalMotionWindow> {
        self.run(|lane| lane.ingest(record, clock))
    }

    pub fn advance(&mut self, clock: &dyn Clock, finish: bool) -> Vec<VerticalMotionWindow> {
        self.run(|lane| {
            if finish {
                lane.finish(clock)
            } else {
                lane.advance(clock)
            }
        })
    }

    /// Discards pending state with the station's own reset.
    pub fn reset(&mut self) -> Result<Value> {
        self.inner = Self::build(&self.resolved)?;
        self.rebuilds = self.rebuilds.saturating_add(1);
        self.failure = None;
        self.failure_reported = false;
        Ok(json!({"canonical_source":self.resolved.source,"rebuilds":self.rebuilds}))
    }

    /// True once, the first time a lane failure is observed.
    pub fn take_new_failure(&mut self) -> bool {
        let new = self.failure.is_some() && !self.failure_reported;
        self.failure_reported |= new;
        new
    }

    pub fn snapshot(&self) -> Result<vertical_motion::Lane> {
        Ok(vertical_motion::Lane::from_lane(&self.inner)?)
    }

    pub fn journal(windows: &[VerticalMotionWindow]) -> Result<Value> {
        Ok(serde_json::to_value(windows)?)
    }

    pub fn summary(&self) -> Value {
        json!({
            "canonical_source": self.resolved.source,
            "component_basis": vertical_motion::COMPONENT_BASIS,
            "response": self.resolved.response,
            "release": self.resolved.release,
            "maximum_wait_nanos": self.resolved.maximum_wait_nanos,
            "counters": self.inner.counters(),
            "rebuilds": self.rebuilds,
            "failure": self.failure,
            "warning_capability": false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_STATIONS, Selection, check_subscription};
    use serde_json::json;

    fn station(source: &str, wait: u64) -> serde_json::Value {
        json!({"source":source,"response":"nyquist_regularized_v6",
            "release":"complete_channel_or_deadline","maximum_wait_nanos":wait})
    }

    #[test]
    fn selections_are_bounded_unique_and_name_a_supported_response() -> anyhow::Result<()> {
        let wait = 1_000_000_000;
        let resolve = |stations: Vec<serde_json::Value>| -> anyhow::Result<_> {
            let selection: Selection = serde_json::from_value(json!({"stations":stations}))?;
            selection.resolve()
        };
        let resolved = resolve(vec![
            station("FDSN:CI_PASC_00_H_H_Z", wait),
            station("FDSN:CI_USC_00_H_N_Z", wait),
        ])?;
        assert_eq!(resolved.len(), 2);

        assert!(resolve(Vec::new()).is_err());
        assert!(resolve(vec![station("FDSN:CI_PASC_00_H_H_Z", wait); 2]).is_err());
        assert!(resolve(vec![station("FDSN:CI_PASC_00_H_H_Z", 0)]).is_err());
        assert!(resolve(vec![station("FDSN:CI_PASC_00_H_H_Z", u64::MAX)]).is_err());
        assert!(resolve(vec![station("not-a-source", wait)]).is_err());
        let many = (0..=MAX_STATIONS)
            .map(|i| station(&format!("FDSN:XX_S{i:03}_00_H_H_Z"), wait))
            .collect();
        assert!(resolve(many).is_err());
        let legacy = json!({"stations":[{"source":"FDSN:CI_PASC_00_H_H_Z","response":"legacy_v3",
            "release":"complete_channel_or_deadline","maximum_wait_nanos":wait}]});
        assert!(serde_json::from_value::<Selection>(legacy).is_err());
        Ok(())
    }

    #[test]
    fn the_declared_channel_must_be_subscribed() -> anyhow::Result<()> {
        check_subscription("FDSN:CI_PASC_00_H_H_Z", &["00_H_H_Z.2D".to_owned()])?;
        check_subscription(
            "FDSN:CI_PASC_00_H_H_Z",
            &["00_H_H_N.2D".to_owned(), "00_H_H_Z".to_owned()],
        )?;
        assert!(check_subscription("FDSN:CI_PASC_00_H_H_Z", &["00_H_H_N.2D".to_owned()]).is_err());
        assert!(check_subscription("FDSN:CI_PASC_00_H_H_Z", &["00_H_H_?.2D".to_owned()]).is_err());
        Ok(())
    }
}
