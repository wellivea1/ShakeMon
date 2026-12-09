//! The backend service: one authority over products, time, and commands.
//!
//! Scientific state, ordering, clock ownership and command deduplication are
//! driven by calls and testable without a socket or timer. Optional private
//! site persistence follows validated product preparation at the same owner cut.
//!
//! The service owns replay time. A client may ask it to play, pause, step, or
//! seek; it may not tell the service what time it is. That asymmetry is the
//! reason a console cannot drift from the backend it is drawing.

use std::{path::Path, sync::Arc};

use eew_core::{Clock, SystemClock};
use eew_domain::MonotonicTimestamp;
use eew_protocol::{
    BackendMode, BackendPublication, Capabilities, Change, ClockRunState, ClockState, Command,
    CommandArtifact, CommandResult, CommandStatus, CommandType, DELTA_SCHEMA, Delta, ErrorCategory,
    Limits, Operation, PROTOCOL_VERSION, ProducerIdentity, ProductStore, ProtocolTimestamp, Rate,
    Recoverability, Revision, RevisionJournal, SNAPSHOT_SCHEMA, Sequence, Sha256Hex, Snapshot,
    TypedError,
};

use crate::{
    BackendError,
    archive::ArchiveRead,
    historical::VerifiedSession,
    identity,
    scenario::{BundledScenario, DemoExtent},
};

mod lifecycle_view;
mod live_station;
mod prepared;
mod reconstruction;
pub(crate) use prepared::PreparedReplay;
mod replay;
mod replay_work;
pub(crate) use replay_work::ReplayWork;
#[cfg(test)]
mod replay_tests;
mod reset;
#[cfg(test)]
mod retention_tests;
mod site_commands;
pub(crate) use site_commands::{PendingSiteChange, WrittenSiteChange};
#[cfg(test)]
mod site_transition_tests;
#[cfg(test)]
mod transition_tests;

/// The qualification every snapshot carries.
///
/// Repeated on the wire rather than left to the client to remember. A console
/// that had to know this on its own could stop saying it after a refactor and
/// nothing would catch that.
pub const QUALIFICATION: &str = "EXPERIMENTAL REPLAY / RESEARCH SOFTWARE \u{b7} \
     NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE \u{b7} DO NOT USE FOR PROTECTIVE ACTION";

/// How far the client may animate past the last clock it was told.
///
/// A quarter second: long enough that ordinary scheduling jitter does not
/// freeze the view, short enough that a backend which has actually stopped is
/// visible within a frame or two rather than after a second of smooth motion
/// that was invented locally.
pub const CLOCK_UNCERTAINTY_NS: u64 = 250_000_000;

/// A verified session and everything read from it.
///
/// Held together because they are only meaningful together: the descriptor
/// says what the material should be and the read says what it turned out to
/// contain, and a console needs both to explain a channel that produced less
/// than its session promised.
#[derive(Debug)]
pub struct OpenSession {
    pub verified: VerifiedSession,
    pub archive: ArchiveRead,
}

/// What one command did.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandOutcome {
    pub result: CommandResult,
    /// The delta the command produced, when it changed anything.
    pub delta: Option<Delta>,
    /// A new coherent stream after a discontinuous replay transition.
    pub snapshot: Option<Snapshot>,
}

/// Encoded-product/response accounting; allocator and process memory are separate.
#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct RetentionStats {
    pub journal_product_bytes: usize,
    pub receipt_metadata_bytes: usize,
    pub reply_data_bytes: usize,
    pub viewport_reply_bytes: usize,
    pub viewport_reply_count: usize,
    pub current_viewport_product_bytes: usize,
}

#[cfg(test)]
use receipts::MAX_COMPLETED_COMMANDS;
mod receipts;

/// The authoritative backend.
pub struct BackendService {
    service_instance_id: eew_protocol::OpaqueId,
    stream_epoch: eew_protocol::OpaqueId,
    stream_epoch_prefix: String,
    stream_generation: u64,
    mode: BackendMode,
    producer: ProducerIdentity,
    limits: Limits,
    /// One backend-process clock timeline used only at state-message writer
    /// admission. It is never substituted for replay or product clocks.
    publication_clock: Arc<dyn Clock>,
    /// Optional SNTP clock surfaced for operator visibility on live regional monitors.
    ntp_clock: Option<Arc<eew_core::NtpClock>>,
    pub(crate) publication_gate: Arc<crate::publication::PublicationGate>,
    store: ProductStore,
    scenario: BundledScenario,
    demo_origin: ProtocolTimestamp,
    origin: ProtocolTimestamp,
    /// Replay position, in nanoseconds from the start of the scenario.
    position_ns: u64,
    run_state: ClockRunState,
    rate: Rate,
    replay_motor: Option<replay::ReplayMotor>,
    /// A private forward cut is being computed. Host authorities remain live;
    /// automatic replay stays at the last committed position until adoption.
    replay_work_pending: bool,
    /// The open historical session, when one has been verified.
    session: Option<Arc<OpenSession>>,
    /// Products present at every position in the current archive stream.
    archive_baseline: Vec<eew_protocol::ProductEnvelope>,
    /// Detections from the open session, scheduled at their own instants.
    ///
    /// Held rather than published at open, so replaying a session releases a
    /// detection where it happened. Publishing them all when the session opens
    /// would put every arrival at position zero, which is the one thing a
    /// replay exists not to do.
    archive_detections: Arc<[crate::replay_schedule::RetainedProduct]>,
    /// What the detection run over the open session found.
    detection_summary: Option<crate::detection::DetectionRunSummary>,
    /// The state of the input link, republished on every stream.
    ///
    /// Held rather than scheduled: it describes the link, not a moment in a
    /// replay, so it belongs at every position of every stream including the
    /// first one a client sees.
    feed: eew_protocol::ProductEnvelope,
    feed_revision: Revision,
    /// Command results by command id, so a retry is answered rather than rerun.
    completed: receipts::Receipts,
    /// Commands superseded before they ran, kept so the client can be told.
    message_counter: u64,
    pending_resnapshot: bool,
    /// Private local configuration, separate from stations and scientific
    /// inputs. Its current projection travels through the product stream so a
    /// reconnect sees one coherent state.
    sites: crate::site::SiteRegistry,
    lifecycle: Option<crate::lifecycle::BackendLifecycle>,
    decisions: Option<crate::decision::BackendDecision>,
    lifecycle_view_stamp: Option<(eew_core::EventLifecycleLedgerHead, bool, bool, BackendMode)>,
    decision_view_stamp: Option<(
        eew_core::DecisionLifecycleLedgerHead,
        bool,
        bool,
        BackendMode,
    )>,
    lifecycle_projection_clock: Arc<dyn Clock>,
    owner_view_context: Option<(Sequence, u64, u32, u32)>,
    site_policy: Option<crate::site::policy::Runtime>,
    site_policy_epoch: String,
    reconstruction_file: Option<Arc<crate::reconstruction::ReconstructionFile>>,
    live_station: Option<live_station::Source>,
}

impl BackendService {
    /// Attach a separately registered decision authority. This does not publish
    /// warnings, evaluate scientific policy or grant an action capability.
    pub fn attach_decisions(
        &mut self,
        decisions: crate::decision::BackendDecision,
    ) -> Result<(), crate::decision::BackendDecisionError> {
        if self.decisions.is_some()
            || self.reconstruction_file.is_some()
            || !self.lifecycle_class_matches(decisions.settings().evidence_class)
        {
            return Err(crate::decision::BackendDecisionError::ModeMismatch);
        }
        self.decisions = Some(decisions);
        if let Err(error) = self.publish_lifecycle_view() {
            self.decisions.take();
            return Err(crate::decision::BackendDecisionError::Publication {
                reason: error.to_string(),
            });
        }
        Ok(())
    }

    #[must_use]
    pub fn decisions(&self) -> Option<&crate::decision::BackendDecision> {
        self.decisions.as_ref()
    }

    /// Trusted local producer surface, independent of client commands/events.
    pub fn submit_decision(
        &mut self,
        command: eew_core::DecisionLifecycleCommand,
    ) -> Result<(), crate::decision::BackendDecisionError> {
        let class = self
            .decisions
            .as_ref()
            .ok_or(crate::decision::BackendDecisionError::ModeMismatch)?
            .settings()
            .evidence_class;
        if !self.lifecycle_class_matches(class) {
            return Err(crate::decision::BackendDecisionError::ModeMismatch);
        }
        self.decisions
            .as_mut()
            .ok_or(crate::decision::BackendDecisionError::ModeMismatch)?
            .submit(command)
    }

    /// Drive accepted storage and lease expiry independently of UI lifetime and
    /// replay position. A mode change blocks new producer actions while the
    /// retained owner still expires its accepted decisions.
    pub fn drive_decisions(
        &mut self,
    ) -> Result<
        Option<eew_core::DecisionLifecycleCommitReceipt>,
        crate::decision::BackendDecisionError,
    > {
        let Some(manager) = self.decisions.as_mut() else {
            return Ok(None);
        };
        let receipt = manager.poll()?;
        manager.submit_expiry_if_due()?;
        Ok(receipt)
    }

    pub async fn close_decisions(&mut self) -> Result<(), crate::decision::BackendDecisionError> {
        if let Some(manager) = self.decisions.take() {
            manager.close().await?;
        }
        Ok(())
    }

    /// Attach a recovered authority without deriving source products.
    pub fn attach_lifecycle(
        &mut self,
        lifecycle: crate::lifecycle::BackendLifecycle,
    ) -> Result<(), BackendError> {
        if self.lifecycle.is_some()
            || self.reconstruction_file.is_some()
            || !self.lifecycle_class_matches(lifecycle.evidence_class())
        {
            return Err(crate::lifecycle::BackendLifecycleError::ModeMismatch.into());
        }
        self.lifecycle = Some(lifecycle);
        if let Err(error) = self.publish_lifecycle_view() {
            self.lifecycle.take();
            return Err(error);
        }
        Ok(())
    }

    fn lifecycle_class_matches(&self, class: eew_domain::EvidenceClass) -> bool {
        matches!(
            (self.mode, class),
            (
                BackendMode::OfflineDemo,
                eew_domain::EvidenceClass::SyntheticFaultInjection
            ) | (
                BackendMode::ArchiveReplay,
                eew_domain::EvidenceClass::HistoricalScientificReplay
            )
        )
    }

    #[must_use]
    pub fn lifecycle(&self) -> Option<&crate::lifecycle::BackendLifecycle> {
        self.lifecycle.as_ref()
    }

    /// Trusted producer surface, separate from client commands and alert policy.
    pub fn submit_lifecycle(
        &mut self,
        command: eew_core::EventLifecycleCommand,
    ) -> Result<(), crate::lifecycle::BackendLifecycleError> {
        let class = self
            .lifecycle
            .as_ref()
            .ok_or(crate::lifecycle::BackendLifecycleError::ModeMismatch)?
            .evidence_class();
        if !self.lifecycle_class_matches(class) {
            return Err(crate::lifecycle::BackendLifecycleError::ModeMismatch);
        }
        self.lifecycle
            .as_mut()
            .ok_or(crate::lifecycle::BackendLifecycleError::ModeMismatch)?
            .submit(command)
    }

    pub fn poll_lifecycle(&mut self) -> Result<Option<Delta>, BackendError> {
        self.drive_lifecycle()
    }

    pub async fn close_lifecycle(&mut self) -> Result<(), crate::lifecycle::BackendLifecycleError> {
        if let Some(lifecycle) = self.lifecycle.take() {
            lifecycle.close().await?;
        }
        Ok(())
    }
    /// Opens a service over the bundled scenario.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when the scenario or the journal cannot be
    /// built.
    pub fn new(
        service_instance_id: &str,
        stream_epoch: &str,
        producer: ProducerIdentity,
        origin: ProtocolTimestamp,
        limits: Limits,
    ) -> Result<Self, BackendError> {
        Self::new_with_publication_clock(
            service_instance_id,
            stream_epoch,
            producer,
            origin,
            limits,
            Arc::new(SystemClock::new()),
        )
    }

    /// Opens a bundled replay with an explicit spatial edition.
    ///
    /// # Errors
    ///
    /// Returns an error if the replay or its ephemeral site registry cannot open.
    pub fn new_with_demo_extent(
        service_instance_id: &str,
        stream_epoch: &str,
        producer: ProducerIdentity,
        origin: ProtocolTimestamp,
        limits: Limits,
        extent: DemoExtent,
    ) -> Result<Self, BackendError> {
        let sites = crate::site::SiteRegistry::ephemeral(limits.maximum_monitored_sites)?;
        Self::open_bundled(
            (service_instance_id, stream_epoch),
            producer,
            origin,
            limits,
            sites,
            Arc::new(SystemClock::new()),
            extent,
        )
    }

    /// Opens a service with an injected backend-publication clock.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when the scenario or journal cannot be built.
    pub fn new_with_publication_clock(
        service_instance_id: &str,
        stream_epoch: &str,
        producer: ProducerIdentity,
        origin: ProtocolTimestamp,
        limits: Limits,
        publication_clock: Arc<dyn Clock>,
    ) -> Result<Self, BackendError> {
        let sites = crate::site::SiteRegistry::ephemeral(limits.maximum_monitored_sites)?;
        Self::new_with_site_registry_and_publication_clock(
            service_instance_id,
            stream_epoch,
            producer,
            origin,
            limits,
            sites,
            publication_clock,
        )
    }

    /// Opens a service over the bundled scenario and an admitted private site
    /// registry.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when the registry bound disagrees with the
    /// advertised protocol limit, or when the scenario/projection cannot be
    /// built.
    pub fn new_with_site_registry(
        service_instance_id: &str,
        stream_epoch: &str,
        producer: ProducerIdentity,
        origin: ProtocolTimestamp,
        limits: Limits,
        sites: crate::site::SiteRegistry,
    ) -> Result<Self, BackendError> {
        Self::new_with_site_registry_and_publication_clock(
            service_instance_id,
            stream_epoch,
            producer,
            origin,
            limits,
            sites,
            Arc::new(SystemClock::new()),
        )
    }

    /// Opens a service over an admitted site registry and injected publication
    /// clock.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when the registry bound disagrees with the
    /// advertised protocol limit, or when the scenario/projection cannot be
    /// built.
    pub fn new_with_site_registry_and_publication_clock(
        service_instance_id: &str,
        stream_epoch: &str,
        producer: ProducerIdentity,
        origin: ProtocolTimestamp,
        limits: Limits,
        sites: crate::site::SiteRegistry,
        publication_clock: Arc<dyn Clock>,
    ) -> Result<Self, BackendError> {
        Self::open_bundled(
            (service_instance_id, stream_epoch),
            producer,
            origin,
            limits,
            sites,
            publication_clock,
            DemoExtent::default(),
        )
    }

    fn open_bundled(
        (service_instance_id, stream_epoch): (&str, &str),
        producer: ProducerIdentity,
        origin: ProtocolTimestamp,
        limits: Limits,
        sites: crate::site::SiteRegistry,
        publication_clock: Arc<dyn Clock>,
        extent: DemoExtent,
    ) -> Result<Self, BackendError> {
        if sites.maximum_sites() != limits.maximum_monitored_sites {
            return Err(crate::site::SiteRegistryError::CapacityMismatch {
                registry_maximum: sites.maximum_sites(),
                protocol_maximum: limits.maximum_monitored_sites,
            }
            .into());
        }
        let service_instance_id = identity(service_instance_id)?;
        let stream_epoch_prefix = stream_epoch.to_owned();
        let site_policy_epoch = stream_epoch_prefix.clone();
        let stream_epoch = identity(stream_epoch)?;
        let journal = RevisionJournal::new(
            service_instance_id.clone(),
            stream_epoch.clone(),
            limits.journal_capacity as usize,
        )?;
        let scenario = BundledScenario::with_extent(&producer, origin, extent)?;
        let feed_producer = producer.clone();
        let mut service = Self {
            service_instance_id,
            stream_epoch,
            stream_epoch_prefix,
            stream_generation: 0,
            mode: BackendMode::OfflineDemo,
            producer,
            limits,
            publication_gate: Arc::new(crate::publication::PublicationGate::new(
                publication_clock.clone(),
            )),
            publication_clock,
            ntp_clock: None,
            store: ProductStore::new(journal),
            scenario,
            demo_origin: origin,
            origin,
            position_ns: 0,
            run_state: ClockRunState::Paused,
            rate: Rate::ORIGINAL,
            replay_motor: None,
            replay_work_pending: false,
            session: None,
            archive_baseline: Vec::new(),
            archive_detections: Arc::from(Vec::new()),
            detection_summary: None,
            feed: crate::scenario::feed_envelope(
                &feed_producer,
                origin,
                Revision::FIRST,
                &crate::feed::FeedHealth::bundled(),
            )?,
            feed_revision: Revision::FIRST,
            completed: receipts::Receipts::default(),
            message_counter: 0,
            pending_resnapshot: false,
            sites,
            lifecycle: None,
            decisions: None,
            lifecycle_view_stamp: None,
            decision_view_stamp: None,
            owner_view_context: None,
            site_policy: None,
            site_policy_epoch,
            reconstruction_file: None,
            live_station: None,
            lifecycle_projection_clock: Arc::new(SystemClock::new()),
        };
        // The input link, before anything derived from it. A client connecting
        // to a fresh daemon that never opens a session or seeks would otherwise
        // never be told what the input is, which is the one thing section 9.2
        // exists to make visible.
        service
            .store
            .apply(Operation::Upsert, service.feed.clone())?;
        // The state at position zero exists as soon as the scenario is loaded.
        // Advancing publishes what falls due *after* the current position, so
        // without this the demo's opening products -- the service saying it is
        // serving, and the stations -- would appear only if something sought,
        // and a straight play-through would never show them.
        let initial: Vec<_> = service
            .scenario
            .due_through(0)
            .into_iter()
            .map(|scheduled| (scheduled.operation, scheduled.envelope.clone()))
            .collect();
        let _initial = service.publish_replay(initial)?;
        let site_projection = service.site_projection()?;
        let _site_initial = service.publish_replay(site_projection)?;
        Ok(service)
    }

    /// Registers an optional SNTP clock whose synchronization status is
    /// surfaced on the regional station monitor product.
    pub fn set_ntp_clock(&mut self, clock: Arc<eew_core::NtpClock>) {
        self.ntp_clock = Some(clock);
    }

    #[must_use]
    pub const fn mode(&self) -> BackendMode {
        self.mode
    }

    #[must_use]
    pub const fn position_ns(&self) -> u64 {
        self.position_ns
    }

    #[must_use]
    pub const fn run_state(&self) -> ClockRunState {
        self.run_state
    }

    #[must_use]
    pub const fn sequence(&self) -> Sequence {
        self.store.sequence()
    }

    #[must_use]
    pub const fn store(&self) -> &ProductStore {
        &self.store
    }

    /// Private monitored-site configuration authority.
    #[must_use]
    pub const fn site_registry(&self) -> &crate::site::SiteRegistry {
        &self.sites
    }

    /// What this backend offers.
    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        let mut capabilities = Capabilities {
            protocol_versions: vec![PROTOCOL_VERSION.to_owned()],
            product_schema_versions: vec![
                "eew.product.service-health/1".to_owned(),
                "eew.product.station-observation/1".to_owned(),
                "eew.product.source-revision/1".to_owned(),
                "eew.product.arrival-field/1".to_owned(),
                "eew.product.ground-motion-grid/1".to_owned(),
                crate::historical::HISTORICAL_SESSION_SCHEMA.to_owned(),
                crate::waveform::WAVEFORM_VIEWPORT_SCHEMA.to_owned(),
                crate::diagnostics::DIAGNOSTIC_BUNDLE_SCHEMA.to_owned(),
                crate::lifecycle::LIFECYCLE_VIEW_SCHEMA.to_owned(),
                crate::decision::DECISION_VIEW_SCHEMA.to_owned(),
                eew_protocol::MONITORED_SITE_STATE_SCHEMA.to_owned(),
                eew_products::site::SITE_IMPACT_UNAVAILABLE_SCHEMA.to_owned(),
            ],
            commands: vec![
                CommandType::LoadBundledScenario,
                CommandType::Play,
                CommandType::Pause,
                CommandType::Step,
                CommandType::Seek,
                CommandType::Reset,
                CommandType::SetRate,
                CommandType::OpenVerifiedReplay,
                CommandType::RequestWaveformViewport,
                CommandType::CreateMonitoredSite,
                CommandType::ReplaceMonitoredSite,
                CommandType::DeleteMonitoredSite,
                CommandType::SelectSite,
                CommandType::ExportDiagnostics,
                CommandType::RequestCatchUp,
                CommandType::RequestResnapshot,
                CommandType::Disconnect,
            ],
            modes: vec![BackendMode::OfflineDemo, BackendMode::ArchiveReplay],
            limits: self.limits,
        };
        if self.session.as_ref().is_some_and(|s| {
            s.verified
                .descriptor()
                .files
                .iter()
                .any(|f| f.kind == crate::historical::ReferenceKind::ReviewedJmaIntensities)
        }) {
            capabilities
                .product_schema_versions
                .push(eew_products::jma_bulletin::SCHEMA.to_owned());
        }
        if self.mode == BackendMode::LiveShadow {
            capabilities.modes = vec![BackendMode::LiveShadow];
            capabilities
                .commands
                .retain(|kind| !self.unavailable_live_command(*kind));
            capabilities.product_schema_versions.extend([
                crate::live_station::view::SCHEMA.to_owned(),
                crate::live_station::view::MOTION_SCHEMA.to_owned(),
                crate::live_station::view::NOWCAST_SCHEMA.to_owned(),
                crate::live_station::view::SOURCE_SCHEMA.to_owned(),
                crate::FEED_HEALTH_SCHEMA.to_owned(),
                eew_products::detection::DETECTION_CANDIDATE_SCHEMA.to_owned(),
                eew_products::phase_pick::PHASE_PICK_SCHEMA.to_owned(),
                eew_products::ground_motion_v2::STATION_MOTION_SCHEMA.to_owned(),
            ]);
            if self.regional_station_monitor_attached() {
                capabilities
                    .product_schema_versions
                    .push(crate::live_station::monitor::SCHEMA.to_owned());
            }
            if self
                .live_station
                .as_ref()
                .is_some_and(|source| source.waveforms.is_some())
            {
                capabilities
                    .product_schema_versions
                    .push(crate::waveform::LIVE_WAVEFORM_SUPPORT_SCHEMA.to_owned());
            }
            if self.regional_count_windows_configured() {
                capabilities.product_schema_versions.extend([
                    crate::live_station::count_window::SCHEMA.to_owned(),
                    crate::live_station::count_window::DETAILS_SCHEMA.to_owned(),
                    crate::live_station::count_window::INTAKE_SCHEMA.to_owned(),
                ]);
            }
            if self
                .live_station
                .as_ref()
                .is_some_and(|s| s.regional_decision.is_some())
            {
                capabilities
                    .product_schema_versions
                    .push(crate::site::policy::current::SCHEMA.to_owned());
            }
            if self
                .live_station
                .as_ref()
                .is_some_and(|s| s.latest.health.nowcast.is_some() || s.regional_nowcast.is_some())
            {
                capabilities
                    .product_schema_versions
                    .push(eew_products::direct_motion::LIVE_SCHEMA.to_owned());
            }
            if self
                .live_station
                .as_ref()
                .is_some_and(|s| s.latest.health.source.is_some())
            {
                capabilities.product_schema_versions.extend([
                    "eew.product.event-hypothesis/1".to_owned(),
                    eew_products::source_v2::SourceRevisionV2::LIVE_SCHEMA.to_owned(),
                    "eew.product.arrival-field/1".to_owned(),
                    eew_products::site_arrival::SCHEMA.to_owned(),
                ]);
            }
            if self
                .live_station
                .as_ref()
                .is_some_and(|s| s.regional_prediction.is_some())
            {
                capabilities
                    .product_schema_versions
                    .push(eew_products::source_prediction::FIELD_SCHEMA.to_owned());
            }
            if self
                .live_station
                .as_ref()
                .is_some_and(|s| s.regional_site_arrivals.is_some())
            {
                capabilities
                    .product_schema_versions
                    .push(eew_products::site_arrival::SCHEMA.to_owned());
            }
            if self
                .live_station
                .as_ref()
                .is_some_and(|station| station.regional_source_inspection.is_some())
            {
                capabilities
                    .product_schema_versions
                    .push(crate::site::policy::source_inspection::SCHEMA.to_owned());
            }
            if let Some(regional) = self
                .live_station
                .as_ref()
                .and_then(|s| s.regional_source.as_ref())
            {
                capabilities.product_schema_versions.extend([
                    "eew.product.event-hypothesis/1".to_owned(),
                    eew_products::source_v2::SourceRevisionV2::LIVE_SCHEMA.to_owned(),
                    eew_products::arrival::ArrivalField::SCHEMA.to_owned(),
                ]);
                if regional.has_magnitude() {
                    capabilities
                        .product_schema_versions
                        .push(eew_products::local_magnitude::SOURCE_MAGNITUDE_SCHEMA.to_owned());
                }
            }
        }
        if self.mode == BackendMode::ArchiveReplay {
            capabilities
                .product_schema_versions
                .push(eew_products::site_motion::SCHEMA.to_owned());
            if self.motion_envelope_config().is_some() {
                capabilities
                    .product_schema_versions
                    .push(eew_products::motion_envelope::SCHEMA.to_owned());
            }
            if self.site_policy_config().is_some() {
                capabilities
                    .product_schema_versions
                    .push(crate::site::policy::PREVIEW_SCHEMA.to_owned());
            }
        }
        if self.session.as_ref().is_some_and(|session| {
            session.verified.descriptor().source_development.is_some()
                || session
                    .verified
                    .descriptor()
                    .system_source_development
                    .is_some()
        }) {
            capabilities.product_schema_versions.extend([
                eew_products::source_v2::SourceRevisionV2::SCHEMA.to_owned(),
                "eew.product.event-hypothesis/1".to_owned(),
                eew_products::site_arrival::SCHEMA.to_owned(),
            ]);
            if self.session.as_ref().is_some_and(|session| {
                let descriptor = session.verified.descriptor();
                descriptor
                    .source_development
                    .as_ref()
                    .is_some_and(|c| c.ground_motion.is_some())
                    || descriptor
                        .system_source_development
                        .as_ref()
                        .is_some_and(|c| c.source.ground_motion.is_some())
            }) {
                capabilities
                    .product_schema_versions
                    .push(eew_products::source_prediction::FIELD_SCHEMA.to_owned());
            }
            if self.session.as_ref().is_some_and(|session| {
                let descriptor = session.verified.descriptor();
                descriptor
                    .source_development
                    .as_ref()
                    .is_some_and(|c| c.intensity.is_some())
                    || descriptor
                        .system_source_development
                        .as_ref()
                        .is_some_and(|c| c.source.intensity.is_some())
            }) {
                capabilities
                    .product_schema_versions
                    .push(eew_products::source_intensity::FIELD_SCHEMA.to_owned());
            }
        }
        if self.session.as_ref().is_some_and(|session| {
            session
                .verified
                .descriptor()
                .station_motion_development
                .is_some()
        }) {
            capabilities
                .product_schema_versions
                .push(eew_products::ground_motion_v2::STATION_MOTION_SCHEMA.to_owned());
            if self
                .session
                .as_ref()
                .and_then(|session| {
                    session
                        .verified
                        .descriptor()
                        .station_motion_development
                        .as_ref()
                })
                .is_some_and(|config| config.mmi_development)
            {
                capabilities
                    .product_schema_versions
                    .push(eew_products::station_intensity::STATION_MMI_SCHEMA.to_owned());
            }
            if self
                .session
                .as_ref()
                .and_then(|session| {
                    session
                        .verified
                        .descriptor()
                        .station_motion_development
                        .as_ref()
                })
                .is_some_and(|config| config.local_magnitude_development)
            {
                capabilities
                    .product_schema_versions
                    .push(eew_products::local_magnitude::SOURCE_MAGNITUDE_SCHEMA.to_owned());
            }
        }
        if self
            .session
            .as_ref()
            .and_then(|s| s.verified.descriptor().station_motion_development.as_ref())
            .is_some_and(|c| c.direct_nowcast.is_some())
        {
            capabilities
                .product_schema_versions
                .push(eew_products::direct_motion::SCHEMA.to_owned());
        }
        if self.sites.recovery_required() {
            capabilities
                .commands
                .retain(|kind| !site_commands::mutation(*kind));
        }
        capabilities
    }

    /// The clock as the client should see it.
    #[must_use]
    pub fn clock(&self) -> ClockState {
        if let Some(live) = &self.live_station {
            return ClockState {
                state: ClockRunState::Paused,
                observed_at_utc: self.origin,
                data_time_utc: live
                    .latest
                    .health
                    .channels
                    .iter()
                    .map(|c| c.sample_end_utc)
                    .max()
                    .map(ProtocolTimestamp::from_utc),
                replay_position_ns: None,
                // Animation allowance, not a host-UTC uncertainty estimate.
                clock_uncertainty_ns: 0,
                rate: Rate::ORIGINAL,
            };
        }
        let data_time_utc = if self.mode == BackendMode::ArchiveReplay {
            i64::try_from(self.position_ns)
                .ok()
                .and_then(|position| self.origin.unix_nanos().checked_add(position))
                .and_then(|instant| eew_domain::UtcTimestamp::from_unix_nanos(instant).ok())
                .map(ProtocolTimestamp::from_utc)
        } else {
            None
        };
        ClockState {
            state: if self.replay_work_pending {
                ClockRunState::Paused
            } else {
                self.run_state
            },
            observed_at_utc: self.origin,
            data_time_utc,
            replay_position_ns: Some(self.position_ns),
            clock_uncertainty_ns: CLOCK_UNCERTAINTY_NS,
            rate: self.rate,
        }
    }

    /// A coherent snapshot at the current sequence.
    #[must_use]
    pub fn snapshot(&mut self) -> Snapshot {
        let message_id = self.next_message_id("snapshot");
        Snapshot {
            schema_version: SNAPSHOT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id,
            generated_utc: self.origin,
            backend_publication: None,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            mode: self.mode,
            sequence: self.store.sequence(),
            earliest_journal_sequence_available: self.store.journal().earliest_retained_sequence(),
            clock: self.clock(),
            capabilities: self.capabilities(),
            products: self.store.products().into_iter().cloned().collect(),
            qualification: Some({
                let mut qualification = if self.mode == BackendMode::LiveShadow {
                    live_station::QUALIFICATION.to_owned()
                } else {
                    QUALIFICATION.to_owned()
                };
                if self.sites.recovery_required() {
                    qualification.push_str("; ");
                    qualification.push_str(crate::site::STORAGE_RECOVERY_QUALIFICATION);
                }
                qualification
            }),
        }
    }

    /// Advances replay time and publishes whatever became due.
    ///
    /// Returns `None` when nothing was due, so an idle tick costs no journal
    /// entry and no message. A backend that emitted an empty delta per frame
    /// would keep a client busy proving that nothing happened.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when a scheduled product is refused by the
    /// store, which would mean the scenario contradicts itself.
    pub fn advance_to(&mut self, position_ns: u64) -> Result<Option<Delta>, BackendError> {
        self.advance_to_cancellable(position_ns, &|| false)
    }

    fn advance_to_cancellable(
        &mut self,
        position_ns: u64,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Delta>, BackendError> {
        crate::preparation::checkpoint(cancelled)?;
        let duration = self.replay_duration_ns();
        let target = position_ns.min(duration);
        if target <= self.position_ns {
            return Ok(None);
        }
        let previous_position = self.position_ns;
        let previous_run_state = self.run_state;
        self.position_ns = target;
        if self.position_ns >= duration {
            // The scenario is over. Saying so is the backend's job; a console
            // that inferred it from the position would be computing time.
            self.run_state = ClockRunState::Paused;
        }
        let result = if self.mode == BackendMode::ArchiveReplay {
            // Decode one immutable retained body at a time. Any failure aborts
            // the existing publication transaction and restores the cursor.
            let schedule = self.archive_detections.clone();
            self.publish_replay_try(
                schedule
                    .iter()
                    .filter(|scheduled| {
                        scheduled.at_ns > previous_position && scheduled.at_ns <= target
                    })
                    .map(|scheduled| {
                        crate::preparation::checkpoint(cancelled)?;
                        scheduled
                            .decode()
                            .map(|(operation, product)| (scheduled.at_ns, operation, product))
                    }),
            )
        } else if self.mode == BackendMode::OfflineDemo {
            let due: Vec<_> = self
                .scenario
                .due_between(previous_position, target)
                .into_iter()
                .map(|scheduled| (scheduled.operation, scheduled.envelope.clone()))
                .collect();
            self.publish_replay(due)
        } else {
            self.publish(Vec::new())
        };
        match result {
            Ok(delta) => Ok(delta),
            Err(error) => {
                self.position_ns = previous_position;
                self.run_state = previous_run_state;
                Err(error)
            }
        }
    }

    pub(crate) fn preflight_command(&mut self, command: &Command) -> Option<CommandOutcome> {
        if let Some(outcome) = self.retry_command(command) {
            return Some(outcome);
        }
        if let Err(reason) = command.validate(self.limits) {
            return Some(self.reject_unadmitted(
                command,
                ErrorCategory::MalformedMessage,
                &reason.to_string(),
                Recoverability::RetrySameConnection,
            ));
        }
        if command.expected_service_instance_id != self.service_instance_id {
            return Some(self.reject_unadmitted(
                command,
                ErrorCategory::ServiceInstanceMismatch,
                "this is a different backend process",
                Recoverability::Reconnect,
            ));
        }
        if command.expected_stream_epoch != self.stream_epoch {
            return Some(self.reject_unadmitted(
                command,
                ErrorCategory::StreamEpochMismatch,
                "the stream epoch has changed",
                Recoverability::RequestResnapshot,
            ));
        }
        if self.completed.full() {
            if command.arguments.expected_descriptor_sha256.is_some() {
                return Some(self.reject_unadmitted(
                    command,
                    ErrorCategory::ResourceExhausted,
                    "command receipt window is full; resnapshot before requesting a pinned replay",
                    Recoverability::RequestResnapshot,
                ));
            }
            if let Err(error) = self.retire_receipt_window() {
                return Some(self.rejection(
                    command,
                    ErrorCategory::ResourceExhausted,
                    &format!("receipt window cannot rotate: {error}"),
                    Recoverability::Fatal,
                ));
            }
            let mut outcome = self.rejection(
                command,
                ErrorCategory::StreamEpochMismatch,
                "command receipt window retired; use the fresh snapshot and a new command identity",
                Recoverability::RequestResnapshot,
            );
            outcome.snapshot = self.take_execution_snapshot();
            self.remember(command, &outcome);
            return Some(outcome);
        }
        if self.sites.recovery_required() && site_commands::mutation(command.command_type) {
            return Some(self.reject(
                command,
                ErrorCategory::StorageFailure,
                crate::site::STORAGE_RECOVERY_QUALIFICATION,
                Recoverability::Fatal,
            ));
        }
        if self.mode == BackendMode::LiveShadow
            && self.unavailable_live_command(command.command_type)
        {
            return Some(self.reject(
                command,
                ErrorCategory::CommandRejected,
                "replay control is unavailable in development live shadow",
                Recoverability::RetrySameConnection,
            ));
        }
        None
    }

    /// Handles one client command.
    ///
    /// This synchronous compatibility surface completes optional site writes on
    /// its caller, along with historical preparation and explicit replay cuts.
    /// The daemon uses [`crate::execution::ExecutionHandle`] for bounded site
    /// writes and paused forward archive work, with the same publication checks.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] only when the service itself fails. A command
    /// the client got wrong comes back as a rejected result, because that is
    /// information the client needs rather than a fault in the backend.
    pub fn handle(&mut self, command: &Command) -> Result<CommandOutcome, BackendError> {
        if let Some(outcome) = self.preflight_command(command) {
            return Ok(outcome);
        }

        let mut artifact = None;
        let (replay_cut, control_clock) = self.settle_replay_control(command)?;
        let delta = match command.command_type {
            CommandType::Play => {
                self.run_state = ClockRunState::Running;
                Some(self.clock_delta())
            }
            CommandType::Pause => {
                self.run_state = ClockRunState::Paused;
                Some(self.clock_delta())
            }
            CommandType::Step => {
                // A deliberate step moves the cursor. The backend motor owns
                // running playback; manual UI controls pause before stepping.
                let step = command.arguments.step_duration_ns.unwrap_or(1_000_000_000);
                match self.advance_to(self.position_ns.saturating_add(step)) {
                    Ok(delta) => delta.or_else(|| Some(self.clock_delta())),
                    Err(error) => {
                        return Ok(self.reject_replay_control(command, &error, replay_cut));
                    }
                }
            }
            CommandType::Seek => {
                let Some(position) = command.arguments.seek_position_ns else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "seek requires a position",
                        Recoverability::RetrySameConnection,
                    ));
                };
                let delta = match self.seek_to(position) {
                    Ok(delta) => delta,
                    Err(error) => {
                        return Ok(self.reject_replay_control(command, &error, replay_cut));
                    }
                };
                self.with_clock_if_continuous(delta)
            }
            CommandType::Reset => {
                let delta = match self.seek_to(0) {
                    Ok(delta) => delta,
                    Err(error) => {
                        return Ok(self.reject_replay_control(command, &error, replay_cut));
                    }
                };
                self.with_clock_if_continuous(delta)
            }
            CommandType::SetRate => {
                let Some(rate) = command.arguments.rate else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "set_rate requires a rate",
                        Recoverability::RetrySameConnection,
                    ));
                };
                if rate.numerator == 0 || rate.denominator == 0 {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "a replay rate must be positive",
                        Recoverability::RetrySameConnection,
                    ));
                }
                self.rate = rate;
                Some(self.clock_delta())
            }
            CommandType::LoadBundledScenario => {
                if let Err(error) = self.load_bundled_replay() {
                    return Ok(self.reject_replay_control(command, &error, replay_cut));
                }
                None
            }
            CommandType::RequestCatchUp => {
                let Some(after) = command.arguments.after_sequence else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::MalformedMessage,
                        "catch-up requires the client's applied sequence",
                        Recoverability::RetrySameConnection,
                    ));
                };
                match self.catch_up(after) {
                    Ok(delta) => delta,
                    Err(reason) => {
                        return Ok(self.reject(
                            command,
                            ErrorCategory::SequenceGap,
                            &reason,
                            Recoverability::RequestResnapshot,
                        ));
                    }
                }
            }
            // Answered by the connection rather than the state machine: a
            // resnapshot is a message, not a mutation, and disconnecting is
            // not something the store has an opinion about.
            CommandType::RequestResnapshot | CommandType::Disconnect => None,
            CommandType::OpenVerifiedReplay => {
                let Some(path) = command.arguments.descriptor_path.as_ref() else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "opening a replay requires a session descriptor path",
                        Recoverability::RetrySameConnection,
                    ));
                };
                match self.open_session(
                    Path::new(path),
                    command.arguments.expected_descriptor_sha256,
                ) {
                    Ok(delta) => delta,
                    // A refused session is information the user needs -- which
                    // file, and what was wrong with it -- not a backend fault.
                    Err(reason) => {
                        return Ok(self.reject(
                            command,
                            ErrorCategory::NotFound,
                            &reason,
                            Recoverability::RetrySameConnection,
                        ));
                    }
                }
            }
            CommandType::ExportDiagnostics => {
                // Published as a product so it reaches the console the same way
                // everything else does, and so exporting one is recorded in the
                // journal rather than being an invisible side channel.
                match self.publish_diagnostics() {
                    Ok(delta) => delta,
                    Err(reason) => {
                        return Ok(self.reject(
                            command,
                            ErrorCategory::StorageFailure,
                            &reason,
                            Recoverability::RetrySameConnection,
                        ));
                    }
                }
            }
            CommandType::CreateMonitoredSite
            | CommandType::ReplaceMonitoredSite
            | CommandType::DeleteMonitoredSite => {
                let change = match self.prepare_site_change(command) {
                    Ok(change) => change,
                    Err(outcome) => return Ok(*outcome),
                };
                artifact = Some(site_artifact(&change.site.site_id));
                match self.commit_site_change(change.candidate, &change.site, change.deletion) {
                    Ok(delta) => delta,
                    Err(error) => return Ok(self.reject_site_change(command, &error)),
                }
            }
            CommandType::SelectSite => {
                let Some(site_id) = command.arguments.site_id.as_ref() else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "selecting a monitored site requires its identity",
                        Recoverability::RetrySameConnection,
                    ));
                };
                if self.sites.get(site_id).is_none() {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::NotFound,
                        "the selected monitored site does not exist",
                        Recoverability::RetrySameConnection,
                    ));
                }
                // Selection is presentation state. The command verifies the
                // backend identity and site existence; it does not revise site
                // configuration or scientific products.
                artifact = Some(site_artifact(site_id));
                None
            }
            CommandType::RequestWaveformViewport => {
                let Some(request) = command.arguments.viewport.as_ref() else {
                    return Ok(self.reject(
                        command,
                        ErrorCategory::CommandRejected,
                        "a viewport request is required",
                        Recoverability::RetrySameConnection,
                    ));
                };
                match self.publish_viewport(request) {
                    Ok(delta) => delta,
                    // Refused with the reason. A client told "completed" for a
                    // viewport it never receives would wait for one for ever.
                    Err(reason) => {
                        return Ok(self.reject(
                            command,
                            ErrorCategory::NotFound,
                            &reason,
                            Recoverability::RetrySameConnection,
                        ));
                    }
                }
            }
        };

        let delta = if self.pending_resnapshot {
            None
        } else {
            self.include_replay_cut(replay_cut, delta)
        };
        self.install_control_clock(control_clock);
        let snapshot = if std::mem::take(&mut self.pending_resnapshot) {
            Some(self.snapshot())
        } else {
            None
        };
        let mut result = self.completed_result(command, delta.as_ref().map(|delta| delta.sequence));
        result.artifact = artifact;
        let outcome = CommandOutcome {
            result,
            delta,
            snapshot,
        };
        self.remember(command, &outcome);
        Ok(outcome)
    }

    /// Moves the replay position, republishing from the start when going back.
    ///
    /// Seeking backwards cannot un-publish: the journal is append-only and a
    /// product that existed is not unmade by moving a cursor. What it does is
    /// re-establish the state at that instant, which for this scenario means
    /// everything scheduled at or before it. The store's idempotency makes
    /// that cost nothing when the products are already held.
    fn seek_to(&mut self, position_ns: u64) -> Result<Option<Delta>, BackendError> {
        let target = position_ns.min(self.replay_duration_ns());
        if target < self.position_ns {
            self.reset_stream(target)?;
            return Ok(None);
        }
        // Every forward control uses one release operation. Backward movement
        // still rebuilds the complete prefix in a fresh transport epoch.
        self.advance_to(target)
    }

    /// Detections whose instant the replay has reached.
    ///
    /// Every one at or before the position, not only the newly due ones: the
    /// store is idempotent, so re-offering a held product costs nothing, and a
    /// seek must be able to re-establish state rather than only extend it.
    fn detections_through(
        &self,
        position_ns: u64,
    ) -> impl Iterator<Item = Result<(Operation, eew_protocol::ProductEnvelope), BackendError>> + use<>
    {
        let schedule = self.archive_detections.clone();
        let end = schedule.partition_point(|product| product.at_ns <= position_ns);
        (0..end).map(move |index| schedule[index].decode())
    }

    /// What the detection run over the open session found, if one ran.
    #[must_use]
    pub const fn detection_summary(&self) -> Option<&crate::detection::DetectionRunSummary> {
        self.detection_summary.as_ref()
    }

    /// Replaces the held feed health with a new revision of it.
    ///
    /// The identity is stable and the revision advances, so a client sees the
    /// link change rather than one link disappearing and another arriving.
    fn revise_feed(&mut self, health: &crate::feed::FeedHealth) -> Result<(), BackendError> {
        let next = self
            .feed_revision
            .next()
            .ok_or(BackendError::StreamEpochExhausted)?;
        self.feed = crate::scenario::feed_envelope(&self.producer, self.origin, next, health)?;
        self.feed_revision = next;
        Ok(())
    }

    fn site_projection(
        &self,
    ) -> Result<Vec<(Operation, eew_protocol::ProductEnvelope)>, BackendError> {
        let mut products = Vec::with_capacity(self.sites.len().saturating_mul(2));
        for site in self.sites.sites() {
            products.extend(crate::site::site_product_envelopes(site, &self.producer)?);
        }
        Ok(products)
    }

    fn site_policy_config(&self) -> Option<&crate::site::policy::PolicyConfig> {
        self.session
            .as_ref()?
            .verified
            .descriptor()
            .station_motion_development
            .as_ref()?
            .site_policy_development
            .as_ref()
    }

    fn ensure_site_policy_owner(&mut self) -> Result<bool, BackendError> {
        let Some(config) = self.site_policy_config().cloned() else {
            self.site_policy = None;
            return Ok(false);
        };
        let evidence_class: eew_domain::EvidenceClass =
            serde_json::from_value(serde_json::Value::String(
                self.session
                    .as_ref()
                    .ok_or(BackendError::StreamEpochExhausted)?
                    .verified
                    .descriptor()
                    .evidence_class
                    .clone(),
            ))
            .map_err(|e| crate::site::SiteRegistryError::Projection {
                reason: e.to_string(),
            })?;
        if self
            .site_policy
            .as_ref()
            .is_none_or(|r| !r.matches(&config, &self.site_policy_epoch, evidence_class))
        {
            self.site_policy = Some(crate::site::policy::Runtime::new(
                config,
                &self.site_policy_epoch,
                evidence_class,
            )?);
        }
        Ok(true)
    }

    fn site_policy_product(
        &mut self,
        budget: usize,
    ) -> Result<Option<eew_protocol::ProductEnvelope>, BackendError> {
        if !self.ensure_site_policy_owner()? {
            return Ok(None);
        }
        let Some(now) = self.clock().data_time_utc else {
            return Ok(None);
        };
        self.site_policy
            .as_mut()
            .ok_or(BackendError::StreamEpochExhausted)?
            .product(
                &self.store,
                &self.sites.sites(),
                &self.producer,
                now,
                self.position_ns,
                budget,
            )
    }

    fn site_policy_products(
        &mut self,
        budget: usize,
        capacity: usize,
    ) -> Result<Vec<eew_protocol::ProductEnvelope>, BackendError> {
        if !self.ensure_site_policy_owner()? {
            return Ok(Vec::new());
        }
        let Some(now) = self.clock().data_time_utc else {
            return Ok(Vec::new());
        };
        let Some(runtime) = self.site_policy.as_mut() else {
            return Ok(Vec::new());
        };
        runtime.products(
            &self.store,
            &self.sites.sites(),
            &self.producer,
            now,
            self.position_ns,
            (budget, capacity),
        )
    }

    fn post_event_site_review_ready(&self) -> bool {
        !self.sites.is_empty()
            && self.session.as_ref().is_some_and(|s| {
                s.verified
                    .descriptor()
                    .station_motion_development
                    .as_ref()
                    .is_some_and(|c| c.post_event_review_development)
            })
            && self.position_ns >= self.replay_duration_ns()
            && self
                .detection_summary
                .as_ref()
                .is_some_and(|s| s.scientific_path_available && s.records_beyond_limit == 0)
    }

    fn post_event_site_review(
        &self,
        budget: usize,
    ) -> Result<Option<eew_protocol::ProductEnvelope>, BackendError> {
        if !self.post_event_site_review_ready() {
            return Ok(None);
        }
        let Some(session) = &self.session else {
            return Ok(None);
        };
        let descriptor = session.verified.descriptor();
        let Some(now) = self.clock().data_time_utc else {
            return Ok(None);
        };
        let original_policy = self
            .site_policy
            .as_ref()
            .and_then(|runtime| runtime.recorded_context())
            .map(|context| {
                let history = self
                    .store
                    .products()
                    .into_iter()
                    .find(|p| p.payload_schema_version == crate::site::policy::EVALUATIONS_SCHEMA)
                    .map(|p| {
                        crate::site::policy::EvaluationHistory::from_envelope(p, &context.preview)
                    })
                    .transpose()?;
                Ok::<_, BackendError>(crate::site::review::OriginalPolicyCut {
                    preview: context.preview.clone(),
                    original_evaluations: history,
                })
            })
            .transpose()?;
        crate::site::review::product(
            &descriptor.session_id,
            serde_json::from_value(serde_json::Value::String(descriptor.evidence_class.clone()))
                .map_err(|e| crate::site::SiteRegistryError::Projection {
                    reason: e.to_string(),
                })?,
            descriptor.start_unix_nanos,
            descriptor.end_exclusive_unix_nanos,
            &crate::replay_schedule::site_review_products(&self.archive_detections)?,
            &self.sites.sites(),
            original_policy,
            &self.producer,
            now,
            budget,
        )
    }

    fn nominal_site_references(
        &self,
        budget: usize,
        capacity: usize,
    ) -> Result<Vec<(Operation, eew_protocol::ProductEnvelope)>, BackendError> {
        let mut output = Vec::new();
        let has_arrivals = self
            .live_station
            .as_ref()
            .is_some_and(|s| s.latest.health.source.is_some())
            || self.session.as_ref().is_some_and(|s| {
                s.verified.descriptor().source_development.is_some()
                    || s.verified.descriptor().system_source_development.is_some()
            });
        let motion_budget = if has_arrivals { budget / 2 } else { budget };
        if let Some(now) = self.clock().data_time_utc {
            let config = self.motion_envelope_config();
            if self
                .sites
                .len()
                .saturating_mul(if config.is_some() { 2 } else { 1 })
                <= capacity
            {
                output.extend(crate::site::motion::products(
                    &self.store,
                    &self.sites.sites(),
                    &self.producer,
                    now,
                    self.position_ns,
                    motion_budget,
                    config,
                )?);
            }
        }
        output.extend(
            self.nominal_site_arrivals_from(
                &self.store,
                None,
                true,
                budget.saturating_sub(motion_budget),
                capacity.saturating_sub(output.len()),
            )?
            .into_iter()
            .map(|p| (Operation::Upsert, p)),
        );
        Ok(output)
    }

    fn nominal_site_arrivals_from(
        &self,
        store: &ProductStore,
        live: Option<&crate::live_station::view::View>,
        available: bool,
        budget: usize,
        capacity: usize,
    ) -> Result<Vec<eew_protocol::ProductEnvelope>, BackendError> {
        if self.sites.len() > capacity {
            return Ok(Vec::new());
        }
        if let Some(view) = live.or_else(|| self.live_station.as_ref().map(|s| s.latest.as_ref())) {
            let Some(source) = view.health.source.as_ref() else {
                return Ok(Vec::new());
            };
            return crate::site::arrival::products(
                store,
                &self.sites.sites(),
                &self.producer,
                &crate::site::arrival::Context {
                    config: &source.config.source,
                    system_config: None,
                    mode: crate::site::arrival::Mode::Live {
                        clock: self.publication_clock.as_ref(),
                        configuration_sha256: &source.configuration_sha256,
                        available: available && self.live_site_reference_available(view),
                    },
                },
                budget,
            );
        }
        let Some(session) = self.session.as_ref() else {
            return Ok(Vec::new());
        };
        let descriptor = session.verified.descriptor();
        let Some(config) = descriptor.source_development.as_ref().or_else(|| {
            descriptor
                .system_source_development
                .as_ref()
                .map(|s| &s.source)
        }) else {
            return Ok(Vec::new());
        };
        let Some(now) = self.clock().data_time_utc else {
            return Ok(Vec::new());
        };
        crate::site::arrival::products(
            store,
            &self.sites.sites(),
            &self.producer,
            &crate::site::arrival::Context {
                config,
                system_config: descriptor.source_development.as_ref().and_then(|_| {
                    descriptor
                        .system_source_development
                        .as_ref()
                        .map(|s| &s.source)
                }),
                mode: crate::site::arrival::Mode::Replay {
                    now,
                    position: self.position_ns,
                    session_start: eew_domain::UtcTimestamp::from_unix_nanos(
                        descriptor.start_unix_nanos,
                    )
                    .map_err(|e| {
                        crate::site::SiteRegistryError::Projection {
                            reason: e.to_string(),
                        }
                    })?,
                },
            },
            budget,
        )
    }

    fn motion_envelope_config(&self) -> Option<&eew_products::motion_envelope::EnvelopeConfig> {
        self.session
            .as_ref()?
            .verified
            .descriptor()
            .station_motion_development
            .as_ref()?
            .motion_envelope_development
            .as_ref()
    }

    fn replay_duration_ns(&self) -> u64 {
        let input_duration = self
            .session
            .as_ref()
            .map_or(crate::scenario::DURATION_NS, |open| {
                let descriptor = open.verified.descriptor();
                u64::try_from(
                    descriptor
                        .end_exclusive_unix_nanos
                        .saturating_sub(descriptor.start_unix_nanos),
                )
                .unwrap_or(u64::MAX)
            });
        // A complete-window review can become available after the final raw
        // sample. This extends modeled playback, never the raw viewport span.
        self.archive_detections
            .iter()
            .filter(|s| s.post_event)
            .map(|s| s.at_ns)
            .max()
            .unwrap_or(input_duration)
            .max(input_duration)
    }

    fn catch_up(&mut self, after: Sequence) -> Result<Option<Delta>, String> {
        let (sequence, changes) = {
            let entries = self
                .store
                .journal()
                .entries_after(after)
                .map_err(|error| error.to_string())?;
            if entries.len() > self.limits.maximum_delta_changes as usize {
                return Err(format!(
                    "catch-up needs {} changes, over the {} change limit",
                    entries.len(),
                    self.limits.maximum_delta_changes
                ));
            }
            let sequence = entries.last().map_or(after, |entry| entry.sequence);
            let changes = entries
                .into_iter()
                .map(|entry| Change {
                    operation: entry.operation,
                    product: entry.product.clone(),
                })
                .collect::<Vec<_>>();
            (sequence, changes)
        };
        if changes.is_empty() {
            return Ok(None);
        }
        let message_id = self.next_message_id("catch-up");
        let delta = Delta {
            schema_version: DELTA_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id,
            generated_utc: self.origin,
            backend_publication: None,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            previous_sequence: after,
            sequence,
            clock: self.clock(),
            coalesced: false,
            coalesced_from_sequence: None,
            changes,
        };
        if self.lifecycle.is_some() || self.decisions.is_some() {
            let bytes = serde_json::to_vec(&delta).map_err(|error| error.to_string())?;
            if !bytes
                .len()
                .checked_add(lifecycle_view::PUBLICATION_RESERVE_BYTES)
                .is_some_and(|size| size as u64 <= self.limits.maximum_message_bytes)
            {
                return Err(
                    "catch-up exceeds the configured message byte limit; request a resnapshot"
                        .to_owned(),
                );
            }
        }
        Ok(Some(delta))
    }

    fn clock_delta(&mut self) -> Delta {
        let sequence = self.store.sequence();
        Delta {
            schema_version: DELTA_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: self.next_message_id("clock"),
            generated_utc: self.origin,
            backend_publication: None,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            previous_sequence: sequence,
            sequence,
            clock: self.clock(),
            coalesced: false,
            coalesced_from_sequence: None,
            changes: Vec::new(),
        }
    }

    fn with_clock_if_continuous(&mut self, delta: Option<Delta>) -> Option<Delta> {
        if self.pending_resnapshot {
            None
        } else {
            delta.or_else(|| Some(self.clock_delta()))
        }
    }

    /// The open session, when one has been verified.
    #[must_use]
    pub fn session(&self) -> Option<&OpenSession> {
        self.session.as_deref()
    }

    /// Verifies a session descriptor and reads what it references.
    ///
    /// Returns the delta that announced it. Failure is a string rather than an
    /// error type because it goes straight to a user: what they need is which
    /// file and what was wrong with it, not a variant to match on.
    fn open_session(
        &mut self,
        path: &Path,
        expected_descriptor_sha256: Option<Sha256Hex>,
    ) -> Result<Option<Delta>, String> {
        if self.reconstruction_file.is_some() && !path.is_absolute() {
            return Err(
                "development replay reconstruction requires an absolute descriptor path".to_owned(),
            );
        }
        let prepared = PreparedReplay::prepare_cancellable(
            &self.producer,
            path,
            expected_descriptor_sha256,
            &|| false,
        )?;
        self.activate_requested_replay(prepared, expected_descriptor_sha256)?;
        Ok(None)
    }

    /// Builds one bounded viewport from the open session.
    ///
    /// # Errors
    ///
    /// Returns the reason the viewport could not be built, for the client.
    pub fn viewport(
        &self,
        request: &crate::waveform::ViewportRequest,
    ) -> Result<crate::waveform::WaveformViewport, String> {
        if self.live_station.is_some() {
            return self.live_viewport(request).map(|(viewport, _)| viewport);
        }
        let Some(session) = &self.session else {
            return Err("no historical session is open".to_owned());
        };
        if request.representation != crate::waveform::Representation::RawCounts {
            return Err(format!(
                "{:?} is unavailable; this archive exposes admitted raw counts only",
                request.representation
            ));
        }
        let (session_start, session_end) =
            session.verified.span().map_err(|error| error.to_string())?;
        if request.start_utc < session_start || request.end_exclusive_utc > session_end {
            return Err("the requested viewport lies outside the verified session span".to_owned());
        }
        let runs = session.archive.runs_for(&request.canonical_source);
        if runs.is_empty() {
            // Named channels that hold nothing are refused by session
            // verification, so reaching here means the channel is not one this
            // session offers at all.
            return Err(format!(
                "the open session carries no samples for {}",
                request.canonical_source
            ));
        }
        crate::waveform::build_viewport(request, runs, None).map_err(|error| error.to_string())
    }

    fn live_viewport(
        &self,
        request: &crate::waveform::ViewportRequest,
    ) -> Result<
        (
            crate::waveform::WaveformViewport,
            Vec<eew_protocol::LineageReference>,
        ),
        String,
    > {
        self.live_waveform_history(&request.canonical_source)?
            .viewport(request)
    }

    /// Publishes one viewport as a product of its channel.
    ///
    /// Keep one current product per channel. Deliver each presentation cut
    /// directly; its bodies live in the separate bounded viewport reply cache.
    /// Retire preceding general catch-up whole, requiring a complete snapshot
    /// for a client that missed the cut. Scientific ledgers remain separate.
    fn publish_viewport(
        &mut self,
        request: &eew_protocol::WaveformViewportRequest,
    ) -> Result<Option<Delta>, String> {
        let internal = crate::waveform::ViewportRequest {
            canonical_source: request.canonical_source.clone(),
            representation: match request.representation {
                eew_protocol::WaveformRepresentation::RawCounts => {
                    crate::waveform::Representation::RawCounts
                }
                eew_protocol::WaveformRepresentation::PhysicalScaled => {
                    crate::waveform::Representation::PhysicalScaled
                }
                eew_protocol::WaveformRepresentation::ResponseCorrected => {
                    crate::waveform::Representation::ResponseCorrected
                }
            },
            start_utc: request.start_utc.utc(),
            end_exclusive_utc: request.end_utc.utc(),
            maximum_points: request.maximum_points,
            display_filter: request.display_filter.map(|filter| match filter {
                eew_protocol::WaveformDisplayFilter::BandPass2To5Hz => {
                    crate::waveform::DisplayFilter::BandPass2To5Hz
                }
                eew_protocol::WaveformDisplayFilter::ShortLongRatio2To5Hz => {
                    crate::waveform::DisplayFilter::ShortLongRatio2To5Hz
                }
            }),
        };
        let product_id = format!("viewport.{}", request.canonical_source);
        let revision = self
            .store
            .get(&identity(&product_id).map_err(|error| error.to_string())?)
            .map_or(1, |held| held.revision.get().saturating_add(1));
        let revision = eew_protocol::Revision::new(revision).map_err(|error| error.to_string())?;
        let envelope = if self.live_station.is_some() {
            let (viewport, lineage) = self.live_viewport(&internal)?;
            let reading = self
                .publication_clock
                .now()
                .map_err(|error| error.to_string())?;
            crate::scenario::viewport_envelope_with_lineage(
                &self.producer,
                ProtocolTimestamp::from_utc(reading.utc.utc()),
                &product_id,
                revision,
                &viewport,
                lineage,
            )
        } else {
            let viewport = self.viewport(&internal)?;
            crate::scenario::viewport_envelope(
                &self.producer,
                self.origin,
                &product_id,
                revision,
                &viewport,
            )
        }
        .map_err(|error| error.to_string())?;
        self.publish_viewport_cut(vec![(Operation::Upsert, envelope)])
            .map_err(|error| error.to_string())
    }

    /// Publishes a redacted diagnostic bundle.
    ///
    /// Redaction happens in `diagnostics`, by construction rather than by
    /// filtering here: a bundle assembled with private data and then cleaned
    /// is a bundle that was briefly wrong.
    fn publish_diagnostics(&mut self) -> Result<Option<Delta>, String> {
        let bundle = crate::diagnostics::bundle(self);
        let product_id = "diagnostic.bundle";
        let revision = self
            .store
            .get(&identity(product_id).map_err(|error| error.to_string())?)
            .map_or(1, |held| held.revision.get().saturating_add(1));
        let envelope = crate::scenario::diagnostic_envelope(
            &self.producer,
            self.origin,
            product_id,
            eew_protocol::Revision::new(revision).map_err(|error| error.to_string())?,
            &bundle,
        )
        .map_err(|error| error.to_string())?;
        self.publish(vec![(Operation::Upsert, envelope)])
            .map_err(|error| error.to_string())
    }

    fn reject(
        &mut self,
        command: &Command,
        category: ErrorCategory,
        message: &str,
        recoverability: Recoverability,
    ) -> CommandOutcome {
        let outcome = self.rejection(command, category, message, recoverability);
        self.remember(command, &outcome);
        outcome
    }

    fn reject_site(
        &mut self,
        command: &Command,
        reason: &crate::site::SiteRegistryError,
    ) -> CommandOutcome {
        use crate::site::SiteRegistryError;

        let category = match reason {
            SiteRegistryError::CapacityExhausted { .. } => ErrorCategory::ResourceExhausted,
            SiteRegistryError::NotFound { .. } => ErrorCategory::NotFound,
            SiteRegistryError::RevisionMismatch { .. }
            | SiteRegistryError::PersistenceNotConfigured
            | SiteRegistryError::Contract(_) => ErrorCategory::CommandRejected,
            SiteRegistryError::RecoveryRequired
            | SiteRegistryError::FileTooLarge { .. }
            | SiteRegistryError::SymbolicLinkRefused
            | SiteRegistryError::InvalidStoredRegistry { .. }
            | SiteRegistryError::Storage { .. } => ErrorCategory::StorageFailure,
            SiteRegistryError::ZeroCapacity
            | SiteRegistryError::CapacityAboveProtocolMaximum { .. }
            | SiteRegistryError::CapacityMismatch { .. }
            | SiteRegistryError::IdentityExhausted
            | SiteRegistryError::Projection { .. } => ErrorCategory::InternalFailure,
        };
        self.reject(
            command,
            category,
            &reason.to_string(),
            Recoverability::RetrySameConnection,
        )
    }

    fn rejection(
        &mut self,
        command: &Command,
        category: ErrorCategory,
        message: &str,
        recoverability: Recoverability,
    ) -> CommandOutcome {
        let message_id = self.next_message_id("result");
        let result = CommandResult {
            schema_version: eew_protocol::COMMAND_RESULT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id,
            generated_utc: self.origin,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            command_id: command.command_id.clone(),
            status: CommandStatus::Rejected,
            resulting_sequence: None,
            error: Some(TypedError {
                category,
                message: if message.chars().count() > 2048 {
                    format!(
                        "{} [truncated]",
                        message.chars().take(2048).collect::<String>()
                    )
                } else {
                    message.to_owned()
                },
                recoverability,
                details: None,
            }),
            artifact: None,
        };
        CommandOutcome {
            result,
            delta: None,
            snapshot: None,
        }
    }

    fn remember(&mut self, command: &Command, outcome: &CommandOutcome) {
        self.completed.remember(command, outcome);
    }

    fn completed_result(&mut self, command: &Command, sequence: Option<Sequence>) -> CommandResult {
        let message_id = self.next_message_id("result");
        CommandResult {
            schema_version: eew_protocol::COMMAND_RESULT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id,
            generated_utc: self.origin,
            service_instance_id: self.service_instance_id.clone(),
            stream_epoch: self.stream_epoch.clone(),
            command_id: command.command_id.clone(),
            status: CommandStatus::Completed,
            resulting_sequence: sequence,
            error: None,
            artifact: None,
        }
    }

    fn next_message_id(&mut self, kind: &str) -> eew_protocol::OpaqueId {
        self.message_counter = self.message_counter.saturating_add(1);
        let counter = self.message_counter;
        // Deterministic and bounded. Falls back to the kind alone only if the
        // counted form is somehow refused, which keeps message identity
        // present rather than absent.
        identity(&format!("message.{kind}.{counter}"))
            .or_else(|_| identity(kind))
            .unwrap_or_else(|_| self.service_instance_id.clone())
    }

    /// This backend instance's identity.
    #[must_use]
    pub const fn service_instance_id(&self) -> &eew_protocol::OpaqueId {
        &self.service_instance_id
    }

    /// This backend stream's current epoch.
    #[must_use]
    pub const fn stream_epoch(&self) -> &eew_protocol::OpaqueId {
        &self.stream_epoch
    }

    /// Admits one preflighted snapshot/delta to the local state-message writer.
    ///
    /// This is deliberately called by the session rather than by scientific
    /// publication: the reading identifies one exact framed-message attempt,
    /// not replay generation, product creation, or delivery.
    ///
    /// # Errors
    ///
    /// Returns [`BackendError`] when the injected clock fails, moves backwards
    /// in its process-monotonic domain, or creates contradictory evidence.
    pub(crate) fn begin_state_message_publication(
        &mut self,
    ) -> Result<BackendPublication, BackendError> {
        self.publication_gate.begin()
    }

    /// The producer identity every product carries.
    #[must_use]
    pub const fn producer(&self) -> &ProducerIdentity {
        &self.producer
    }
}

fn site_artifact(site_id: &eew_protocol::OpaqueId) -> CommandArtifact {
    CommandArtifact {
        kind: "monitored_site".to_owned(),
        id: site_id.clone(),
        sha256: None,
    }
}

pub(crate) fn same_command(left: &Command, right: &Command) -> bool {
    left.schema_version == right.schema_version
        && left.protocol_version == right.protocol_version
        && left.command_id == right.command_id
        && left.client_instance_id == right.client_instance_id
        && left.expected_service_instance_id == right.expected_service_instance_id
        && left.expected_stream_epoch == right.expected_stream_epoch
        && left.command_type == right.command_type
        && left.arguments == right.arguments
}

#[cfg(test)]
mod policy_replay_tests;
#[cfg(test)]
mod publication_tests;

mod publication;

#[cfg(test)]
mod tests {
    use super::{BackendService, CLOCK_UNCERTAINTY_NS, MAX_COMPLETED_COMMANDS, QUALIFICATION};
    use crate::{
        identity,
        scenario::DURATION_NS,
        test_support::{limits, origin, producer},
    };
    use eew_domain::MonotonicTimestamp;
    use eew_protocol::{
        BackendPublication, COMMAND_SCHEMA, ClientReducer, ClockRunState, Command,
        CommandArguments, CommandStatus, CommandType, DeleteMonitoredSite, Delta, ErrorCategory,
        LocationSource, MonitoredSiteDraft, PROTOCOL_VERSION, Rate, Recoverability,
        ReplaceMonitoredSite, Revision, Sequence, SitePersistencePolicy, SitePrivacyPolicy,
        Snapshot,
    };

    pub(super) fn service() -> BackendService {
        BackendService::new(
            "service.demo.1",
            "epoch.demo.1",
            producer(),
            origin(),
            limits(),
        )
        .expect("the bundled service opens")
    }

    #[tokio::test]
    async fn lifecycle_is_backend_owned_mode_gated_and_does_not_fabricate_products()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_core::{EventBirth, EventLifecycleCommand, ManualClock};
        use eew_domain::{ContentHash, DurationNanos, ServerReceiptTimestamp};
        let temp = tempfile::TempDir::new()?;
        let clock = std::sync::Arc::new(ManualClock::new(
            ServerReceiptTimestamp::new(origin().utc()),
            MonotonicTimestamp::from_nanos(10),
        ));
        let lifecycle = crate::lifecycle::BackendLifecycle::open_or_create(
            temp.path().join("lifecycle"),
            crate::lifecycle::tests::settings(),
            ContentHash::from_bytes([1; 32]),
            ContentHash::from_bytes([2; 32]),
            clock,
        )?;
        let mut service = service();
        service.attach_lifecycle(lifecycle)?;
        let products = service.snapshot().products;
        let birth = EventLifecycleCommand::Birth(EventBirth {
            evidence_refs: vec![ContentHash::from_bytes([5; 32])],
            lease: DurationNanos::from_nanos(100),
        });
        service.mode = eew_protocol::BackendMode::ArchiveReplay;
        assert!(matches!(
            service.submit_lifecycle(birth.clone()),
            Err(crate::lifecycle::BackendLifecycleError::ModeMismatch)
        ));
        service.mode = eew_protocol::BackendMode::OfflineDemo;
        service.submit_lifecycle(birth)?;
        let wait = async {
            loop {
                if service.poll_lifecycle()?.is_some() {
                    return Ok::<_, crate::BackendError>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), wait).await??;
        assert_eq!(service.lifecycle().ok_or("lifecycle")?.records().len(), 1);
        let current = service.snapshot().products;
        let scientific = |items: Vec<eew_protocol::ProductEnvelope>| {
            items
                .into_iter()
                .filter(|item| {
                    item.payload_schema_version != crate::lifecycle::LIFECYCLE_VIEW_SCHEMA
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(scientific(current), scientific(products));
        service.close_lifecycle().await?;
        assert!(service.lifecycle().is_none());
        Ok(())
    }

    #[tokio::test]
    async fn decisions_are_separately_owned_mode_gated_and_expire_without_event_mutation()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::BackendError;
        use crate::decision::{BackendDecision, BackendDecisionError, tests};
        use eew_core::{
            DecisionLifecycleState, EventBirth, EventLifecycleCommand, EventLifecycleState,
        };
        use eew_domain::DurationNanos;
        use eew_protocol::BackendMode;
        let temp = tempfile::TempDir::new()?;
        let manual = tests::clock(10)?;
        let mut service = service();
        let mut events = crate::lifecycle::BackendLifecycle::open_or_create(
            temp.path().join("events"),
            crate::lifecycle::tests::settings(),
            tests::digest(1),
            tests::digest(2),
            manual.clone(),
        )?;
        events.submit(EventLifecycleCommand::Birth(EventBirth {
            evidence_refs: vec![tests::digest(5)],
            lease: DurationNanos::from_nanos(1_000),
        }))?;
        let issued = crate::lifecycle::tests::completed(&mut events).await?;
        events.submit(EventLifecycleCommand::Transition {
            expected: issued.revisions[0].identity,
            state: EventLifecycleState::Active,
        })?;
        crate::lifecycle::tests::completed(&mut events).await?;
        service.attach_lifecycle(events)?;
        let event = service
            .lifecycle()
            .ok_or("events")?
            .records()
            .next()
            .ok_or("event")?
            .clone();
        let products = service.snapshot().products;
        let decisions = BackendDecision::open_or_create(
            temp.path().join("decisions"),
            tests::settings(),
            tests::digest(1),
            tests::digest(2),
            manual.clone(),
        )?;
        service.attach_decisions(decisions)?;
        service.submit_decision(tests::issue())?;
        assert_eq!(service.decisions().ok_or("decisions")?.records().len(), 0);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if service.drive_decisions()?.is_some() {
                    return Ok::<_, BackendDecisionError>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await??;
        let scientific = |items: Vec<eew_protocol::ProductEnvelope>| {
            items
                .into_iter()
                .filter(|item| item.payload_schema_version != crate::decision::DECISION_VIEW_SCHEMA)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            scientific(service.snapshot().products),
            scientific(products)
        );
        service.mode = BackendMode::ArchiveReplay;
        assert!(matches!(
            service.submit_decision(tests::issue()),
            Err(BackendDecisionError::ModeMismatch)
        ));
        manual.advance(DurationNanos::from_nanos(200))?;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                service.drive_lifecycle()?;
                if service.decisions().is_some_and(|owner| {
                    owner
                        .records()
                        .all(|record| record.state == DecisionLifecycleState::Expired)
                }) {
                    return Ok::<_, BackendError>(());
                }
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await??;
        assert_eq!(
            service.lifecycle().ok_or("events")?.records().next(),
            Some(&event)
        );
        assert_eq!(event.state, EventLifecycleState::Active);
        service.close_decisions().await?;
        assert!(service.decisions().is_none());
        service.close_lifecycle().await?;
        let manager = BackendDecision::open_or_create(
            temp.path().join("wrong-mode"),
            tests::settings(),
            tests::digest(1),
            tests::digest(2),
            tests::clock(10)?,
        )?;
        assert!(matches!(
            service.attach_decisions(manager),
            Err(BackendDecisionError::ModeMismatch)
        ));
        Ok(())
    }

    fn published_snapshot(mut draft: Snapshot) -> Snapshot {
        draft.backend_publication = Some(BackendPublication::host_unqualified(
            origin(),
            MonotonicTimestamp::from_nanos(0),
        ));
        draft
    }

    fn published_delta(mut draft: Delta) -> Delta {
        draft.backend_publication = Some(BackendPublication::host_unqualified(
            origin(),
            MonotonicTimestamp::from_nanos(0),
        ));
        draft
    }

    pub(super) fn command(
        id: &str,
        command_type: CommandType,
        arguments: CommandArguments,
    ) -> Command {
        Command {
            schema_version: COMMAND_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: identity(&format!("message.{id}")).expect("valid"),
            command_id: identity(id).expect("valid"),
            generated_utc: origin(),
            client_instance_id: identity("console.1").expect("valid"),
            expected_service_instance_id: identity("service.demo.1").expect("valid"),
            expected_stream_epoch: identity("epoch.demo.1").expect("valid"),
            command_type,
            arguments,
        }
    }

    pub(super) fn site_draft() -> MonitoredSiteDraft {
        MonitoredSiteDraft {
            label: "Private home".to_owned(),
            latitude_degrees: 35.123_456,
            longitude_degrees: -117.654_321,
            elevation_metres: Some(810.0),
            horizontal_uncertainty_metres: 25.0,
            location_source: LocationSource::MapClick,
            location_provider: None,
            acquired_utc: origin(),
            persistence: SitePersistencePolicy::SessionOnly,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: None,
        }
    }

    #[test]
    fn a_fresh_service_holds_the_state_at_position_zero_and_is_paused() {
        let mut service = service();
        assert_eq!(service.run_state(), ClockRunState::Paused);
        assert_eq!(service.position_ns(), 0);
        let snapshot = service.snapshot();
        assert!(
            snapshot.backend_publication.is_none(),
            "the IO-free backend exposes a draft; only the session writer stamps publication"
        );
        assert!(snapshot.products.iter().all(|product| {
            !serde_json::to_value(product)
                .expect("product serializes")
                .as_object()
                .is_some_and(|value| value.contains_key("backend_publication"))
        }));
        // The opening state is present without anything having been played.
        // Publishing it only on the first advance was a real defect: a
        // straight play-through skips position zero, so the service never said
        // it was serving and no station ever appeared.
        assert!(
            snapshot
                .products
                .iter()
                .any(|product| product.product_kind == eew_protocol::ProductKind::ServiceHealth),
            "the service says it is serving as soon as it is"
        );
        assert!(
            snapshot
                .products
                .iter()
                .filter(|product| product.product_kind
                    == eew_protocol::ProductKind::StationGroundMotion)
                .count()
                >= 8,
            "and the stations are part of the opening state"
        );
        assert_eq!(snapshot.qualification.as_deref(), Some(QUALIFICATION));
        assert_eq!(snapshot.clock.clock_uncertainty_ns, CLOCK_UNCERTAINTY_NS);
    }

    #[test]
    fn the_console_cannot_advance_time_only_ask_the_backend_to() {
        let mut service = service();
        service
            .handle(&command(
                "c.play",
                CommandType::Play,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(service.run_state(), ClockRunState::Running);
        // Running is a state, not motion. The position moves when the backend
        // advances it, and nothing a client sends moves it directly.
        assert_eq!(service.position_ns(), 0);

        let delta = service.advance_to(6_000_000_000).expect("advanced");
        assert!(
            delta.is_some(),
            "products fall due in the first six seconds"
        );
        assert_eq!(service.position_ns(), 6_000_000_000);
    }

    #[test]
    fn a_retried_command_is_answered_once_and_not_run_twice() {
        let mut service = service();
        let step = command(
            "c.step",
            CommandType::Step,
            CommandArguments {
                step_duration_ns: Some(2_000_000_000),
                ..CommandArguments::default()
            },
        );
        let first = service.handle(&step).expect("handled");
        let after_first = service.position_ns();
        assert_eq!(after_first, 2_000_000_000);

        // The same command id again, as a client would resend after a timeout.
        let repeat = service.handle(&step).expect("handled");
        assert_eq!(repeat.result.status, CommandStatus::Completed);
        assert_eq!(repeat, first, "a retry receives the same complete outcome");
        assert_eq!(
            service.position_ns(),
            after_first,
            "a resent step must not step again"
        );
    }

    #[test]
    fn stepping_does_not_stop_a_running_replay() {
        let mut service = service();
        service
            .handle(&command(
                "c.play",
                CommandType::Play,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(service.run_state(), ClockRunState::Running);

        // The console advances a running replay by stepping once per frame. A
        // step that paused would stop the replay after a single frame, which is
        // exactly what it looked like: the clock moved 0.07 s and stopped.
        service
            .handle(&command(
                "c.tick",
                CommandType::Step,
                CommandArguments {
                    step_duration_ns: Some(16_000_000),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(service.run_state(), ClockRunState::Running);
        assert_eq!(service.position_ns(), 16_000_000);
    }

    #[test]
    fn reaching_the_end_pauses_even_though_a_step_does_not() {
        let mut service = service();
        service
            .handle(&command(
                "c.play",
                CommandType::Play,
                CommandArguments::default(),
            ))
            .expect("handled");
        service
            .handle(&command(
                "c.tick",
                CommandType::Step,
                CommandArguments {
                    step_duration_ns: Some(DURATION_NS),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");

        // The replay ending is the backend's to know, and it says so rather
        // than leaving a console stepping past the end for ever.
        assert_eq!(service.position_ns(), DURATION_NS);
        assert_eq!(service.run_state(), ClockRunState::Paused);
    }

    #[test]
    fn reusing_a_command_id_for_different_content_is_rejected() {
        let mut service = service();
        let play = command("c.same", CommandType::Play, CommandArguments::default());
        let pause = command("c.same", CommandType::Pause, CommandArguments::default());
        assert_eq!(
            service.handle(&play).expect("handled").result.status,
            CommandStatus::Completed
        );
        let conflicting = service.handle(&pause).expect("handled");
        assert_eq!(conflicting.result.status, CommandStatus::Rejected);
        assert_eq!(
            conflicting.result.error.expect("reason").category,
            ErrorCategory::MalformedMessage
        );
        assert_eq!(service.run_state(), ClockRunState::Running);
    }

    #[test]
    fn completed_command_deduplication_is_bounded() {
        let mut service = service();
        for index in 0..=MAX_COMPLETED_COMMANDS {
            let command = command(
                &format!("c.pause.{index}"),
                CommandType::Pause,
                CommandArguments::default(),
            );
            service.handle(&command).expect("handled");
        }
        assert!(service.completed.len() <= MAX_COMPLETED_COMMANDS);
        assert_ne!(service.stream_epoch.as_str(), "epoch.demo.1");
        assert!(
            !service
                .completed
                .contains_key(&identity("c.pause.0").expect("valid"))
        );
    }

    #[test]
    fn catch_up_replays_retained_changes_without_mutating_the_journal() {
        let mut service = service();
        let opening = service.sequence();
        service.advance_to(DURATION_NS).expect("advanced");
        let final_sequence = service.sequence();

        let outcome = service
            .handle(&command(
                "c.catch-up",
                CommandType::RequestCatchUp,
                CommandArguments {
                    after_sequence: Some(opening),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        let delta = outcome.delta.expect("retained changes");
        assert_eq!(delta.previous_sequence, opening);
        assert_eq!(delta.sequence, final_sequence);
        assert_eq!(service.sequence(), final_sequence);
        assert!(!delta.changes.is_empty());
    }

    #[test]
    fn catch_up_outside_retention_requests_a_resnapshot() {
        let mut constrained = limits();
        constrained.journal_capacity = 2;
        let mut service = BackendService::new(
            "service.demo.1",
            "epoch.demo.1",
            producer(),
            origin(),
            constrained,
        )
        .expect("service");
        service.advance_to(DURATION_NS).expect("advanced");

        let outcome = service
            .handle(&command(
                "c.catch-up",
                CommandType::RequestCatchUp,
                CommandArguments {
                    after_sequence: Some(Sequence::ORIGIN),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
        let error = outcome.result.error.expect("typed recovery");
        assert_eq!(error.category, ErrorCategory::SequenceGap);
        assert_eq!(error.recoverability, Recoverability::RequestResnapshot);
    }

    #[test]
    fn a_command_for_a_different_backend_is_rejected_with_its_recovery() {
        let mut service = service();
        let mut stale = command("c.play", CommandType::Play, CommandArguments::default());
        stale.expected_service_instance_id = identity("service.other").expect("valid");
        let outcome = service.handle(&stale).expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
        let error = outcome
            .result
            .error
            .expect("a rejection carries its reason");
        assert_eq!(error.category, ErrorCategory::ServiceInstanceMismatch);

        let mut wrong_epoch = command("c.pause", CommandType::Pause, CommandArguments::default());
        wrong_epoch.expected_stream_epoch = identity("epoch.other").expect("valid");
        let outcome = service.handle(&wrong_epoch).expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
        assert_eq!(
            outcome.result.error.expect("reason").category,
            ErrorCategory::StreamEpochMismatch
        );
    }

    #[test]
    fn a_seek_without_a_position_is_rejected_rather_than_guessed() {
        let mut service = service();
        let outcome = service
            .handle(&command(
                "c.seek",
                CommandType::Seek,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
        assert_eq!(service.position_ns(), 0);
    }

    #[test]
    fn a_rate_must_be_positive() {
        let mut service = service();
        let outcome = service
            .handle(&command(
                "c.rate",
                CommandType::SetRate,
                CommandArguments {
                    rate: Some(Rate {
                        numerator: 0,
                        denominator: 1,
                    }),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);
        assert!(service.clock().rate.is_original());
    }

    #[test]
    fn site_selection_requires_an_existing_explicit_identity() {
        let mut service = service();
        let outcome = service
            .handle(&command(
                "c.select-site",
                CommandType::SelectSite,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Rejected);

        let missing = service
            .handle(&command(
                "c.select-missing-site",
                CommandType::SelectSite,
                CommandArguments {
                    site_id: Some(identity("site.local.999").expect("valid")),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(missing.result.status, CommandStatus::Rejected);
        assert_eq!(
            missing.result.error.expect("reason").category,
            ErrorCategory::NotFound
        );
    }

    #[test]
    fn site_create_replace_select_and_reconnect_use_one_coherent_projection() {
        let mut service = service();
        let created = service
            .handle(&command(
                "c.site.create",
                CommandType::CreateMonitoredSite,
                CommandArguments {
                    create_monitored_site: Some(site_draft()),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(created.result.status, CommandStatus::Completed);
        let site_id = created
            .result
            .artifact
            .as_ref()
            .expect("site artifact")
            .id
            .clone();
        let delta = created.delta.expect("site products published");
        assert_eq!(delta.changes.len(), 2);
        assert!(delta.changes.iter().any(|change| {
            change.product.product_kind == eew_protocol::ProductKind::MonitoredSiteState
        }));
        assert!(delta.changes.iter().any(|change| {
            change.product.product_kind == eew_protocol::ProductKind::SiteImpact
                && change.product.payload.get("value").is_none()
                && change.product.payload.get("arrival").is_none()
        }));

        let mut replacement = site_draft();
        replacement.label = "Private home updated".to_owned();
        replacement.horizontal_uncertainty_metres = 125.0;
        let replaced = service
            .handle(&command(
                "c.site.replace",
                CommandType::ReplaceMonitoredSite,
                CommandArguments {
                    replace_monitored_site: Some(ReplaceMonitoredSite {
                        site_id: site_id.clone(),
                        expected_revision: Revision::FIRST,
                        replacement,
                    }),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(replaced.result.status, CommandStatus::Completed);
        assert_eq!(
            service
                .site_registry()
                .get(&site_id)
                .expect("site")
                .revision
                .get(),
            2
        );
        assert_eq!(
            service
                .site_registry()
                .get(&site_id)
                .expect("site")
                .horizontal_uncertainty_metres,
            125.0
        );

        let selected = service
            .handle(&command(
                "c.site.select",
                CommandType::SelectSite,
                CommandArguments {
                    site_id: Some(site_id.clone()),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(selected.result.status, CommandStatus::Completed);
        assert!(selected.delta.is_none(), "selection is presentation state");

        let snapshot = published_snapshot(service.snapshot());
        let mut reconnect = ClientReducer::new(limits());
        reconnect
            .apply_snapshot(&snapshot)
            .expect("coherent reconnect");
        let site_state = reconnect.current_of_kind(eew_protocol::ProductKind::MonitoredSiteState);
        let impact = reconnect.current_of_kind(eew_protocol::ProductKind::SiteImpact);
        assert_eq!(site_state.len(), 1);
        assert_eq!(impact.len(), 1);
        assert_eq!(site_state[0].revision.get(), 2);
        assert_eq!(impact[0].revision.get(), 2);
    }

    #[test]
    fn nominal_site_reference_revises_rewinds_reconnects_and_is_deleted_with_private_site() {
        use eew_protocol::{BackendMode, Operation};
        let mut service = service();
        service.mode = BackendMode::ArchiveReplay;
        assert!(
            service
                .capabilities()
                .product_schema_versions
                .iter()
                .any(|s| s == eew_products::site_motion::SCHEMA)
        );
        service.archive_detections = crate::replay_schedule::retain(
            crate::site::motion::tests::authored_parents()
                .into_iter()
                .map(|envelope| crate::scenario::ScheduledProduct {
                    at_ns: 2_000_000_000,
                    operation: Operation::Upsert,
                    envelope,
                })
                .collect::<Vec<_>>(),
            &|| false,
        )
        .unwrap();
        service.seek_to(2_000_000_000).unwrap();
        let created = service
            .handle(&command(
                "c.nominal.create",
                CommandType::CreateMonitoredSite,
                CommandArguments {
                    create_monitored_site: Some(site_draft()),
                    ..CommandArguments::default()
                },
            ))
            .unwrap();
        let site_id = created.result.artifact.unwrap().id;
        assert_eq!(created.delta.unwrap().changes.len(), 3);
        let reference_id = identity(&format!("site-motion/{site_id}")).unwrap();
        let first = service.store.get(&reference_id).unwrap().clone();
        assert_eq!(first.revision.get(), 1);
        assert_eq!(first.payload["tracks"].as_array().unwrap().len(), 4);
        let before = service.sequence();
        assert!(service.publish(Vec::new()).unwrap().is_none());
        assert_eq!(service.sequence(), before);
        service.seek_to(10_000_000_000).unwrap();
        assert_eq!(service.store.get(&reference_id).unwrap().revision.get(), 2);
        service.seek_to(2_000_000_000).unwrap();
        assert_eq!(
            service.store.get(&reference_id).unwrap(),
            &first,
            "rebuild from original parents, no stale product cache"
        );
        let mut replacement = site_draft();
        replacement.latitude_degrees = 34.5;
        replacement.longitude_degrees = -117.5;
        let mut edit = command(
            "c.nominal.replace",
            CommandType::ReplaceMonitoredSite,
            CommandArguments {
                replace_monitored_site: Some(ReplaceMonitoredSite {
                    site_id: site_id.clone(),
                    expected_revision: Revision::FIRST,
                    replacement,
                }),
                ..CommandArguments::default()
            },
        );
        edit.expected_stream_epoch = service.stream_epoch.clone();
        assert_eq!(
            service.handle(&edit).unwrap().result.status,
            CommandStatus::Completed
        );
        let moved = service.store.get(&reference_id).unwrap();
        assert_eq!(moved.revision.get(), 2);
        assert_eq!(moved.payload["site_revision"], 2);
        assert_ne!(moved.payload["tracks"], first.payload["tracks"]);
        let snapshot = published_snapshot(service.snapshot());
        let mut reconnect = ClientReducer::new(limits());
        reconnect.apply_snapshot(&snapshot).unwrap();
        let mut deletion = command(
            "c.nominal.delete",
            CommandType::DeleteMonitoredSite,
            CommandArguments {
                delete_monitored_site: Some(eew_protocol::DeleteMonitoredSite {
                    site_id: site_id.clone(),
                    expected_revision: Revision::new(2).unwrap(),
                }),
                ..CommandArguments::default()
            },
        );
        deletion.expected_stream_epoch = service.stream_epoch.clone();
        let deleted = service.handle(&deletion).unwrap();
        assert!(deleted.snapshot.is_some());
        assert!(service.store.get(&reference_id).is_none());
        assert!(
            !serde_json::to_string(&service.snapshot())
                .unwrap()
                .contains(site_id.as_str())
        );
    }

    #[test]
    fn nominal_site_message_pressure_does_not_block_original_scientific_publication() {
        use eew_protocol::{BackendMode, Operation};
        let mut service = service();
        service.mode = BackendMode::ArchiveReplay;
        service.position_ns = 2_000_000_000;
        let site = service.sites.create(site_draft(), origin()).unwrap();
        service
            .publish(
                crate::site::site_product_envelopes(&site, &producer())
                    .unwrap()
                    .into(),
            )
            .unwrap();
        let mut parent = crate::site::motion::tests::authored_parents().remove(0);
        service.limits.maximum_delta_changes = 1;
        let delta = service
            .publish(vec![(Operation::Upsert, parent.clone())])
            .unwrap()
            .unwrap();
        assert_eq!(delta.changes.len(), 1);
        assert_eq!(delta.changes[0].product, parent);
        let reference_id = identity(&format!("site-motion/{}", site.site_id)).unwrap();
        assert_eq!(
            service.store.get(&reference_id).unwrap().payload["state"],
            "no_current_inputs"
        );
        service.limits.maximum_delta_changes = 1024;
        let recovered = service.publish(Vec::new()).unwrap().unwrap();
        assert_eq!(recovered.changes.len(), 1);
        assert_eq!(
            service.store.get(&reference_id).unwrap().payload["tracks"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        // Fill the incremental budget with several revisions of the same native
        // parent, without growing retained state. A budget sized for one parent
        // alone would already be too small to recover the existing snapshot.
        let previous_reference = service.store.get(&reference_id).unwrap().clone();
        let mut native_updates = Vec::new();
        for revision in 2..=5 {
            parent.revision = Revision::new(revision).unwrap();
            parent.payload["revision"] = serde_json::json!(revision);
            parent.payload["source"]["revision"] = serde_json::json!(revision);
            parent.payload["source"]["supersedes_revision"] = serde_json::json!(revision - 1);
            native_updates.push((Operation::Upsert, parent.clone()));
        }
        let native_bytes = native_updates
            .iter()
            .map(|(_, product)| serde_json::to_vec(product).unwrap().len())
            .sum::<usize>();
        service.limits.maximum_message_bytes = u64::try_from(native_bytes + 8192).unwrap();
        service.validate_snapshot_cut().unwrap();
        let delta = service.publish(native_updates.clone()).unwrap().unwrap();
        assert_eq!(delta.changes.len(), native_updates.len());
        for (change, (_, original)) in delta.changes.iter().zip(&native_updates) {
            assert_eq!(&change.product, original);
        }
        assert_eq!(service.store.get(&parent.product_id), Some(&parent));
        assert_eq!(service.store.get(&reference_id), Some(&previous_reference));
        service.validate_snapshot_cut().unwrap();
        assert!(
            u64::try_from(serde_json::to_vec(&delta).unwrap().len()).unwrap()
                <= service.limits.maximum_message_bytes
        );
    }

    #[test]
    fn stale_site_edit_is_rejected_without_changing_registry_or_products() {
        let mut service = service();
        let created = service
            .handle(&command(
                "c.site.create.stale",
                CommandType::CreateMonitoredSite,
                CommandArguments {
                    create_monitored_site: Some(site_draft()),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        let site_id = created.result.artifact.expect("artifact").id;
        let before_sequence = service.sequence();
        let before = service.site_registry().get(&site_id).cloned();
        let stale = service
            .handle(&command(
                "c.site.replace.stale",
                CommandType::ReplaceMonitoredSite,
                CommandArguments {
                    replace_monitored_site: Some(ReplaceMonitoredSite {
                        site_id: site_id.clone(),
                        expected_revision: Revision::new(2).expect("positive"),
                        replacement: site_draft(),
                    }),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(stale.result.status, CommandStatus::Rejected);
        assert_eq!(
            stale.result.error.expect("reason").category,
            ErrorCategory::CommandRejected
        );
        assert_eq!(service.sequence(), before_sequence);
        assert_eq!(service.site_registry().get(&site_id).cloned(), before);
    }

    #[test]
    fn site_deletion_rotates_stream_and_erases_live_coordinate_history() {
        let mut service = service();
        let created = service
            .handle(&command(
                "c.site.create.delete",
                CommandType::CreateMonitoredSite,
                CommandArguments {
                    create_monitored_site: Some(site_draft()),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        let site_id = created.result.artifact.expect("artifact").id;
        let prior_epoch = service.store().journal().stream_epoch().clone();
        let prior_wire = serde_json::to_string(&service.snapshot()).expect("snapshot serializes");
        assert!(prior_wire.contains("35.123456"));
        assert!(prior_wire.contains("Private home"));

        let deleted = service
            .handle(&command(
                "c.site.delete",
                CommandType::DeleteMonitoredSite,
                CommandArguments {
                    delete_monitored_site: Some(DeleteMonitoredSite {
                        site_id: site_id.clone(),
                        expected_revision: Revision::FIRST,
                    }),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");
        assert_eq!(deleted.result.status, CommandStatus::Completed);
        assert!(deleted.delta.is_none());
        let snapshot = deleted.snapshot.expect("privacy resnapshot");
        assert_ne!(snapshot.stream_epoch, prior_epoch);
        assert!(service.site_registry().get(&site_id).is_none());
        assert!(snapshot.products.iter().all(|product| !matches!(
            product.product_kind,
            eew_protocol::ProductKind::MonitoredSiteState | eew_protocol::ProductKind::SiteImpact
        )));

        let snapshot_wire = serde_json::to_string(&snapshot).expect("snapshot serializes");
        let journal_wire = service
            .store()
            .journal()
            .entries_after(Sequence::ORIGIN)
            .expect("new journal reachable")
            .into_iter()
            .map(|entry| serde_json::to_string(&entry.product).expect("product serializes"))
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in ["35.123456", "-117.654321", "Private home"] {
            assert!(!snapshot_wire.contains(forbidden));
            assert!(!journal_wire.contains(forbidden));
        }
    }

    #[test]
    fn exporting_diagnostics_publishes_a_redacted_bundle() {
        let mut service = service();
        service.advance_to(DURATION_NS).expect("advanced");
        let outcome = service
            .handle(&command(
                "c.diagnostics",
                CommandType::ExportDiagnostics,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(outcome.result.status, CommandStatus::Completed);

        let bundle = service
            .store()
            .products()
            .into_iter()
            .find(|product| product.product_kind == eew_protocol::ProductKind::DiagnosticEvent)
            .expect("the bundle is published as a product");
        assert_eq!(
            bundle.payload["redaction"].as_str(),
            Some(crate::diagnostics::REDACTION_STATEMENT)
        );
        // Exporting twice revises one bundle rather than accumulating them: a
        // user pressing the button repeatedly must not grow the journal without
        // bound.
        service
            .handle(&command(
                "c.diagnostics.2",
                CommandType::ExportDiagnostics,
                CommandArguments::default(),
            ))
            .expect("handled");
        assert_eq!(
            service
                .store()
                .products()
                .into_iter()
                .filter(|product| product.product_kind
                    == eew_protocol::ProductKind::DiagnosticEvent)
                .count(),
            1
        );
    }

    #[test]
    fn replaying_the_scenario_ends_paused_at_its_duration() {
        let mut service = service();
        service
            .handle(&command(
                "c.play",
                CommandType::Play,
                CommandArguments::default(),
            ))
            .expect("handled");
        service
            .advance_to(DURATION_NS + 10_000_000_000)
            .expect("advanced");
        assert_eq!(service.position_ns(), DURATION_NS);
        // The backend says the scenario is over. A console inferring it from
        // the position would be computing scientific time.
        assert_eq!(service.run_state(), ClockRunState::Paused);
    }

    #[test]
    fn a_snapshot_plus_its_deltas_equals_a_fresh_final_snapshot() {
        let mut streamed = service();
        let mut reducer = ClientReducer::new(limits());
        // Connect first, then follow: the ordering a real client sees.
        reducer
            .apply_snapshot(&published_snapshot(streamed.snapshot()))
            .expect("coherent");
        let mut at = 0_u64;
        while at < DURATION_NS {
            at += 1_000_000_000;
            if let Some(delta) = streamed.advance_to(at).expect("advanced") {
                reducer
                    .apply_delta(&published_delta(delta))
                    .expect("ordered");
            }
        }

        // A second service run straight to the end, snapshotted once. The two
        // must agree: that equivalence is what makes catching up by delta
        // interchangeable with resnapshotting.
        let mut whole = service();
        whole.advance_to(DURATION_NS).expect("advanced");
        let final_snapshot = whole.snapshot();

        assert_eq!(reducer.applied_sequence(), final_snapshot.sequence);
        let mut followed = reducer.products();
        followed.sort_by(|left, right| left.product_id.cmp(&right.product_id));
        let mut direct: Vec<_> = final_snapshot.products.iter().collect();
        direct.sort_by(|left, right| left.product_id.cmp(&right.product_id));
        assert_eq!(followed.len(), direct.len());
        for (left, right) in followed.iter().zip(direct) {
            assert_eq!(*left, right);
        }
    }

    #[test]
    fn a_backwards_seek_starts_a_new_coherent_stream_without_future_products() {
        let mut service = service();
        service.advance_to(DURATION_NS).expect("advanced");
        let epoch_at_end = service.store().journal().stream_epoch().clone();

        let outcome = service
            .handle(&command(
                "c.rewind",
                CommandType::Seek,
                CommandArguments {
                    seek_position_ns: Some(0),
                    ..CommandArguments::default()
                },
            ))
            .expect("handled");

        assert_eq!(service.position_ns(), 0);
        assert!(outcome.delta.is_none());
        let snapshot = outcome.snapshot.expect("a discontinuity resnapshots");
        assert_ne!(snapshot.stream_epoch, epoch_at_end);
        assert!(
            snapshot
                .products
                .iter()
                .all(|product| product.product_kind != eew_protocol::ProductKind::SourceRevision),
            "a product scheduled in the future must not survive a rewind"
        );
        assert_eq!(snapshot.sequence, service.sequence());
    }
}
