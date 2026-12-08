use super::{
    Arc, BackendError, Operation, ProducerIdentity, ProductEnvelope, ProtocolTimestamp, Revision,
    invalid,
};
use crate::{
    LinkState,
    live_station::{
        count_window,
        monitor::{MAX_STATIONS, Monitor, PRODUCT_ID, SCHEMA, Station, Subscription},
        vertical_motion,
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
    ntp_clock: Option<eew_core::NtpClockSnapshot>,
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

    pub(super) fn read(
        &self,
        primary: (&Arc<View>, bool),
        ntp_clock: Option<eew_core::NtpClockSnapshot>,
    ) -> Result<Option<Cut>, BackendError> {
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
            let mut changed = ntp_clock != accepted.ntp_clock;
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
        Ok(Some(Cut {
            inputs,
            revision,
            ntp_clock,
        }))
    }

    pub(super) fn has_count_lanes(&self) -> bool {
        self.subscriptions
            .iter()
            .any(|subscription| subscription.receiver.borrow().count_lane.is_some())
    }

    fn envelopes(
        &self,
        cut: &Cut,
        producer: &ProducerIdentity,
        observed: ClockReading,
        revision: Revision,
    ) -> Result<Vec<(Operation, ProductEnvelope)>, BackendError> {
        let mut stations = Vec::with_capacity(self.subscriptions.len());
        let mut lanes = Vec::new();
        let mut prefixes = Vec::new();
        let mut vertical_lanes = Vec::new();
        let mut any_vertical = false;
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
            if let Some(mut lane) = view.count_lane.clone() {
                let in_current_scope = |window: &count_window::CompletedWindow| {
                    let window = &window.observation;
                    active_transport_session.as_deref() == Some(window.transport_session.as_str())
                        && window.detector_input_completed_monotonic <= observed.monotonic
                        && health.channels.iter().any(|channel| {
                            channel.canonical_source == lane.canonical_source
                                && window.matches_channel(channel)
                        })
                };
                lane.last_completed = lane
                    .last_completed
                    .filter(|batch| in_current_scope(&batch.latest));
                if let Some(batch) = &mut lane.last_completed {
                    let before = batch.earlier_refusals.len();
                    batch.earlier_refusals.retain(in_current_scope);
                    batch.earlier_refusals_truncated |= batch.earlier_refusals.len() != before;
                }
                if let Some(prefix) = lane.latest_closed_prefix
                    && prefix.canonical_source == lane.canonical_source
                    && active_transport_session.as_deref()
                        == Some(prefix.transport_session.as_str())
                    && health
                        .channels
                        .iter()
                        .any(|channel| prefix.matches_channel(channel))
                {
                    prefixes.push(prefix);
                }
                lanes.push(count_window::Lane {
                    canonical_source: lane.canonical_source,
                    last_completed: lane.last_completed,
                });
            }
            if let Some(lane) = &view.vertical_motion {
                any_vertical = true;
                // Withhold a disconnected station's windows instead of showing stale motion.
                if active_transport_session.is_some() {
                    vertical_lanes.push(lane.clone());
                }
            }
            let display_ratio = if active_transport_session.is_some() {
                view.display_ratio.clone()
            } else {
                None
            };
            stations.push(Station {
                network: subscription.station.network().to_owned(),
                station: subscription.station.station().to_owned(),
                health,
                active_transport_session,
                display_ratio,
            });
        }
        let monitor = Monitor {
            schema_version: SCHEMA.to_owned(),
            stations,
            ntp_clock: cut.ntp_clock.clone(),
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
        let mut products = vec![(Operation::Upsert, product)];
        let waveform_support = cut
            .inputs
            .iter()
            .flat_map(|(view, _)| &view.waveform_support)
            .cloned()
            .collect();
        products.extend(super::waveform_support_product(
            producer,
            observed,
            revision,
            waveform_support,
        )?);
        if !lanes.is_empty() {
            lanes.sort_unstable_by(|a, b| a.canonical_source.cmp(&b.canonical_source));
            let details = count_window::Details {
                schema_version: count_window::DETAILS_SCHEMA.to_owned(),
                lanes,
            };
            if !details.valid() {
                return Err(invalid("invalid count-detector window observation"));
            }
            let windows = details.observations();
            let count_product = crate::scenario::envelope(
                producer,
                ProtocolTimestamp::from_utc(observed.utc.utc()),
                count_window::PRODUCT_ID,
                ProductKind::StationState,
                count_window::SCHEMA,
                revision,
                Lifecycle::Active,
                windows.capture_parents(),
                serde_json::to_value(windows).map_err(|error| invalid(&error.to_string()))?,
            )?;
            products.push((Operation::Upsert, count_product));
            let details_product = crate::scenario::envelope(
                producer,
                ProtocolTimestamp::from_utc(observed.utc.utc()),
                count_window::DETAILS_PRODUCT_ID,
                ProductKind::StationState,
                count_window::DETAILS_SCHEMA,
                revision,
                Lifecycle::Active,
                details.capture_parents(),
                serde_json::to_value(details).map_err(|error| invalid(&error.to_string()))?,
            )?;
            products.push((Operation::Upsert, details_product));
            prefixes.sort_unstable_by(|a, b| a.canonical_source.cmp(&b.canonical_source));
            let intake = count_window::Intake {
                schema_version: count_window::INTAKE_SCHEMA.to_owned(),
                prefixes,
            };
            if !intake.valid() {
                return Err(invalid("invalid closed-prefix intake observation"));
            }
            let intake_product = crate::scenario::envelope(
                producer,
                ProtocolTimestamp::from_utc(observed.utc.utc()),
                count_window::INTAKE_PRODUCT_ID,
                ProductKind::StationState,
                count_window::INTAKE_SCHEMA,
                revision,
                Lifecycle::Active,
                intake.capture_parents(),
                serde_json::to_value(intake).map_err(|error| invalid(&error.to_string()))?,
            )?;
            products.push((Operation::Upsert, intake_product));
        }
        if any_vertical {
            vertical_lanes.sort_unstable_by(|a: &vertical_motion::Lane, b| {
                a.canonical_source.cmp(&b.canonical_source)
            });
            let details = vertical_motion::Details {
                schema_version: vertical_motion::SCHEMA.to_owned(),
                lanes: vertical_lanes,
            };
            if !details.valid() {
                return Err(invalid("invalid vertical-only motion observation"));
            }
            let product = crate::scenario::envelope(
                producer,
                ProtocolTimestamp::from_utc(observed.utc.utc()),
                vertical_motion::PRODUCT_ID,
                ProductKind::StationState,
                vertical_motion::SCHEMA,
                revision,
                Lifecycle::Active,
                Vec::new(),
                serde_json::to_value(details).map_err(|error| invalid(&error.to_string()))?,
            )?;
            products.push((Operation::Upsert, product));
        }
        Ok(products)
    }

    pub(super) fn publish(
        &self,
        cut: &Cut,
        producer: &ProducerIdentity,
        observed: ClockReading,
    ) -> Result<Vec<(Operation, ProductEnvelope)>, BackendError> {
        self.envelopes(cut, producer, observed, cut.revision)
    }

    pub(super) fn commit(&mut self, cut: Cut) {
        self.accepted = Some(cut);
    }

    pub(super) fn rebuild(
        &self,
        producer: &ProducerIdentity,
        observed: ClockReading,
    ) -> Result<Vec<(Operation, ProductEnvelope)>, BackendError> {
        let cut = self
            .accepted
            .as_ref()
            .ok_or_else(|| invalid("regional monitor cut unavailable"))?;
        self.envelopes(cut, producer, observed, Revision::FIRST)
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
