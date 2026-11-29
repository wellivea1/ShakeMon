use super::{
    Arc, BackendError, Operation, ProducerIdentity, ProductEnvelope, ProtocolTimestamp, Revision,
    invalid,
};
use crate::{
    LinkState,
    live_station::{
        monitor::{MAX_STATIONS, Monitor, PRODUCT_ID, SCHEMA, Station, Subscription},
        view::View,
    },
    waveform::LiveWaveformHistory,
};
use eew_core::ClockReading;
use eew_protocol::{Lifecycle, ProductKind};

pub(super) struct Source {
    subscriptions: Vec<Subscription>,
    primary: usize,
    accepted: Option<Cut>,
}

pub(super) struct Cut {
    inputs: Vec<(Arc<View>, bool)>,
    revision: Revision,
}

impl Source {
    pub(super) fn new(mut subscriptions: Vec<Subscription>) -> Result<Self, BackendError> {
        if !(1..=MAX_STATIONS).contains(&subscriptions.len()) {
            return Err(invalid("regional station monitor capacity"));
        }
        let anchor = subscriptions[0].station.clone();
        subscriptions.sort_unstable_by(|a, b| a.station.cmp(&b.station));
        if subscriptions
            .windows(2)
            .any(|pair| pair[0].station == pair[1].station)
        {
            return Err(invalid("duplicate regional monitor station"));
        }
        let primary = subscriptions
            .binary_search_by(|subscription| subscription.station.cmp(&anchor))
            .map_err(|_| invalid("regional station monitor lost its anchor"))?;
        Ok(Self {
            subscriptions,
            primary,
            accepted: None,
        })
    }

    pub(super) fn read(&self, primary: (&Arc<View>, bool)) -> Result<Option<Cut>, BackendError> {
        let inputs: Vec<_> = self
            .subscriptions
            .iter()
            .enumerate()
            .map(|(index, station)| {
                if index == self.primary {
                    (Arc::clone(primary.0), primary.1)
                } else {
                    let view = Arc::clone(&station.receiver.borrow());
                    (view, station.receiver.has_changed().is_err())
                }
            })
            .collect();
        let revision = if let Some(accepted) = &self.accepted {
            let mut changed = false;
            for ((current, closed), (previous, was_closed)) in inputs.iter().zip(&accepted.inputs) {
                super::validate_progress(current, previous)?;
                changed |= current.version != previous.version || closed != was_closed;
            }
            if !changed {
                return Ok(None);
            }
            accepted
                .revision
                .next()
                .ok_or(BackendError::StreamEpochExhausted)?
        } else {
            for (view, _) in &inputs {
                super::validate(view, 0)?;
            }
            Revision::FIRST
        };
        Ok(Some(Cut { inputs, revision }))
    }

    fn envelope(
        &self,
        cut: &Cut,
        producer: &ProducerIdentity,
        observed: ClockReading,
        revision: Revision,
    ) -> Result<(Operation, ProductEnvelope), BackendError> {
        let mut stations = Vec::with_capacity(self.subscriptions.len());
        for (subscription, (view, closed)) in self.subscriptions.iter().zip(&cut.inputs) {
            let mut health = view.health.clone();
            if observed.monotonic < health.observed.monotonic {
                return Err(invalid(
                    "regional monitor and backend clock epochs disagree",
                ));
            }
            if *closed
                || health.finished
                || health.failure_category.is_some()
                || health.processing.failure.is_some()
            {
                health.transport_link = LinkState::Lost;
            }
            let active_transport_session = if health.transport_link == LinkState::Connected {
                view.active_transport_session.as_deref().map(str::to_owned)
            } else {
                None
            };
            stations.push(Station {
                network: subscription.station.network().to_owned(),
                station: subscription.station.station().to_owned(),
                health,
                active_transport_session,
            });
        }
        let monitor = Monitor {
            schema_version: SCHEMA.to_owned(),
            stations,
        };
        monitor.validate()?;
        let product = crate::scenario::envelope(
            producer,
            ProtocolTimestamp::from_utc(observed.utc.utc()),
            PRODUCT_ID,
            ProductKind::StationState,
            SCHEMA,
            revision,
            Lifecycle::Active,
            Vec::new(),
            serde_json::to_value(monitor).map_err(|error| invalid(&error.to_string()))?,
        )?;
        Ok((Operation::Upsert, product))
    }

    pub(super) fn publish(
        &self,
        cut: &Cut,
        producer: &ProducerIdentity,
        observed: ClockReading,
    ) -> Result<(Operation, ProductEnvelope), BackendError> {
        self.envelope(cut, producer, observed, cut.revision)
    }

    pub(super) fn commit(&mut self, cut: Cut) {
        self.accepted = Some(cut);
    }

    pub(super) fn rebuild(
        &self,
        producer: &ProducerIdentity,
        observed: ClockReading,
    ) -> Result<(Operation, ProductEnvelope), BackendError> {
        let cut = self
            .accepted
            .as_ref()
            .ok_or_else(|| invalid("regional monitor cut unavailable"))?;
        self.envelope(cut, producer, observed, Revision::FIRST)
    }

    pub(super) fn rebuild_committed(&mut self) {
        if let Some(cut) = &mut self.accepted {
            cut.revision = Revision::FIRST;
        }
    }

    pub(super) fn waveform_history(
        &self,
        canonical_source: &str,
    ) -> Result<&LiveWaveformHistory, String> {
        self.accepted
            .iter()
            .flat_map(|cut| self.subscriptions.iter().zip(&cut.inputs))
            .find_map(|(subscription, (view, _))| {
                view.health
                    .configured_sources
                    .iter()
                    .any(|source| source == canonical_source)
                    .then_some(&subscription.waveforms)
            })
            .ok_or_else(|| "the live attachment does not carry the requested channel".to_owned())
    }
}
