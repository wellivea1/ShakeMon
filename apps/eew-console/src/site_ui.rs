//! Client-local monitored-site editing and inspection.
//!
//! A draft stays here until an explicit button creates or replaces backend
//! configuration. A map click may fill the draft, but it never issues a command
//! and never estimates site shaking. Saved identities, revisions, and the
//! unavailable-impact statement always come back through typed backend products.

mod detail;
mod watch;

use eew_products::site::SiteImpactUnavailableReason;
use eew_protocol::{
    CommandStatus, DeleteMonitoredSite, LocationSource, MonitoredSite, MonitoredSiteDraft,
    OpaqueId, ProtocolTimestamp, ReplaceMonitoredSite, Revision, SitePersistencePolicy,
    SitePrivacyPolicy,
};
use eew_viz::tokens::{neutral, status};
use egui::{FontFamily, FontId, RichText, Ui};

use crate::{
    client::{BackendClient, BackendView, Request},
    projection::Projected,
    theme::{Tone, chip, paint},
};

/// Coordinate precision exposed by the editor controls.
const DISPLAY_COORDINATE_RESOLUTION_DEGREES: f64 = 0.000_001;
/// Half one displayed unit, with a small allowance for binary round-trip noise.
const DISPLAY_COORDINATE_ROUND_TRIP_TOLERANCE_DEGREES: f64 =
    DISPLAY_COORDINATE_RESOLUTION_DEGREES * 0.500_001;

/// Client-local state for the bounded GIS-2 site workflow.
#[derive(Default)]
pub struct State {
    service_instance_id: Option<String>,
    selected_site_id: Option<OpaqueId>,
    detail_tab: detail::Tab,
    editor: Option<Editor>,
    map_pick_armed: bool,
    delete_confirmation: Option<(OpaqueId, Revision)>,
    pending: Option<Pending>,
    notice: Option<Notice>,
    observe_arrivals: bool,
    rendered_arrival: Option<VisibleArrival>,
    source_policy_time: crate::client::SitePublicationGuard,
    watch_site: watch::Preference,
}

/// Identity of one numeric reference actually visible in the Sites viewport.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub(crate) struct VisibleArrival {
    pub site_id: OpaqueId,
    pub site_revision: Revision,
    pub product_id: OpaqueId,
    pub product_revision: Revision,
    pub original_source: eew_products::site_arrival::OriginalParent,
    pub p_sensitivity_s: [f64; 3],
    pub s_sensitivity_s: [f64; 3],
}

#[derive(Clone, Debug)]
struct Pending {
    command_id: OpaqueId,
    kind: PendingKind,
}

#[derive(Clone, Debug)]
enum PendingKind {
    Create,
    Replace(OpaqueId),
    Delete(OpaqueId),
    Select(OpaqueId),
}

#[derive(Clone, Debug)]
struct Notice {
    text: String,
    error: bool,
}

/// One outbound action chosen through a named, explicit control.
pub struct Outbound {
    request: Request,
    pending: PendingKind,
}

#[derive(Clone, Debug)]
struct Editor {
    mode: EditorMode,
    label: String,
    latitude_degrees: f64,
    longitude_degrees: f64,
    location_set: bool,
    elevation_enabled: bool,
    elevation_metres: f64,
    horizontal_uncertainty_metres: f64,
    location_source: LocationSource,
    acquired_utc: Option<ProtocolTimestamp>,
    persistence: SitePersistencePolicy,
    active: bool,
    local_decision_profile_id: Option<OpaqueId>,
}

#[derive(Clone, Debug)]
enum EditorMode {
    Create,
    Replace {
        site_id: OpaqueId,
        base_revision: Revision,
    },
}

impl Editor {
    fn new() -> Self {
        Self {
            mode: EditorMode::Create,
            label: String::new(),
            latitude_degrees: 0.0,
            longitude_degrees: 0.0,
            location_set: false,
            elevation_enabled: false,
            elevation_metres: 0.0,
            horizontal_uncertainty_metres: 0.0,
            location_source: LocationSource::Manual,
            acquired_utc: None,
            persistence: SitePersistencePolicy::SessionOnly,
            active: true,
            local_decision_profile_id: None,
        }
    }

    fn from_site(site: &MonitoredSite) -> Self {
        Self {
            mode: EditorMode::Replace {
                site_id: site.site_id.clone(),
                base_revision: site.revision,
            },
            label: site.label.clone(),
            latitude_degrees: site.latitude_degrees,
            longitude_degrees: site.longitude_degrees,
            location_set: true,
            elevation_enabled: site.elevation_metres.is_some(),
            elevation_metres: site.elevation_metres.unwrap_or_default(),
            horizontal_uncertainty_metres: site.horizontal_uncertainty_metres,
            location_source: site.location_source,
            acquired_utc: Some(site.acquired_utc),
            persistence: site.persistence,
            active: site.active,
            local_decision_profile_id: site.local_decision_profile_id.clone(),
        }
    }

    fn draft(&self) -> Result<MonitoredSiteDraft, String> {
        if !self.location_set {
            return Err("enter coordinates or use one explicit map click".to_owned());
        }
        let acquired_utc = self
            .acquired_utc
            .ok_or_else(|| "the location acquisition time is unavailable".to_owned())?;
        let draft = MonitoredSiteDraft {
            label: self.label.clone(),
            latitude_degrees: self.latitude_degrees,
            longitude_degrees: self.longitude_degrees,
            elevation_metres: self.elevation_enabled.then_some(self.elevation_metres),
            horizontal_uncertainty_metres: self.horizontal_uncertainty_metres,
            location_source: self.location_source,
            location_provider: None,
            acquired_utc,
            persistence: self.persistence,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: self.active,
            local_decision_profile_id: self.local_decision_profile_id.clone(),
        };
        draft
            .validate_current_command()
            .map_err(|error| error.to_string())?;
        Ok(draft)
    }

    fn stale(&self, projected: &Projected) -> bool {
        let EditorMode::Replace {
            site_id,
            base_revision,
        } = &self.mode
        else {
            return false;
        };
        projected
            .site(site_id)
            .is_none_or(|current| current.payload.revision != *base_revision)
    }

    fn set_map_location(
        &mut self,
        latitude_degrees: f64,
        longitude_degrees: f64,
        acquired_utc: ProtocolTimestamp,
    ) {
        self.latitude_degrees = latitude_degrees;
        self.longitude_degrees = longitude_degrees;
        self.location_set = true;
        self.location_source = LocationSource::MapClick;
        self.acquired_utc = Some(acquired_utc);
    }

    fn mark_manual_location(&mut self, acquired_utc: Option<ProtocolTimestamp>) {
        self.location_set = true;
        self.location_source = LocationSource::Manual;
        if let Some(acquired_utc) = acquired_utc {
            self.acquired_utc = Some(acquired_utc);
        }
    }

    fn reconcile_coordinate_edit(
        &mut self,
        latitude_before: f64,
        longitude_before: f64,
        changed: bool,
        acquired_utc: Option<ProtocolTimestamp>,
    ) {
        if !changed {
            return;
        }
        let latitude_delta = (self.latitude_degrees - latitude_before).abs();
        let longitude_delta = (self.longitude_degrees - longitude_before).abs();
        if latitude_delta <= DISPLAY_COORDINATE_ROUND_TRIP_TOLERANCE_DEGREES
            && longitude_delta <= DISPLAY_COORDINATE_ROUND_TRIP_TOLERANCE_DEGREES
        {
            // `DragValue` commits its fixed-decimal text when it loses focus.
            // Restoring a sub-display-unit round trip prevents focus traversal
            // from quantizing a map pick and falsely relabelling it as manual.
            self.latitude_degrees = latitude_before;
            self.longitude_degrees = longitude_before;
            return;
        }
        self.mark_manual_location(acquired_utc);
    }
}

impl State {
    pub(crate) fn with_watch_preference(path: Option<std::path::PathBuf>) -> Self {
        Self {
            watch_site: watch::Preference::load(path),
            ..Self::default()
        }
    }

    pub(crate) fn configured_watch_site<'a>(
        &self,
        projected: &'a Projected,
        backend: &BackendView,
    ) -> Result<&'a MonitoredSite, &'static str> {
        let target = watch::Target::current(projected, backend)
            .ok_or("The alert service has not confirmed a saved location it can monitor.")?;
        if self
            .watch_site
            .saved
            .as_ref()
            .is_some_and(|saved| saved != &target)
        {
            return Err("The saved location or alert settings changed. Review them in Sites.");
        }
        projected
            .site(&target.site)
            .map(|site| &site.payload)
            .ok_or("The alert service has not confirmed a saved location it can monitor.")
    }

    pub(crate) fn can_remember_watch_site(&self) -> bool {
        self.watch_site.enabled()
    }

    pub(crate) fn watch_preference_error(&self) -> Option<&'static str> {
        self.watch_site.error
    }

    pub(crate) fn remember_configured_watch(
        &mut self,
        projected: &Projected,
        backend: &BackendView,
    ) -> bool {
        let Some(target) = watch::Target::current(projected, backend) else {
            return false;
        };
        if let Some(saved) = self.watch_site.saved.as_ref() {
            return saved == &target;
        }
        self.watch_site.remember(target.clone());
        self.watch_site.saved.as_ref() == Some(&target)
    }

    /// A remembered target applies only to the exact current observed policy.
    /// Archive and explicit diagnostic selections remain session-local.
    pub(crate) fn watch_site_id(
        &self,
        projected: &Projected,
        backend: &BackendView,
    ) -> Option<&OpaqueId> {
        if backend.mode == Some(eew_protocol::BackendMode::LiveShadow)
            && let Some(saved) = &self.watch_site.saved
        {
            return (watch::Target::current(projected, backend).as_ref() == Some(saved))
                .then_some(&saved.site);
        }
        self.selected_site_id()
    }

    /// Current presentation-only selected site identity.
    #[must_use]
    pub fn selected_site_id(&self) -> Option<&OpaqueId> {
        self.selected_site_id.as_ref()
    }

    fn select_site(&mut self, site_id: OpaqueId) {
        if self.selected_site_id.as_ref() != Some(&site_id)
            && self.detail_tab == detail::Tab::Details
        {
            self.detail_tab = detail::Tab::Overview;
        }
        self.selected_site_id = Some(site_id);
    }

    /// Presentation-only selection for bounded native screenshot review. The
    /// site must already be in the original backend cut; this never saves a
    /// draft, changes a site revision, or creates a scientific reference.
    pub(crate) fn select_for_capture(
        &mut self,
        projected: &Projected,
        id: &str,
        tab: &str,
        observe_arrivals: bool,
    ) {
        self.observe_arrivals = observe_arrivals;
        self.selected_site_id = projected
            .sites()
            .iter()
            .find(|site| site.payload.site_id.as_str() == id)
            .map(|site| site.payload.site_id.clone());
        if let Some(tab) = detail::Tab::all()
            .into_iter()
            .find(|t| t.label().eq_ignore_ascii_case(tab))
        {
            self.detail_tab = tab;
        }
    }

    pub(crate) fn take_rendered_arrival(&mut self) -> Option<VisibleArrival> {
        self.rendered_arrival.take()
    }

    /// Whether the next eligible map click should fill the local draft.
    #[must_use]
    pub const fn map_pick_armed(&self) -> bool {
        self.map_pick_armed
    }

    /// Saves a complete draft chosen in "Your location" through the same
    /// bounded command path as the Sites editor.
    pub(crate) fn create_site(&mut self, draft: MonitoredSiteDraft, client: &BackendClient) {
        self.dispatch(
            Outbound {
                request: Request::CreateMonitoredSite(draft),
                pending: PendingKind::Create,
            },
            client,
        );
    }

    /// Replaces the saved location at its current revision.
    pub(crate) fn replace_site(
        &mut self,
        site: &MonitoredSite,
        replacement: MonitoredSiteDraft,
        client: &BackendClient,
    ) {
        self.dispatch(
            Outbound {
                request: Request::ReplaceMonitoredSite(ReplaceMonitoredSite {
                    site_id: site.site_id.clone(),
                    expected_revision: site.revision,
                    replacement,
                }),
                pending: PendingKind::Replace(site.site_id.clone()),
            },
            client,
        );
    }

    /// Deletes the saved location at its current revision.
    pub(crate) fn delete_site(&mut self, site: &MonitoredSite, client: &BackendClient) {
        self.dispatch(
            Outbound {
                request: Request::DeleteMonitoredSite(DeleteMonitoredSite {
                    site_id: site.site_id.clone(),
                    expected_revision: site.revision,
                }),
                pending: PendingKind::Delete(site.site_id.clone()),
            },
            client,
        );
    }

    /// The latest local site-command outcome and whether it was an error.
    pub(crate) fn latest_notice(&self) -> Option<(&str, bool)> {
        self.notice
            .as_ref()
            .map(|notice| (notice.text.as_str(), notice.error))
    }

    /// Whether a site command is still awaiting the backend.
    pub(crate) const fn command_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Applies one map coordinate to the local draft without issuing a command.
    pub fn accept_map_pick(
        &mut self,
        latitude_degrees: f64,
        longitude_degrees: f64,
        acquired_utc: Result<ProtocolTimestamp, String>,
    ) -> bool {
        if !self.map_pick_armed {
            return false;
        }
        self.map_pick_armed = false;
        let Some(editor) = self.editor.as_mut() else {
            return false;
        };
        let acquired_utc = match acquired_utc {
            Ok(value) => value,
            Err(error) => {
                self.notice = Some(Notice {
                    text: error,
                    error: true,
                });
                return false;
            }
        };
        editor.set_map_location(latitude_degrees, longitude_degrees, acquired_utc);
        self.notice = Some(Notice {
            text: "Map coordinate copied into the local draft; nothing has been saved.".to_owned(),
            error: false,
        });
        true
    }

    /// Selects a current site from its map marker and verifies it with the backend.
    pub fn select_from_map(
        &mut self,
        site_id: OpaqueId,
        backend_current: bool,
        client: &BackendClient,
    ) {
        self.select_site(site_id.clone());
        if !backend_current {
            self.notice = Some(Notice {
                text:
                    "This location is selected. ShakeMon will check it when the service reconnects."
                        .to_owned(),
                error: true,
            });
            return;
        }
        self.dispatch(
            Outbound {
                request: Request::SelectSite(site_id.clone()),
                pending: PendingKind::Select(site_id),
            },
            client,
        );
    }

    /// Reconciles local workflow state with typed products and bounded answers.
    pub fn reconcile(&mut self, projected: &Projected, backend: &BackendView) {
        if backend.connection.is_current()
            && let Some(id) = &backend.service_instance_id
            && self.service_instance_id.as_ref() != Some(id)
            && self.service_instance_id.replace(id.clone()).is_some()
        {
            // Site IDs are allocated within a daemon's registry. An independent
            // registry can use the same ID and revision for a different site.
            self.selected_site_id = None;
            self.pending = None;
            self.delete_confirmation = None;
            self.notice = None;
            if self
                .editor
                .as_ref()
                .is_some_and(|editor| matches!(editor.mode, EditorMode::Replace { .. }))
            {
                self.editor = None;
                self.map_pick_armed = false;
            }
        }

        if let Some(pending) = self.pending.clone()
            && let Some(result) = backend.command_result(&pending.command_id).cloned()
        {
            if self.finish_pending(pending.kind, &result) {
                self.pending = None;
            }
        } else if self.pending.is_some()
            && !backend.connection.is_current()
            && backend.pending_commands == 0
        {
            self.pending = None;
            self.notice = Some(Notice {
                text: "The site command was interrupted; the draft was kept. Verify current state before retrying."
                    .to_owned(),
                error: true,
            });
        }

        if self
            .selected_site_id
            .as_ref()
            .is_some_and(|site_id| projected.site(site_id).is_none())
        {
            self.selected_site_id = None;
        }
        if backend.connection.is_current()
            && self.editor.as_ref().is_some_and(|editor| {
                matches!(
                    &editor.mode,
                    EditorMode::Replace { site_id, .. } if projected.site(site_id).is_none()
                )
            })
        {
            self.editor = None;
            self.map_pick_armed = false;
            self.notice = Some(Notice {
                text: "The edited site is no longer in the current private snapshot; its local edit draft was cleared."
                    .to_owned(),
                error: false,
            });
        }
        if self.editor.is_none() {
            self.map_pick_armed = false;
        }
        if self
            .delete_confirmation
            .as_ref()
            .is_some_and(|(site_id, revision)| {
                projected
                    .site(site_id)
                    .is_none_or(|site| site.payload.revision != *revision)
            })
        {
            self.delete_confirmation = None;
        }
    }

    /// Returns whether the answer is terminal for the pending workflow.
    fn finish_pending(&mut self, kind: PendingKind, result: &eew_protocol::CommandResult) -> bool {
        let failure = matches!(
            result.status,
            CommandStatus::Rejected | CommandStatus::Failed | CommandStatus::Superseded
        );
        if failure {
            if let PendingKind::Select(site_id) = &kind
                && self.selected_site_id.as_ref() == Some(site_id)
            {
                self.selected_site_id = None;
            }
            self.notice = Some(Notice {
                text: result.error.as_ref().map_or_else(
                    || "The backend did not complete the site command.".to_owned(),
                    |error| error.message.clone(),
                ),
                error: true,
            });
            return true;
        }
        if !matches!(result.status, CommandStatus::Completed) {
            return false;
        }

        let expected_id = match &kind {
            PendingKind::Create => None,
            PendingKind::Replace(id) | PendingKind::Delete(id) | PendingKind::Select(id) => {
                Some(id)
            }
        };
        let artifact = result
            .artifact
            .as_ref()
            .filter(|artifact| artifact.kind == "monitored_site")
            .filter(|artifact| expected_id.is_none_or(|expected| artifact.id == *expected));
        let Some(artifact) = artifact else {
            if let PendingKind::Select(site_id) = &kind
                && self.selected_site_id.as_ref() == Some(site_id)
            {
                self.selected_site_id = None;
            }
            self.notice = Some(Notice {
                text: "The backend completed the site command without the expected site identity."
                    .to_owned(),
                error: true,
            });
            return true;
        };

        match kind {
            PendingKind::Create => {
                self.selected_site_id = Some(artifact.id.clone());
                self.editor = None;
                self.map_pick_armed = false;
                self.notice = Some(Notice {
                    text: "Monitored site created from the explicit draft.".to_owned(),
                    error: false,
                });
            }
            PendingKind::Replace(site_id) => {
                self.selected_site_id = Some(site_id);
                self.editor = None;
                self.map_pick_armed = false;
                self.notice = Some(Notice {
                    text: "Monitored-site replacement completed.".to_owned(),
                    error: false,
                });
            }
            PendingKind::Delete(site_id) => {
                if self.selected_site_id.as_ref() == Some(&site_id) {
                    self.selected_site_id = None;
                }
                self.editor = None;
                self.map_pick_armed = false;
                self.delete_confirmation = None;
                self.notice = Some(Notice {
                    text: "Site deleted; the backend replaced the private stream snapshot."
                        .to_owned(),
                    error: false,
                });
            }
            PendingKind::Select(site_id) => {
                self.selected_site_id = Some(site_id);
            }
        }
        true
    }

    /// Sends one explicit action through the bounded local client queue.
    pub fn dispatch(&mut self, outbound: Outbound, client: &BackendClient) {
        if self.pending.is_some() {
            self.notice = Some(Notice {
                text: "Wait for the current site command before issuing another.".to_owned(),
                error: true,
            });
            return;
        }
        let pending_kind = outbound.pending;
        if let PendingKind::Select(site_id) = &pending_kind {
            self.selected_site_id = Some(site_id.clone());
        }
        match client.request(outbound.request) {
            Some(command_id) => {
                self.pending = Some(Pending {
                    command_id,
                    kind: pending_kind,
                });
            }
            None => {
                self.notice = Some(Notice {
                    text: "The bounded backend request queue did not accept the site command."
                        .to_owned(),
                    error: true,
                });
            }
        }
    }
}

/// Renders the private-site tab and returns at most one explicit backend action.
pub fn panel(
    ui: &mut Ui,
    state: &mut State,
    projected: &Projected,
    backend: &BackendView,
    now: Result<ProtocolTimestamp, String>,
) -> Option<Outbound> {
    private_header(ui, state);
    let outbound = site_list(ui, state, projected, backend.connection.is_current(), None);
    selected_detail(ui, state, projected, backend, now).or(outbound)
}

/// Dedicated Sites workspace: the same workflow, with a bounded catalogue and
/// a readable detail width. The narrow map inspector retains its stacked view.
pub fn workspace(
    ui: &mut Ui,
    state: &mut State,
    projected: &Projected,
    backend: &BackendView,
    now: Result<ProtocolTimestamp, String>,
) -> Option<Outbound> {
    state.rendered_arrival = None;
    private_header(ui, state);
    watch_preference(ui, state, projected, backend);
    if ui.available_width() < 720. {
        let selected = crate::theme::tabs(ui, "site narrow view", &["Locations", "Assessment"]);
        let destination = ui.make_persistent_id("site narrow view");
        return egui::ScrollArea::vertical()
            .id_salt(("compact site content", selected))
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if selected == 0 {
                    site_list(
                        ui,
                        state,
                        projected,
                        backend.connection.is_current(),
                        Some(destination),
                    )
                } else {
                    selected_detail(ui, state, projected, backend, now)
                }
            })
            .inner;
    }
    let mut outbound = None;
    egui::SidePanel::left("locations dock")
        .default_width(230.)
        .width_range(160.0..=345.)
        .resizable(true)
        .show_inside(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt("site choices")
                .show(ui, |ui| {
                    outbound =
                        site_list(ui, state, projected, backend.connection.is_current(), None);
                });
        });
    egui::CentralPanel::default().show_inside(ui, |ui| {
        egui::ScrollArea::vertical()
            .id_salt("site assessment")
            .show(ui, |ui| {
                outbound = selected_detail(ui, state, projected, backend, now).or(outbound.take());
            });
    });
    outbound
}

fn watch_preference(ui: &mut Ui, state: &mut State, projected: &Projected, backend: &BackendView) {
    if !state.watch_site.enabled() {
        return;
    }
    let current = watch::Target::current(projected, backend);
    if let Some(saved) = &state.watch_site.saved {
        small(
            ui,
            if current.as_ref() == Some(saved) {
                "Personal Watch will use the remembered site."
            } else {
                "The remembered Personal Watch site or policy is unavailable."
            },
        );
    }
    if let Some(error) = state.watch_site.error {
        small(ui, error);
    }
    ui.horizontal_wrapped(|ui| {
        if let Some(target) = current.filter(|target| {
            state.selected_site_id.as_ref() == Some(&target.site)
                && state.watch_site.saved.as_ref() != Some(target)
        }) && ui.button("Remember for Personal Watch").clicked()
        {
            state.watch_site.remember(target);
        }
        if (state.watch_site.saved.is_some() || state.watch_site.error.is_some())
            && ui.button("Forget Personal Watch site").clicked()
        {
            state.watch_site.forget();
        }
    });
}

fn private_header(ui: &mut Ui, state: &State) {
    heading(ui, "Private monitored sites");
    ui.label(
        RichText::new("Local exact location · private")
            .size(10.0)
            .color(paint(status::WARN)),
    );
    small(
        ui,
        "Drafts are not saved automatically. Open Details for exact coordinates.",
    );
    ui.add_space(6.0);

    if let Some(notice) = &state.notice {
        ui.label(
            RichText::new(&notice.text)
                .size(11.0)
                .color(paint(if notice.error {
                    status::FAIL
                } else {
                    status::OK
                })),
        );
        ui.add_space(5.0);
    }
    if state.pending.is_some() {
        chip(ui, "site command pending", Tone::Warn);
        ui.add_space(5.0);
    }
}

fn site_list(
    ui: &mut Ui,
    state: &mut State,
    projected: &Projected,
    backend_current: bool,
    assessment: Option<egui::Id>,
) -> Option<Outbound> {
    let mut outbound = None;
    ui.vertical(|ui| {
        ui.label(
            RichText::new(format!(
                "{} saved · {} impact statement(s)",
                projected.sites().len(),
                projected.site_impacts().len()
            ))
            .size(11.0)
            .color(paint(neutral::TEXT_SECONDARY)),
        );
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    state.editor.is_none() && state.pending.is_none(),
                    egui::Button::new("New site"),
                )
                .on_hover_text("Start a client-local draft; this does not save a location")
                .clicked()
            {
                state.editor = Some(Editor::new());
                if let Some(id) = assessment {
                    ui.data_mut(|data| data.insert_temp(id, 1usize));
                }
                state.delete_confirmation = None;
                state.notice = None;
            }
        });
    });
    ui.add_space(4.0);

    if projected.sites().is_empty() {
        small(ui, "No monitored site has been published by the backend.");
    } else {
        for site in projected.sites() {
            let selected = state.selected_site_id.as_ref() == Some(&site.payload.site_id);
            let caption = format!(
                "{}\nr{} · {}",
                site.payload.label,
                site.payload.revision.get(),
                if site.payload.active {
                    "active"
                } else {
                    "inactive"
                }
            );
            if ui.selectable_label(selected, caption).clicked() && state.pending.is_none() {
                if let Some(id) = assessment {
                    ui.data_mut(|data| data.insert_temp(id, 1usize));
                }
                let site_id = site.payload.site_id.clone();
                state.select_site(site_id.clone());
                if backend_current {
                    outbound = Some(Outbound {
                        request: Request::SelectSite(site_id.clone()),
                        pending: PendingKind::Select(site_id),
                    });
                }
            }
        }
    }

    outbound
}

fn selected_detail(
    ui: &mut Ui,
    state: &mut State,
    projected: &Projected,
    backend: &BackendView,
    now: Result<ProtocolTimestamp, String>,
) -> Option<Outbound> {
    let backend_current = backend.connection.is_current();
    let mut outbound = None;

    if !backend_current {
        small(
            ui,
            "Wait for the service to reconnect before changing saved locations.",
        );
        ui.add_space(6.0);
    }

    let selected = state
        .selected_site_id
        .as_ref()
        .and_then(|site_id| projected.site(site_id));
    if selected.is_none() && state.editor.is_none() {
        small(
            ui,
            "Select a saved site, or choose New site to start a local draft.",
        );
    }
    if let Some(site) = selected {
        ui.add_space(8.0);
        ui.label(RichText::new(&site.payload.label).size(16.0));
        small(
            ui,
            &format!(
                "Revision {} · {} · {}",
                site.payload.revision.get(),
                if site.payload.active {
                    "active"
                } else {
                    "inactive"
                },
                persistence_label(site.payload.persistence)
            ),
        );

        ui.horizontal(|ui| {
            let enabled = state.pending.is_none() && state.editor.is_none();
            if ui
                .add_enabled(enabled, egui::Button::new("Edit site"))
                .clicked()
            {
                state.editor = Some(Editor::from_site(&site.payload));
                state.delete_confirmation = None;
                state.notice = None;
            }
            let deletion_armed = state.delete_confirmation.as_ref()
                == Some(&(site.payload.site_id.clone(), site.payload.revision));
            if deletion_armed {
                if ui
                    .add_enabled(
                        state.pending.is_none() && backend_current,
                        egui::Button::new(
                            RichText::new("Confirm delete").color(paint(status::FAIL)),
                        ),
                    )
                    .on_hover_text("Delete local configuration and rotate the private stream")
                    .clicked()
                {
                    outbound = Some(Outbound {
                        request: Request::DeleteMonitoredSite(DeleteMonitoredSite {
                            site_id: site.payload.site_id.clone(),
                            expected_revision: site.payload.revision,
                        }),
                        pending: PendingKind::Delete(site.payload.site_id.clone()),
                    });
                }
                if ui.button("Cancel delete").clicked() {
                    state.delete_confirmation = None;
                }
            } else if ui
                .add_enabled(enabled, egui::Button::new("Delete site"))
                .clicked()
            {
                state.delete_confirmation =
                    Some((site.payload.site_id.clone(), site.payload.revision));
            }
        });
        if state.editor.is_none() {
            state.rendered_arrival = detail::panel(
                ui,
                &mut state.detail_tab,
                projected,
                &site.payload,
                backend,
                state.observe_arrivals,
                &mut state.source_policy_time,
            );
        }
    }

    if state.editor.is_some() {
        ui.add_space(8.0);
        outbound = editor(ui, state, projected, now, backend_current).or(outbound);
    }

    outbound
}

/// Complete textual equivalent for private site markers on the map.
///
/// Exact coordinates enter the text only after an explicit site selection. The
/// default map equivalent reports an aggregate count and therefore does not turn
/// an accessibility tree or incidental screenshot into a location export.
#[must_use]
pub fn map_accessibility_text(
    projected: &Projected,
    selected_site_id: Option<&OpaqueId>,
) -> String {
    let count = projected.sites().len();
    let Some(selected_site_id) = selected_site_id else {
        return format!(
            "{count} private monitored-site marker(s); no private site selected, so exact coordinates are omitted."
        );
    };
    let Some(site) = projected.site(selected_site_id) else {
        return format!(
            "{count} private monitored-site marker(s); the selected backend site is no longer current."
        );
    };
    let impacts = projected.site_impacts_for(&site.payload.site_id, site.payload.revision);
    let impact = match impacts.as_slice() {
        [] => "no matching site-impact statement",
        [_] => "site impact explicitly unavailable; no numeric value",
        _ => "multiple site-impact statements; no value selected",
    };
    format!(
        "{count} private monitored-site marker(s). Selected private site {}, ID {}, revision {}, latitude {:.6} degrees, longitude {:.6} degrees, horizontal uncertainty {:.1} metres, source {}, persistence {}, state {}; {impact}.",
        site.payload.label,
        site.payload.site_id,
        site.payload.revision.get(),
        site.payload.latitude_degrees,
        site.payload.longitude_degrees,
        site.payload.horizontal_uncertainty_metres,
        location_source_label(site.payload.location_source),
        persistence_label(site.payload.persistence),
        if site.payload.active {
            "active"
        } else {
            "inactive"
        },
    )
}

fn editor(
    ui: &mut Ui,
    state: &mut State,
    projected: &Projected,
    now: Result<ProtocolTimestamp, String>,
    backend_current: bool,
) -> Option<Outbound> {
    let editor = state.editor.as_mut()?;
    heading(
        ui,
        match editor.mode {
            EditorMode::Create => "New local draft",
            EditorMode::Replace { .. } => "Edit local draft",
        },
    );

    let field_label = ui.label("Label");
    ui.add(
        egui::TextEdit::singleline(&mut editor.label)
            .char_limit(eew_protocol::MAX_SITE_LABEL_CHARACTERS)
            .hint_text("Private site label"),
    )
    .labelled_by(field_label.id);

    let latitude_before = editor.latitude_degrees;
    let longitude_before = editor.longitude_degrees;
    let mut coordinate_changed = false;
    ui.horizontal(|ui| {
        let field_label = ui.label("Latitude");
        coordinate_changed |= ui
            .add(
                egui::DragValue::new(&mut editor.latitude_degrees)
                    .range(-90.0..=90.0)
                    .speed(0.001)
                    .fixed_decimals(6)
                    .suffix("°"),
            )
            .labelled_by(field_label.id)
            .changed();
    });
    ui.horizontal(|ui| {
        let field_label = ui.label("Longitude");
        coordinate_changed |= ui
            .add(
                egui::DragValue::new(&mut editor.longitude_degrees)
                    .range(-180.0..=180.0)
                    .speed(0.001)
                    .fixed_decimals(6)
                    .suffix("°"),
            )
            .labelled_by(field_label.id)
            .changed();
    });
    editor.reconcile_coordinate_edit(
        latitude_before,
        longitude_before,
        coordinate_changed,
        now.clone().ok(),
    );

    ui.horizontal(|ui| {
        if ui
            .button("Use entered coordinates")
            .on_hover_text("Mark the displayed latitude/longitude as manual local input")
            .clicked()
        {
            editor.mark_manual_location(now.clone().ok());
        }
        let map_caption = if state.map_pick_armed {
            "Cancel map pick"
        } else {
            "Use next map click"
        };
        if ui
            .button(map_caption)
            .on_hover_text("One map click updates this draft only; Save remains separate")
            .clicked()
        {
            state.map_pick_armed = !state.map_pick_armed;
        }
    });
    if state.map_pick_armed {
        small(
            ui,
            "Map capture armed. The next click inside the map extent fills this draft once.",
        );
    }

    ui.checkbox(&mut editor.elevation_enabled, "Include elevation");
    if editor.elevation_enabled {
        ui.horizontal(|ui| {
            let field_label = ui.label("Elevation");
            ui.add(
                egui::DragValue::new(&mut editor.elevation_metres)
                    .range(eew_protocol::MIN_ELEVATION_METRES..=eew_protocol::MAX_ELEVATION_METRES)
                    .speed(1.0)
                    .suffix(" m"),
            )
            .labelled_by(field_label.id);
        });
    }
    ui.horizontal(|ui| {
        let field_label = ui.label("Horizontal uncertainty");
        ui.add(
            egui::DragValue::new(&mut editor.horizontal_uncertainty_metres)
                .range(0.0..=eew_protocol::MAX_HORIZONTAL_UNCERTAINTY_METRES)
                .speed(1.0)
                .suffix(" m"),
        )
        .labelled_by(field_label.id);
    });
    small(
        ui,
        "This is declared location-input uncertainty, not shaking uncertainty.",
    );

    ui.label("Persistence");
    ui.horizontal(|ui| {
        ui.selectable_value(
            &mut editor.persistence,
            SitePersistencePolicy::SessionOnly,
            "Session only",
        );
        ui.selectable_value(
            &mut editor.persistence,
            SitePersistencePolicy::LocalFile,
            "Local file",
        );
    });
    if editor.persistence == SitePersistencePolicy::LocalFile {
        small(
            ui,
            "Requires eewd --site-registry PATH. If unavailable, the backend rejects this save without mutation.",
        );
    }
    ui.checkbox(&mut editor.active, "Active monitoring configuration");
    small(
        ui,
        &format!(
            "Source: {} · privacy: private local exact",
            location_source_label(editor.location_source)
        ),
    );

    let stale = editor.stale(projected);
    let draft = editor.draft();
    if stale {
        ui.label(
            RichText::new("This edit is stale. Discard it and reopen the current backend revision before applying.")
            .size(11.0)
            .color(paint(status::FAIL)),
        );
    } else if let Err(error) = &draft {
        ui.label(RichText::new(error).size(11.0).color(paint(status::WARN)));
    }

    let mut outbound = None;
    let mode = editor.mode.clone();
    let can_apply = state.pending.is_none() && backend_current && !stale && draft.is_ok();
    ui.horizontal(|ui| {
        let caption = match &mode {
            EditorMode::Create => "Save site",
            EditorMode::Replace { .. } => "Apply replacement",
        };
        if ui
            .add_enabled(can_apply, egui::Button::new(caption))
            .on_hover_text("Explicitly send this complete draft to the local backend")
            .clicked()
            && let Ok(draft) = draft.clone()
        {
            outbound = Some(match &mode {
                EditorMode::Create => Outbound {
                    request: Request::CreateMonitoredSite(draft),
                    pending: PendingKind::Create,
                },
                EditorMode::Replace {
                    site_id,
                    base_revision,
                } => Outbound {
                    request: Request::ReplaceMonitoredSite(ReplaceMonitoredSite {
                        site_id: site_id.clone(),
                        expected_revision: *base_revision,
                        replacement: draft,
                    }),
                    pending: PendingKind::Replace(site_id.clone()),
                },
            });
        }
        if ui.button("Discard draft").clicked() {
            state.editor = None;
            state.map_pick_armed = false;
        }
    });
    outbound
}

fn location_source_label(source: LocationSource) -> &'static str {
    match source {
        LocationSource::Manual => "manual coordinates",
        LocationSource::MapClick => "map click",
        LocationSource::Imported => "imported",
        LocationSource::OperatingSystem => "operating system",
        LocationSource::Geocoder => "geocoder",
        LocationSource::Demo => "demo",
    }
}

fn persistence_label(policy: SitePersistencePolicy) -> &'static str {
    match policy {
        SitePersistencePolicy::SessionOnly => "session only",
        SitePersistencePolicy::LocalFile => "explicit local file",
    }
}

fn heading(ui: &mut Ui, text: &str) {
    ui.add_space(3.0);
    ui.label(
        RichText::new(text)
            .strong()
            .size(14.)
            .color(paint(neutral::TEXT_PRIMARY)),
    );
}

fn site_identity_fields(ui: &mut Ui, site: &MonitoredSite) {
    exact_field(ui, "Label", &site.label);
    exact_field(ui, "Site ID", site.site_id.as_str());
    exact_field(ui, "Revision", &site.revision.get().to_string());
    exact_field(ui, "Latitude", &format!("{:.6}°", site.latitude_degrees));
    exact_field(ui, "Longitude", &format!("{:.6}°", site.longitude_degrees));
    exact_field(
        ui,
        "Uncertainty",
        &format!("{:.1} m horizontal", site.horizontal_uncertainty_metres),
    );
    exact_field(ui, "Source", location_source_label(site.location_source));
    exact_field(ui, "Persistence", persistence_label(site.persistence));
    exact_field(ui, "State", if site.active { "active" } else { "inactive" });
}

fn site_impact_statement(ui: &mut Ui, projected: &Projected, site: &MonitoredSite) {
    let impacts = projected.site_impacts_for(&site.site_id, site.revision);
    heading(ui, "Site impact");
    match impacts.as_slice() {
        [] => small(
            ui,
            "No matching site-impact product is available for this exact site revision.",
        ),
        [impact] => {
            let reason = match impact.payload.reason {
                SiteImpactUnavailableReason::SiteInactive => "site inactive",
                SiteImpactUnavailableReason::NoAuthoritativeSiteImpactProducer => {
                    "no authoritative site-impact producer"
                }
            };
            exact_field(ui, "Availability", "unavailable");
            exact_field(ui, "Reason", reason);
            small(
                ui,
                "Location uncertainty was not evaluated because no impact value was computed.",
            );
            small(ui, &impact.payload.qualification.replace('_', " "));
        }
        _ => small(
            ui,
            "Multiple impact statements exist for this revision; the console selected no value.",
        ),
    }
}

fn nominal_site_arrivals(
    ui: &mut Ui,
    projected: &Projected,
    site: &MonitoredSite,
    backend: &BackendView,
    observe: bool,
) -> Option<VisibleArrival> {
    use eew_products::site_arrival::SiteReferenceClock;
    heading(ui, "Backend conditional nominal P/S references");
    small(ui, eew_products::site_arrival::QUALIFICATION);
    let mut visible = None;
    let references = projected.site_arrivals_for(&site.site_id, site.revision, backend);
    if references.is_empty() {
        exact_field(
            ui,
            "Reference",
            "unavailable or withheld by parent, connection or clock boundary",
        );
    }
    for product in references {
        exact_field(
            ui,
            "State",
            &format!(
                "{:?}; original sources {}",
                product.payload.state, product.payload.parent_count
            ),
        );
        let reference_row = exact_field(
            ui,
            "Product / revision",
            &format!("{} / {}", product.product_id, product.revision),
        );
        match &product.payload.clock {
            SiteReferenceClock::Replay {
                evaluated_replay_nanos,
                ..
            } => {
                exact_field(
                    ui,
                    "Clock",
                    &format!("recorded replay position {evaluated_replay_nanos} ns"),
                );
            }
            SiteReferenceClock::Live {
                clock_basis,
                published_utc,
                ..
            } => {
                exact_field(ui, "Clock basis", clock_basis);
                exact_field(
                    ui,
                    "Published UTC",
                    &eew_protocol::ProtocolTimestamp::from_utc(*published_utc).to_string(),
                );
            }
        }
        let available =
            backend.connection.is_current() && site.active && product.lifecycle.is_current();
        for source in &product.payload.sources {
            let parent_row = exact_field(
                ui,
                "Original source / revision / hash",
                &format!(
                    "{} / {} / {}",
                    source.source.product_id, source.source.revision, source.source.envelope_sha256
                ),
            );
            if available && let Some(values) = &source.values {
                let session_utc = eew_domain::UtcTimestamp::from_unix_nanos(
                    values.source_session_start_unix_nanos,
                )
                .map(eew_protocol::ProtocolTimestamp::from_utc)
                .map_or_else(
                    |_| "unavailable".to_owned(),
                    |timestamp| timestamp.to_string(),
                );
                exact_field(ui, "Original source-session UTC", &session_utc);
                exact_field(
                    ui,
                    "Model / configuration",
                    &format!(
                        "{} / {}",
                        values.model_id, values.source_configuration_sha256
                    ),
                );
                exact_field(
                    ui,
                    "Nominal surface slant distance",
                    &format!("{:.3} km", values.slant_distance_km),
                );
                let mut observed_rect = reference_row.union(parent_row);
                for (phase, times) in [("P", values.p_sensitivity_s), ("S", values.s_sensitivity_s)]
                {
                    let value_row = exact_field(
                        ui,
                        &format!("{phase} fast / nominal / slow sensitivity"),
                        &format!(
                            "{:.3} / {:.3} / {:.3} s from original source-session start",
                            times[0], times[1], times[2]
                        ),
                    );
                    observed_rect = observed_rect.union(value_row);
                }
                if observe
                    && visible.is_none()
                    && ui.is_visible()
                    && ui.clip_rect().contains_rect(observed_rect)
                {
                    visible = Some(VisibleArrival {
                        site_id: site.site_id.clone(),
                        site_revision: site.revision,
                        product_id: product.product_id.clone(),
                        product_revision: product.revision,
                        original_source: source.source.clone(),
                        p_sensitivity_s: values.p_sensitivity_s,
                        s_sensitivity_s: values.s_sensitivity_s,
                    });
                }
            } else {
                exact_field(
                    ui,
                    "Values",
                    &format!("unavailable: {:?}", source.unavailable),
                );
            }
        }
    }
    visible
}

pub(crate) fn nominal_site_motion(
    ui: &mut Ui,
    projected: &Projected,
    site: &MonitoredSite,
    backend: &BackendView,
) {
    use eew_products::site_motion::PointResult;
    heading(ui, "Backend nominal-site motion references");
    small(
        ui,
        "Computed at the saved nominal surface coordinate using original inputs. Source scenarios and direct observed-motion envelopes have separate bases. Coordinate radius, elevation and total uncertainty are not propagated; qualified site impact remains unavailable.",
    );
    let references = projected.site_motion_for(&site.site_id, site.revision);
    if references.is_empty() {
        exact_field(ui, "Availability", "no matching backend reference");
    }
    let clock_stale = backend.replay_clock_stale_at(std::time::Instant::now());
    let now = backend
        .clock
        .as_ref()
        .and_then(|c| c.data_time_utc)
        .map(|t| t.unix_nanos());
    for reference in references {
        let p = &reference.payload;
        exact_field(
            ui,
            "Reference revision",
            &reference.revision.get().to_string(),
        );
        exact_field(ui, "Reference state", &format!("{:?}", p.state));
        exact_field(ui, "Evaluation UTC ns", &p.evaluated_unix_nanos.to_string());
        exact_field(ui, "Original parent count", &p.parent_count.to_string());
        let reference_expiry = p
            .tracks
            .iter()
            .filter_map(|t| t.parent_expiry_unix_nanos)
            .filter(|t| *t > p.evaluated_unix_nanos)
            .min();
        for track in &p.tracks {
            let mut reason = if !backend.connection.is_current() {
                Some("backend snapshot not current".to_owned())
            } else if clock_stale {
                Some("reported replay clock stale or stalled".to_owned())
            } else if !site.active {
                Some("site monitoring inactive".to_owned())
            } else if now.is_none() {
                Some("reported replay clock unavailable".to_owned())
            } else if now.is_some_and(|t| t < p.evaluated_unix_nanos) {
                Some("reference is ahead of replay clock".to_owned())
            } else if reference_expiry
                .zip(now)
                .is_some_and(|(expiry, t)| t >= expiry)
            {
                Some("reference product lease expired".to_owned())
            } else if track
                .parent_expiry_unix_nanos
                .is_none_or(|expiry| now.is_some_and(|t| t >= expiry))
            {
                Some("original parent lease unavailable or expired".to_owned())
            } else {
                None
            };
            let (kind, value) = match &track.result {
                PointResult::SourceMotion { cell } => {
                    if let Some(r) = cell.unavailable_reason {
                        reason.get_or_insert_with(|| format!("source point unavailable: {r:?}"));
                    }
                    if let Some(v) = &cell.prediction {
                        exact_field(
                            ui,
                            "BA08 model aleatory ln sigma",
                            &format!("{:.3}", v.model_aleatory_sigma_ln),
                        );
                    }
                    (
                        "Conditional source motion",
                        cell.prediction.as_ref().map(|v| v.median_si),
                    )
                }
                PointResult::SourceMmi { cell } => {
                    if let Some(r) = cell.unavailable_reason {
                        reason.get_or_insert_with(|| format!("MMI point unavailable: {r:?}"));
                    }
                    if let Some(c) = &cell.component_conversion {
                        exact_field(
                            ui,
                            "Component conversion ln sigma",
                            &format!("{:.3}", c.conversion_sigma_ln),
                        );
                    }
                    if let Some(e) = &cell.estimate {
                        exact_field(ui, "GMICE scatter", &format!("{:.2} MMI", e.sigma));
                    }
                    (
                        "Conditional source MMI",
                        cell.estimate.as_ref().map(|v| v.value),
                    )
                }
                PointResult::DirectMotion { cell } => {
                    let elapsed = now
                        .and_then(|t| t.checked_sub(p.evaluated_unix_nanos))
                        .filter(|t| *t >= 0);
                    let age = cell
                        .oldest_data_age_nanos
                        .zip(elapsed)
                        .and_then(|(a, b)| a.checked_add(b));
                    let maximum_age = projected
                        .direct_nowcasts()
                        .iter()
                        .find(|f| f.product_id.as_str() == track.parent_product_id)
                        .map(|f| f.payload.config.maximum_data_age_nanos);
                    if cell.value_si.is_some() && age.zip(maximum_age).is_none_or(|(a, m)| a >= m) {
                        reason.get_or_insert_with(|| {
                            "direct samples are stale or their age is unavailable".to_owned()
                        });
                    }
                    if cell.value_si.is_none() {
                        reason
                            .get_or_insert_with(|| "no eligible direct-motion support".to_owned());
                    }
                    exact_field(
                        ui,
                        "Supporting inputs",
                        &cell.contributing_inputs.len().to_string(),
                    );
                    exact_field(
                        ui,
                        "Oldest sample age",
                        &age.map_or_else(
                            || "unknown".to_owned(),
                            |a| {
                                format!(
                                    "{}.{:03} s",
                                    a / 1_000_000_000,
                                    a % 1_000_000_000 / 1_000_000
                                )
                            },
                        ),
                    );
                    exact_field(
                        ui,
                        "Extrapolated",
                        if cell.extrapolated { "yes" } else { "no" },
                    );
                    exact_field(
                        ui,
                        "Clipping",
                        match cell.clipped {
                            Some(true) => "Detected",
                            Some(false) => "Not detected by declared assessment",
                            None => "Unknown",
                        },
                    );
                    ("Direct observed-motion envelope", cell.value_si)
                }
                PointResult::Unavailable { reason: r } => {
                    reason.get_or_insert_with(|| format!("original parent unavailable: {r:?}"));
                    ("Withheld original track", None)
                }
            };
            heading(ui, &format!("{kind} · {:?}", track.measure));
            exact_field(
                ui,
                "Availability",
                reason
                    .as_deref()
                    .unwrap_or("conditional nominal-coordinate reference available"),
            );
            let displayed = if reason.is_some() {
                "unavailable".to_owned()
            } else {
                value.map_or_else(
                    || "unavailable".to_owned(),
                    |v| {
                        if track.units == "MMI" {
                            format!("{v:.1} MMI")
                        } else if v == 0.0 {
                            format!("0 {} (supported zero)", track.units)
                        } else {
                            format!("{v:.2e} {}", track.units)
                        }
                    },
                )
            };
            exact_field(ui, "Backend point value", &displayed);
            exact_field(ui, "Total uncertainty", "unknown");
            exact_field(
                ui,
                "Original parent",
                &format!(
                    "{} revision {}",
                    track.parent_product_id, track.parent_revision
                ),
            );
            exact_field(ui, "Parent payload SHA-256", &track.parent_payload_sha256);
            exact_field(
                ui,
                "Parent configuration SHA-256",
                &track.parent_configuration_sha256,
            );
            exact_field(
                ui,
                "Original lease UTC ns",
                &track
                    .parent_expiry_unix_nanos
                    .map_or_else(|| "unknown".to_owned(), |t| t.to_string()),
            );
            small(ui, &track.basis);
        }
    }
}

/// Shows only backend-authored maxima; held values lose availability with their
/// original replay lease or sample age. Never estimates a posterior in the UI.
pub(crate) fn motion_envelopes(
    ui: &mut Ui,
    projected: &Projected,
    site: &MonitoredSite,
    backend: &BackendView,
) {
    use eew_products::site_motion::PointResult;
    let envelopes = projected.motion_envelopes_for(&site.site_id, site.revision);
    if envelopes.is_empty() {
        return;
    }
    heading(ui, "Experimental submitted-amplitude maximum");
    small(ui, eew_products::motion_envelope::QUALIFICATION);
    let clock_stale = backend.replay_clock_stale_at(std::time::Instant::now());
    let now = backend
        .clock
        .as_ref()
        .and_then(|c| c.data_time_utc)
        .map(|t| t.unix_nanos());
    for envelope in envelopes {
        let p = &envelope.payload;
        exact_field(ui, "Named policy", &p.config.policy_id);
        exact_field(ui, "Envelope state", &format!("{:?}", p.state));
        exact_field(ui, "Envelope revision", &p.revision.to_string());
        exact_field(
            ui,
            "Original reference",
            &format!(
                "{} revision {}",
                p.reference_product_id, p.reference_revision
            ),
        );
        exact_field(ui, "Reference payload SHA-256", &p.reference_payload_sha256);
        exact_field(ui, "Configuration SHA-256", &p.configuration_sha256);
        let reference = projected
            .site_motion_for(&site.site_id, site.revision)
            .into_iter()
            .find(|r| {
                r.product_id.as_str() == p.reference_product_id
                    && r.revision.get() == p.reference_revision
            });
        for pair in &p.pairs {
            heading(ui, &format!("Submitted maximum · {:?}", pair.measure));
            let mut reason = if !backend.connection.is_current() {
                Some("backend snapshot not current")
            } else if clock_stale {
                Some("reported replay clock stale or stalled")
            } else if !site.active {
                Some("site monitoring inactive")
            } else if now.is_none() {
                Some("reported replay clock unavailable")
            } else if now.is_some_and(|t| t < p.evaluated_unix_nanos) {
                Some("reference is ahead of replay clock")
            } else if p
                .reference_expiry_unix_nanos
                .zip(now)
                .is_none_or(|(e, t)| t >= e)
            {
                Some("original reference lease unavailable or expired")
            } else {
                None
            };
            if let Some(reference) = reference {
                for (label, index) in [
                    ("Source track", pair.source_track_index),
                    ("Direct track", pair.direct_track_index),
                ] {
                    if let Some(index) = index {
                        let track = &reference.payload.tracks[index];
                        exact_field(
                            ui,
                            label,
                            &format!(
                                "{} revision {}",
                                track.parent_product_id, track.parent_revision
                            ),
                        );
                        small(ui, &track.basis);
                        if let PointResult::DirectMotion { cell } = &track.result {
                            let age = now
                                .and_then(|t| t.checked_sub(p.evaluated_unix_nanos))
                                .filter(|t| *t >= 0)
                                .zip(cell.oldest_data_age_nanos)
                                .and_then(|(e, a)| a.checked_add(e));
                            let limit = projected
                                .direct_nowcasts()
                                .iter()
                                .find(|f| f.product_id.as_str() == track.parent_product_id)
                                .map(|f| f.payload.config.maximum_data_age_nanos);
                            if cell.value_si.is_some() && age.zip(limit).is_none_or(|(a, m)| a >= m)
                            {
                                reason.get_or_insert(
                                    "direct samples are stale or their age is unavailable",
                                );
                            }
                        }
                    }
                }
            } else {
                reason.get_or_insert("original reference unavailable");
            }
            exact_field(
                ui,
                "Availability",
                reason.unwrap_or("experimental submitted maximum available"),
            );
            let amplitude = |v: Option<f64>| {
                if reason.is_some() {
                    "unavailable".to_owned()
                } else {
                    v.map_or_else(
                        || "unavailable".to_owned(),
                        |v| format!("{v:.6e} {}", pair.measure.units()),
                    )
                }
            };
            exact_field(
                ui,
                "Converted source amplitude",
                &amplitude(pair.source_value_si()),
            );
            exact_field(ui, "Direct amplitude", &amplitude(pair.direct_value_si));
            exact_field(ui, "Submitted maximum", &amplitude(pair.result.value_si));
            exact_field(ui, "Source use", &format!("{:?}", pair.source_use));
            exact_field(ui, "Dominance", &format!("{:?}", pair.result.dominance));
            exact_field(ui, "Basis conflicts", &format!("{:?}", pair.conflicts));
            exact_field(
                ui,
                "Descriptive ln(direct/source)",
                &if reason.is_some() {
                    "unavailable".to_owned()
                } else {
                    pair.result.ln_direct_over_source.map_or_else(
                        || "undefined at missing or zero input".to_owned(),
                        |v| format!("{v:.6}"),
                    )
                },
            );
            if let Some(c) = &pair.source_component_conversion {
                exact_field(
                    ui,
                    "Component conversion ln sigma",
                    &c.conversion_sigma_ln.to_string(),
                );
            }
            if let Some(mmi) = &pair.result.mmi {
                exact_field(
                    ui,
                    "Separate relation-only MMI",
                    &if reason.is_some() {
                        "unavailable".to_owned()
                    } else {
                        format!("{:.1} MMI", mmi.value)
                    },
                );
                exact_field(ui, "GMICE scatter", &format!("{} MMI", mmi.sigma));
            }
            exact_field(ui, "Total uncertainty and covariance", "unknown");
        }
    }
}

pub(crate) fn post_event_site_review(
    ui: &mut egui::Ui,
    projected: &Projected,
    site: &MonitoredSite,
) {
    use eew_backend::site::review::{ReviewScope, value};
    if !projected.site_reviews().iter().any(|v| {
        v.payload
            .sites
            .iter()
            .any(|s| s.site.site_id == site.site_id)
    }) {
        small(
            ui,
            "No completed post-session site review is available at this cut; no later site value inferred.",
        );
    }
    for view in projected.site_reviews() {
        let review = &view.payload;
        let Some(outcome) = review.sites.iter().find(|s| s.site.site_id == site.site_id) else {
            continue;
        };
        let header = format!(
            "Post-session site review · revision {}",
            outcome.site.revision.get()
        );
        egui::CollapsingHeader::new(header).default_open(true).show(ui,|ui| {
            small(ui,&review.qualification);
            exact_field(ui,"Review status",&format!("final / review only · {:?}",review.scope));
            exact_field(ui,"Review evidence class",&format!("{:?}",review.evidence_class));
            exact_field(ui,"Native windows submitted",&review.native_windows.to_string());
            exact_field(ui,"Original input manifest SHA-256",&review.input_manifest_sha256);
            exact_field(ui,"Review availability UTC ns",&review.available_at_unix_nanos.to_string());
            for track in &outcome.tracks {
                heading(ui,&track.parent_product_id);
                exact_field(ui,"Submitted / supported windows",&format!("{} / {}",track.submitted_windows,track.supported_windows));
                if let Some(peak)=&track.peak {
                    exact_field(ui,"Later maximum submitted reference",&value(&peak.track).map_or_else(||"unavailable".to_owned(),|v|format!("{v:.6e} {}",peak.track.units)));
                    exact_field(ui,"Later reference basis",&peak.track.basis);
                    let input=&review.inputs[peak.input_index];
                    exact_field(ui,"Winning original parent / revision / UTC ns",&format!("{} / {} / {}",input.product_id,input.revision.get(),input.created_utc.unix_nanos()));
                    exact_field(ui,"Winning original payload SHA-256",&peak.track.parent_payload_sha256);
                } else {exact_field(ui,"Later maximum submitted reference","unavailable");}
            }
            if review.scope!=ReviewScope::Complete {return;}
            let Some(cut)=&review.original_policy else {exact_field(ui,"Original policy comparison","original policy cut unavailable");return;};
            let originals:std::collections::BTreeMap<_,_>=cut.original_evaluations.as_ref().map(|h|h.evaluations.iter().filter_map(|e|e.content_hash().ok().map(|hash|(hash,e))).collect()).unwrap_or_default();
            let Ok(target)=eew_backend::site::policy::site_identity(site.site_id.as_str()) else {return;};
            for record in cut.preview.history.iter().filter(|r|r.basis.targets.iter().any(|t|t.identity_sha256==target)) {
                heading(ui,&format!("Original decision {} / {} · {:?}",record.identity.decision_id.sequence,record.identity.revision,record.action));
                exact_field(ui,"Original evaluation SHA-256",&record.basis.evaluation_sha256.to_hex());
                let Some(evaluation)=originals.get(&record.basis.evaluation_sha256) else {exact_field(ui,"Original policy comparison","original body unavailable; later references cannot reconstruct it");continue;};
                exact_field(ui,"Original decision-cut score",&evaluation.score.value.map_or_else(||"unavailable".to_owned(),|v|format!("{v:.6e} {}",evaluation.score.units)));
                exact_field(ui,"Original evaluation UTC / replay ns",&format!("{} / {}",evaluation.evaluated_unix_nanos,evaluation.evaluated_replay_nanos));
                if evaluation.site_revision!=outcome.site.revision.get() || outcome.site.revision!=site.revision {
                    exact_field(ui,"Original policy comparison","site revision changed; no same-location comparison");continue;
                }
                let profile=cut.preview.config.profiles.iter().find(|p|p.policy_id==evaluation.policy_id);
                let later=outcome.tracks.iter().find(|t|t.parent_product_id==evaluation.parent_product_id && t.parent_schema==evaluation.parent_schema).and_then(|t|t.peak.as_ref()).filter(|p|profile.is_some_and(|profile|profile.measure.units()==p.track.units));
                let original=if evaluation.parent_schema==eew_products::direct_motion::SCHEMA {evaluation.score.value} else {evaluation.score.source_model_median_si};
                if let (Some(original),Some(later),Some(number))=(original,later,later.and_then(|p|value(&p.track))) {
                    exact_field(ui,"Original / later amplitude reference",&format!("{original:.6e} / {number:.6e} {}",later.track.units));
                    exact_field(ui,"Original policy comparison","same recorded site revision; submitted reference comparison only; no calibration or physical warning-time result");
                } else {exact_field(ui,"Original policy comparison","original or later reference unavailable");}
            }
        });
    }
}

pub(crate) fn site_policy_preview(
    ui: &mut Ui,
    projected: &Projected,
    site: &MonitoredSite,
    backend: &BackendView,
) {
    use eew_backend::site::policy::{PolicyRule, PreviewScope};
    if projected.site_policy_previews().is_empty() {
        small(
            ui,
            "No recorded development policy preview is available at this cut; no policy result is inferred.",
        );
        return;
    }
    for view in projected.site_policy_previews() {
        let p = &view.product.payload;
        heading(ui, "Recorded development policy preview");
        small(ui, &p.qualification);
        exact_field(
            ui,
            "Playback history",
            "Forward seeks can retain crossed field revisions and known lease expiries. Older previews may omit crossed changes. Rewind starts a new preview at its target; bounded history and updates can differ with navigation.",
        );
        exact_field(ui, "Preview scope", &format!("{:?}", p.scope));
        exact_field(ui, "Evidence class", &format!("{:?}", p.evidence_class));
        exact_field(
            ui,
            "Clock boundary",
            "modeled historical replay UTC and replay position; host-clock delivery ledger is separate",
        );
        exact_field(
            ui,
            "Notification / protective capability",
            "disabled / disabled",
        );
        exact_field(ui, "Configuration SHA-256", &p.configuration_sha256);
        exact_field(
            ui,
            "Older history records omitted",
            &p.dropped_history_records.to_string(),
        );
        for profile in &p.config.profiles {
            exact_field(
                ui,
                "Policy profile",
                &format!(
                    "{} · {:?} · {:?}",
                    profile.policy_id, profile.policy_class, profile.measure
                ),
            );
            exact_field(
                ui,
                "Policy rule",
                match profile.rule {
                    PolicyRule::ObservedFiniteWindow => {
                        "observed finite-window amplitude threshold"
                    }
                    PolicyRule::ConditionalSource { .. } => {
                        "conditional source-model probability and nominal S-arrival scenario"
                    }
                },
            );
            for level in &profile.levels {
                exact_field(
                    ui,
                    &format!("Level {} issue / retain score", level.ordinal),
                    &format!("{:.6e} / {:.6e}", level.issue_score, level.retain_score),
                );
            }
        }
        if p.scope != PreviewScope::Evaluated {
            continue;
        }
        let clock = backend.clock.as_ref();
        let current = backend.connection.is_current()
            && site.active
            && clock
                .and_then(|c| c.data_time_utc)
                .is_some_and(|t| t.unix_nanos() == p.evaluated_unix_nanos)
            && clock.and_then(|c| c.replay_position_ns) == Some(p.evaluated_replay_nanos);
        let mut matching = 0;
        for (index, row) in p.rows.iter().enumerate().filter(|(_, r)| {
            r.evaluation.site_id == site.site_id.as_str()
                && r.evaluation.site_revision == site.revision.get()
        }) {
            matching += 1;
            let e = &row.evaluation;
            heading(ui, &format!("{} · {}", e.policy_id, e.parent_product_id));
            let bound = view.bound_rows.get(index) == Some(&true);
            exact_field(
                ui,
                "Current evaluation availability",
                if !current {
                    "recorded evaluation is not at the current coherent replay clock"
                } else if !bound {
                    "original site/reference/input binding unavailable"
                } else if e.score.unavailable.is_some() {
                    "policy condition unavailable"
                } else {
                    "development condition evaluated"
                },
            );
            let value = if current && bound {
                e.score.value.map(|v| format!("{v:.6e} {}", e.score.units))
            } else {
                None
            };
            exact_field(
                ui,
                "Backend rule score",
                value.as_deref().unwrap_or("unavailable"),
            );
            exact_field(
                ui,
                "Condition reason",
                &e.score
                    .unavailable
                    .map_or_else(|| "none".to_owned(), |r| format!("{r:?}")),
            );
            exact_field(
                ui,
                "Backend desired level",
                &row.desired_level
                    .map_or_else(|| "none".to_owned(), |l| l.to_string()),
            );
            exact_field(ui, "Evaluation SHA-256", &row.evaluation_sha256.to_hex());
            exact_field(
                ui,
                "Original reference",
                &format!(
                    "{} revision {}",
                    e.reference_product_id, e.reference_revision
                ),
            );
            exact_field(
                ui,
                "Original parent revision",
                &e.parent_revision.to_string(),
            );
            exact_field(ui, "Original parent SHA-256", &e.parent_payload_sha256);
            if let Some(lead) = e.score.nominal_s_lead_s {
                exact_field(
                    ui,
                    "Nominal modeled S lead at evaluation",
                    &if current && bound {
                        format!("{lead:.3} s; warning-time uncertainty unknown")
                    } else {
                        "unavailable".to_owned()
                    },
                );
            }
            exact_field(
                ui,
                "Total uncertainty / physical unwarnability",
                "unknown / not classified",
            );
            if let Some(identity) = row.decision
                && let Some(record) = view.records.iter().find(|r| r.identity == identity)
            {
                exact_field(
                    ui,
                    "Recorded episode",
                    &format!(
                        "{} revision {} · {:?} · {:?} · level {}",
                        identity.decision_id.sequence,
                        identity.revision,
                        record.state,
                        record.action,
                        record.level
                    ),
                );
                exact_field(
                    ui,
                    "Recorded lease deadline",
                    &format!("{} replay ns", record.expires_at_monotonic.nanos()),
                );
            }
        }
        if let Ok(target) = eew_backend::site::policy::site_identity(site.site_id.as_str()) {
            for record in p
                .history
                .iter()
                .filter(|r| r.basis.targets.iter().any(|t| t.identity_sha256 == target))
            {
                exact_field(
                    ui,
                    "Recorded timeline",
                    &format!(
                        "episode {} revision {} · {:?} · level {} · {} replay ns",
                        record.identity.decision_id.sequence,
                        record.identity.revision,
                        record.action,
                        record.level,
                        record.generated_at_monotonic.nanos()
                    ),
                );
                exact_field(
                    ui,
                    "Original evaluation SHA-256",
                    &record.basis.evaluation_sha256.to_hex(),
                );
                if let Some(evaluation) = view.original_evaluation(record.basis.evaluation_sha256) {
                    exact_field(
                        ui,
                        "Original evaluation site / revision",
                        &format!(
                            "{} / {} · original geometry not retained",
                            evaluation.site_id, evaluation.site_revision
                        ),
                    );
                    exact_field(
                        ui,
                        "Original decision-cut score",
                        &evaluation.score.value.map_or_else(
                            || "unavailable".to_owned(),
                            |value| format!("{value:.6e} {}", evaluation.score.units),
                        ),
                    );
                    exact_field(
                        ui,
                        "Original condition reason",
                        &evaluation
                            .score
                            .unavailable
                            .map_or_else(|| "none".to_owned(), |reason| format!("{reason:?}")),
                    );
                    exact_field(
                        ui,
                        "Original evaluation UTC / replay ns",
                        &format!(
                            "{} / {}",
                            evaluation.evaluated_unix_nanos, evaluation.evaluated_replay_nanos
                        ),
                    );
                    exact_field(
                        ui,
                        "Original parent / revision / SHA-256",
                        &format!(
                            "{} / {} / {}",
                            evaluation.parent_product_id,
                            evaluation.parent_revision,
                            evaluation.parent_payload_sha256
                        ),
                    );
                    exact_field(
                        ui,
                        "Original nominal reference / revision / SHA-256",
                        &format!(
                            "{} / {} / {}",
                            evaluation.reference_product_id,
                            evaluation.reference_revision,
                            evaluation.reference_payload_sha256
                        ),
                    );
                } else {
                    exact_field(
                        ui,
                        "Original decision-cut evaluation",
                        "body unavailable; later scores do not reconstruct this record",
                    );
                }
            }
        }
        if matching == 0 {
            exact_field(
                ui,
                "Site policy availability",
                "no matching evaluated tracks; no site decision inferred",
            );
        }
    }
}

pub(crate) fn field_references(
    ui: &mut Ui,
    projected: &Projected,
    site: &MonitoredSite,
    backend: &BackendView,
) {
    use crate::site_fields::{self, FieldLease};
    ui.add_space(8.0);
    heading(ui, "Published field cells near this coordinate");
    small(
        ui,
        "Values belong to each product's original cell centre. This lookup does not estimate site impact, interpolate or fuse fields.",
    );
    small(
        ui,
        &format!(
            "The nominal coordinate locates a cell on each native grid. Horizontal coordinate uncertainty {:.1} m is not propagated into these references; site impact remains unavailable. Source-clock accuracy and total uncertainty remain unknown.",
            site.horizontal_uncertainty_metres
        ),
    );
    let position = if backend.replay_clock_stale_at(std::time::Instant::now()) {
        exact_field(ui, "Availability", "reported replay clock stale or stalled");
        None
    } else {
        backend.position_s()
    };
    let rows = site_fields::inspect(projected, site, position, backend.connection.is_current());
    for (kind, present) in [
        (
            "Source motion",
            rows.iter().any(|r| r.kind == "Conditional source motion"),
        ),
        (
            "Source MMI",
            rows.iter().any(|r| r.kind == "Conditional source MMI"),
        ),
        (
            "Direct observed-motion envelope",
            rows.iter()
                .any(|r| r.kind == "Direct observed-motion envelope"),
        ),
    ] {
        if !present {
            exact_field(
                ui,
                kind,
                if projected.is_live_shadow() {
                    "no current field in this backend cut"
                } else {
                    "not produced"
                },
            );
        }
    }
    for row in rows {
        heading(ui, &format!("{} · {}", row.kind, row.measure));
        exact_field(ui, "Availability", row.availability.label());
        exact_field(
            ui,
            "Published value",
            &row.value.map_or_else(
                || "unavailable".to_owned(),
                |value| {
                    if value == 0.0 {
                        format!("0 {} (supported zero)", row.units)
                    } else if row.units == "MMI" {
                        format!("{value:.1} MMI")
                    } else {
                        format!("{value:.2e} {}", row.units)
                    }
                },
            ),
        );
        exact_field(
            ui,
            "Original product / revision",
            &format!("{} / {}", row.product_id, row.revision),
        );
        exact_field(
            ui,
            "Native grid",
            &format!(
                "{}; {} × {}; {}",
                row.grid.grid_id,
                row.grid.rows(),
                row.grid.columns(),
                row.grid.crs
            ),
        );
        if let Some(cell) = &row.cell {
            exact_field(
                ui,
                "Original cell",
                &format!("r{} c{}; index {}", cell.row, cell.column, cell.index),
            );
            exact_field(
                ui,
                "Cell centre",
                &format!(
                    "{:.6}°, {:.6}°; {:.3} km from nominal coordinate",
                    cell.centre.latitude_deg(),
                    cell.centre.longitude_deg(),
                    cell.distance_from_coordinate_km
                ),
            );
        }
        if matches!(row.lease, FieldLease::Replay { .. }) {
            exact_field(
                ui,
                "Publication age at reported replay position",
                &row.publication_age_s
                    .map_or_else(|| "unknown".to_owned(), |t| format!("{t:.1} s")),
            );
        }
        exact_field(
            ui,
            match row.lease {
                FieldLease::Replay { .. } => "Oldest contributing sample age",
                FieldLease::Live { .. } => "Oldest contributing sample age at original cut",
            },
            &row.sample_age_s.map_or_else(
                || "not available / not an observed sample".to_owned(),
                |t| format!("{t:.1} s"),
            ),
        );
        match row.lease {
            FieldLease::Replay {
                published_s,
                expiry_s,
            } => {
                exact_field(
                    ui,
                    "Published / lease expiry replay seconds",
                    &format!("{published_s:.1} / {expiry_s:.1}"),
                );
            }
            FieldLease::Live {
                published_ns,
                expiry_ns,
            } => {
                exact_field(
                    ui,
                    "Original publication / lease expiry (same-process monotonic ns)",
                    &format!("{published_ns} / {expiry_ns}"),
                );
            }
        }
        small(ui, &row.basis);
        egui::CollapsingHeader::new("Reference provenance and qualification")
            .id_salt(row.product_id)
            .show(ui, |ui| {
                exact_field(ui, "Model", row.model_id);
                exact_field(ui, "Configuration SHA-256", row.configuration_sha256);
                small(ui, &row.detail);
                small(ui, row.qualification);
            });
    }
}

fn small(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(10.0)
            .color(paint(neutral::TEXT_SECONDARY)),
    );
}

fn exact_field(ui: &mut Ui, label: &str, value: &str) -> egui::Rect {
    ui.horizontal_top(|ui| {
        let label_width = (ui.available_width() * 0.4).min(180.0);
        ui.allocate_ui_with_layout(
            egui::vec2(label_width, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_width(label_width);
                ui.add(
                    egui::Label::new(
                        RichText::new(label)
                            .size(10.0)
                            .color(paint(neutral::TEXT_TERTIARY)),
                    )
                    .wrap(),
                );
            },
        );
        ui.add(
            egui::Label::new(
                RichText::new(value)
                    .font(FontId::new(10.0, FontFamily::Monospace))
                    .color(paint(neutral::TEXT_PRIMARY)),
            )
            .wrap(),
        );
    })
    .response
    .rect
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_protocol::{COMMAND_RESULT_SCHEMA, CommandArtifact, CommandResult, PROTOCOL_VERSION};

    fn at(second: u8) -> ProtocolTimestamp {
        ProtocolTimestamp::parse(&format!("2026-08-24T12:00:{second:02}Z"))
            .expect("valid timestamp")
    }

    fn result(status: CommandStatus, error: Option<&str>) -> CommandResult {
        let id = |value: &str| OpaqueId::new("test", value).expect("valid ID");
        CommandResult {
            schema_version: COMMAND_RESULT_SCHEMA.to_owned(),
            protocol_version: PROTOCOL_VERSION.to_owned(),
            message_id: id("message.result.1"),
            generated_utc: at(1),
            service_instance_id: id("service.test"),
            stream_epoch: id("stream.test"),
            command_id: id("command.console.1"),
            status,
            resulting_sequence: None,
            error: error.map(|message| eew_protocol::TypedError {
                category: eew_protocol::ErrorCategory::CommandRejected,
                message: message.to_owned(),
                recoverability: eew_protocol::Recoverability::RetrySameConnection,
                details: None,
            }),
            artifact: matches!(status, CommandStatus::Completed).then(|| CommandArtifact {
                kind: "monitored_site".to_owned(),
                id: id("site.local.1"),
                sha256: None,
            }),
        }
    }

    #[test]
    fn a_map_pick_changes_only_the_local_draft() {
        let mut state = State {
            editor: Some(Editor::new()),
            map_pick_armed: true,
            ..State::default()
        };
        assert!(state.pending.is_none());
        assert!(state.accept_map_pick(35.25, -117.75, Ok(at(1))));
        assert!(!state.map_pick_armed());
        let draft = state
            .editor
            .as_ref()
            .expect("draft retained")
            .draft()
            .unwrap_err();
        assert!(
            draft.contains("label"),
            "the unsaved incomplete draft stays local"
        );
        assert!(state.pending.is_none());
    }

    #[test]
    fn display_precision_round_trip_does_not_rewrite_map_pick_provenance() {
        let mut editor = Editor::new();
        editor.set_map_location(35.007_547_247_409_82, -116.924_511_466, at(1));
        let latitude_before = editor.latitude_degrees;
        let longitude_before = editor.longitude_degrees;

        // Losing focus can commit the six-decimal text even when the reader did
        // not intentionally edit it. Preserve the more precise map coordinate.
        editor.longitude_degrees = -116.924_511;
        editor.reconcile_coordinate_edit(latitude_before, longitude_before, true, Some(at(2)));
        assert_eq!(editor.latitude_degrees, latitude_before);
        assert_eq!(editor.longitude_degrees, longitude_before);
        assert_eq!(editor.location_source, LocationSource::MapClick);
        assert_eq!(editor.acquired_utc, Some(at(1)));

        // One displayed unit is an intentional, representable coordinate edit.
        editor.longitude_degrees += DISPLAY_COORDINATE_RESOLUTION_DEGREES;
        editor.reconcile_coordinate_edit(latitude_before, longitude_before, true, Some(at(2)));
        assert_eq!(editor.location_source, LocationSource::Manual);
        assert_eq!(editor.acquired_utc, Some(at(2)));
    }

    #[test]
    fn draft_fields_name_their_keyboard_and_accessibility_controls() {
        let mut state = State {
            editor: Some(Editor::new()),
            ..State::default()
        };
        state.editor.as_mut().expect("draft").elevation_enabled = true;
        let p = crate::projection::bundled_for_tests();
        let tree = crate::a11y::tree_of(|ui| {
            let _intent = editor(ui, &mut state, &p, Err("unqualified".to_owned()), true);
        });
        for label in [
            "Label",
            "Latitude",
            "Longitude",
            "Elevation",
            "Horizontal uncertainty",
        ] {
            let linked = tree.nodes.iter().any(|(_, n)| {
                n.labelled_by().iter().any(|id| {
                    tree.nodes.iter().any(|(key, l)| {
                        key == id && (l.label() == Some(label) || l.value() == Some(label))
                    })
                })
            });
            assert!(linked, "no input labelled by {label}");
        }
    }
    #[test]
    fn editor_preserves_backend_identity_revision_and_private_fields() {
        let site = MonitoredSite {
            schema_version: eew_protocol::MONITORED_SITE_STATE_SCHEMA.to_owned(),
            site_id: OpaqueId::new("site", "site.local.7").expect("valid"),
            revision: Revision::new(4).expect("positive"),
            label: "Private Home".to_owned(),
            latitude_degrees: 35.25,
            longitude_degrees: -117.75,
            elevation_metres: Some(810.0),
            horizontal_uncertainty_metres: 25.0,
            location_source: LocationSource::Manual,
            location_provider: None,
            acquired_utc: at(1),
            persistence: SitePersistencePolicy::LocalFile,
            privacy: SitePrivacyPolicy::PrivateLocalExact,
            active: true,
            local_decision_profile_id: Some(
                OpaqueId::new("profile", "profile.local").expect("valid"),
            ),
            created_utc: at(2),
            updated_utc: at(3),
        };
        let editor = Editor::from_site(&site);
        let draft = editor.draft().expect("valid replacement draft");
        let EditorMode::Replace {
            site_id,
            base_revision,
        } = editor.mode
        else {
            unreachable!("replacement mode")
        };
        assert_eq!(site_id, site.site_id);
        assert_eq!(base_revision, site.revision);
        assert_eq!(draft.persistence, SitePersistencePolicy::LocalFile);
        assert_eq!(draft.privacy, SitePrivacyPolicy::PrivateLocalExact);
        assert_eq!(
            draft.local_decision_profile_id,
            site.local_decision_profile_id
        );
        assert_eq!(draft.horizontal_uncertainty_metres, 25.0);
    }

    #[test]
    fn completed_create_closes_the_draft_but_rejection_preserves_it() {
        let mut completed = State {
            editor: Some(Editor::new()),
            map_pick_armed: true,
            ..State::default()
        };
        completed.finish_pending(PendingKind::Create, &result(CommandStatus::Completed, None));
        assert!(completed.editor.is_none());
        assert!(!completed.map_pick_armed());
        assert_eq!(
            completed.selected_site_id().map(OpaqueId::as_str),
            Some("site.local.1")
        );

        let mut rejected = State {
            editor: Some(Editor::new()),
            ..State::default()
        };
        rejected.finish_pending(
            PendingKind::Create,
            &result(CommandStatus::Rejected, Some("registry full")),
        );
        assert!(
            rejected.editor.is_some(),
            "a failed save must not discard input"
        );
        assert!(
            rejected
                .notice
                .as_ref()
                .is_some_and(|notice| notice.error && notice.text == "registry full")
        );

        let selected_id = OpaqueId::new("site", "site.local.1").expect("valid");
        let mut rejected_selection = State {
            selected_site_id: Some(selected_id.clone()),
            ..State::default()
        };
        rejected_selection.finish_pending(
            PendingKind::Select(selected_id),
            &result(CommandStatus::Rejected, Some("site no longer exists")),
        );
        assert!(rejected_selection.selected_site_id().is_none());
    }

    #[test]
    fn an_editor_refuses_to_replace_a_newer_backend_revision() {
        let projected = crate::projection::bundled_with_site_for_tests();
        let site = &projected.sites()[0].payload;
        let mut editor = Editor::from_site(site);
        editor.mode = EditorMode::Replace {
            site_id: site.site_id.clone(),
            base_revision: Revision::new(2).expect("positive"),
        };
        assert!(editor.stale(&projected));
    }

    #[test]
    fn a_current_snapshot_without_the_edited_site_erases_the_local_replacement_draft() {
        let with_site = crate::projection::bundled_with_site_for_tests();
        let site = &with_site.sites()[0].payload;
        let mut state = State {
            selected_site_id: Some(site.site_id.clone()),
            editor: Some(Editor::from_site(site)),
            map_pick_armed: true,
            delete_confirmation: Some((site.site_id.clone(), site.revision)),
            ..State::default()
        };
        let backend = BackendView {
            connection: crate::client::Connection::Compatible,
            ..BackendView::default()
        };
        state.reconcile(&Projected::default(), &backend);
        assert!(state.selected_site_id().is_none());
        assert!(state.editor.is_none());
        assert!(!state.map_pick_armed());
        assert!(state.delete_confirmation.is_none());
    }

    #[test]
    fn remembered_personal_watch_site_requires_the_same_registry_site_and_policy_after_restart()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_backend::site::policy::current::{
            CurrentSiteDecision, CurrentSiteDecisionStatus, PRODUCT_ID, SCHEMA, UnavailableReason,
            WATCH_REGISTRY_LINEAGE,
        };
        use eew_domain::ContentHash;
        use eew_protocol::{
            BackendMode, LineageKind, LineageReference, ProductEnvelope, ProductKind, Sha256Hex,
        };
        use sha2::{Digest, Sha256};

        let root = tempfile::tempdir()?;
        let path = root.path().join("watch-site.json");
        let template = crate::projection::bundled_with_site_for_tests();
        let mut site = template
            .sites()
            .first()
            .ok_or("private site fixture")?
            .payload
            .clone();
        site.persistence = SitePersistencePolicy::LocalFile;
        site.local_decision_profile_id = Some(OpaqueId::new("profile", "authored.site.policy")?);
        let initial = crate::projection::development_station_health_for_tests();
        let pin = |value: u8| Sha256Hex::from_content_hash(ContentHash::from_bytes([value; 32]));
        let cut = |site: &MonitoredSite, registry: Option<Sha256Hex>, policy: u8| {
            let mut products: Vec<ProductEnvelope> =
                eew_backend::site::site_product_envelopes(site, &initial.producer)?
                    .into_iter()
                    .map(|(_, envelope)| envelope)
                    .collect();
            let mut decision = initial.clone();
            decision.product_id = OpaqueId::new("product", PRODUCT_ID)?;
            decision.product_kind = ProductKind::DiagnosticEvent;
            decision.payload_schema_version = SCHEMA.into();
            decision.expiry_utc = None;
            decision.lineage.clear();
            if let Some(sha256) = registry {
                decision.lineage.push(LineageReference {
                    kind: LineageKind::Configuration,
                    id: OpaqueId::new("registry marker", WATCH_REGISTRY_LINEAGE)?,
                    sha256: Some(sha256),
                });
            }
            decision.payload = serde_json::to_value(CurrentSiteDecision {
                schema_version: SCHEMA.to_owned(),
                site_id: site.site_id.clone(),
                site_revision: site.revision,
                site_snapshot_sha256: ContentHash::from_bytes(
                    Sha256::digest(serde_json::to_vec(site)?).into(),
                ),
                profile_id: site
                    .local_decision_profile_id
                    .as_ref()
                    .ok_or("exact profile")?
                    .as_str()
                    .to_owned(),
                policy_sha256: pin(policy).content_hash(),
                status: CurrentSiteDecisionStatus::Unavailable {
                    reason: UnavailableReason::AwaitingDecision,
                },
                experimental: true,
                warning_capability: false,
                protective_action_capability: false,
            })?;
            products.push(decision);
            Ok::<_, Box<dyn std::error::Error>>(Projected::from_envelopes(&products))
        };
        let same_scope = || cut(&site, Some(pin(7)), 9);
        let mut backend = BackendView {
            mode: Some(BackendMode::LiveShadow),
            connection: crate::client::Connection::Compatible,
            service_instance_id: Some("service.first".into()),
            stream_epoch: Some("first.epoch".into()),
            ..BackendView::default()
        };
        let initial = same_scope()?;
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let frame = |input, state: &mut State, backend: &BackendView| {
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    watch_preference(ui, state, &initial, backend);
                });
            })
            .platform_output
            .accesskit_update
        };
        let click = |state: &mut State, backend: &BackendView, label: &str| {
            let mut button = None;
            for _ in 0..2 {
                if let Some(tree) = frame(egui::RawInput::default(), state, backend) {
                    button = tree
                        .nodes
                        .into_iter()
                        .find_map(|(id, node)| (node.label() == Some(label)).then_some(id))
                        .or(button);
                }
            }
            let _readback = frame(
                egui::RawInput {
                    events: vec![egui::Event::AccessKitActionRequest(
                        accesskit::ActionRequest {
                            action: accesskit::Action::Click,
                            target: button.ok_or("visible Personal Watch preference action")?,
                            data: None,
                        },
                    )],
                    ..Default::default()
                },
                state,
                backend,
            );
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        let mut first = State::with_watch_preference(Some(path.clone()));
        assert!(first.watch_site_id(&initial, &backend).is_none());
        first.select_site(site.site_id.clone());
        assert!(!path.exists());
        click(&mut first, &backend, "Remember for Personal Watch")?;
        let stored = std::fs::read_to_string(&path)?;
        assert!(!stored.contains(&site.label));
        assert!(!stored.contains("latitude_degrees"));
        assert!(!stored.contains("status"));
        assert!(!stored.contains("expires"));

        let mut restarted = State::with_watch_preference(Some(path.clone()));
        backend.service_instance_id = Some("service.restart".into());
        backend.stream_epoch = Some("restart.epoch".into());
        assert!(restarted.selected_site_id().is_none());
        assert_eq!(
            restarted.watch_site_id(&same_scope()?, &backend),
            Some(&site.site_id)
        );
        let replacement = cut(&site, Some(pin(8)), 9)?;
        let changed_policy = cut(&site, Some(pin(7)), 10)?;
        let legacy = cut(&site, None, 9)?;
        let mut revised = site.clone();
        revised.latitude_degrees += 0.25;
        let changed_snapshot = cut(&revised, Some(pin(7)), 9)?;
        revised.revision = site.revision.next().ok_or("second revision")?;
        let revised_site = cut(&revised, Some(pin(7)), 9)?;
        for unavailable in [
            &replacement,
            &changed_policy,
            &legacy,
            &changed_snapshot,
            &revised_site,
        ] {
            assert!(restarted.watch_site_id(unavailable, &backend).is_none());
        }
        backend.connection = crate::client::Connection::Connecting;
        assert!(restarted.watch_site_id(&same_scope()?, &backend).is_none());
        backend.connection = crate::client::Connection::Compatible;
        let frozen = same_scope()?;
        backend.qualification = Some(format!(
            "experimental fixture; {}",
            eew_backend::site::STORAGE_RECOVERY_QUALIFICATION
        ));
        assert!(restarted.watch_site_id(&frozen, &backend).is_none());
        assert!(restarted.watch_site.saved.is_some());
        backend.qualification = Some("experimental fixture".into());
        assert_eq!(
            restarted.watch_site_id(&same_scope()?, &backend),
            Some(&site.site_id)
        );

        click(&mut restarted, &backend, "Forget Personal Watch site")?;
        assert!(!path.exists());
        assert!(restarted.watch_site_id(&same_scope()?, &backend).is_none());
        Ok(())
    }

    #[test]
    fn site_selection_survives_a_same_service_reconnect_and_withholds_a_reused_registry_id()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::client::Connection;
        use eew_backend::site::{SiteRegistry, site_product_envelopes};

        let template = crate::projection::bundled_with_site_for_tests();
        let producer = crate::projection::development_station_health_for_tests().producer;
        let site = |latitude_degrees| -> Result<_, Box<dyn std::error::Error>> {
            let mut draft = template.sites()[0].payload.as_draft();
            draft.latitude_degrees = latitude_degrees;
            let site = SiteRegistry::ephemeral(2)?.create(draft, at(1))?;
            let envelopes = site_product_envelopes(&site, &producer)?.map(|(_, envelope)| envelope);
            Ok((site, Projected::from_envelopes(&envelopes)))
        };
        let (original, first) = site(35.25)?;
        let (replacement, second) = site(34.25)?;
        assert_eq!(original.site_id, replacement.site_id);
        assert_eq!(original.revision, replacement.revision);
        assert_ne!(original, replacement);
        assert_eq!(
            second.site(&original.site_id).map(|site| &site.payload),
            Some(&replacement)
        );

        let mut state = State::default();
        let mut backend = BackendView {
            connection: Connection::Compatible,
            service_instance_id: Some("service.first.registry".to_owned()),
            stream_epoch: Some("archive.1".to_owned()),
            ..Default::default()
        };
        state.reconcile(&first, &backend);
        state.select_site(original.site_id.clone());
        state.editor = Some(Editor::from_site(&original));
        state.delete_confirmation = Some((original.site_id.clone(), original.revision));
        backend.connection = Connection::Disconnected {
            since: std::time::Instant::now(),
        };
        state.reconcile(&first, &backend);
        backend.connection = Connection::Compatible;
        backend.stream_epoch = Some("archive.2".to_owned());
        state.reconcile(&first, &backend);
        assert_eq!(state.selected_site_id(), Some(&original.site_id));
        assert!(state.editor.is_some());
        assert!(state.delete_confirmation.is_some());

        backend.service_instance_id = Some("service.second.registry".to_owned());
        state.reconcile(&second, &backend);
        assert!(state.selected_site_id().is_none());
        assert!(state.editor.is_none());
        assert!(state.delete_confirmation.is_none());
        state.select_for_capture(&second, replacement.site_id.as_str(), "overview", false);
        state.reconcile(&second, &backend);
        assert_eq!(state.selected_site_id(), Some(&replacement.site_id));
        Ok(())
    }

    #[test]
    fn changing_sites_requires_a_fresh_details_choice() {
        let first = OpaqueId::new("site", "site.local.1").expect("id");
        let second = OpaqueId::new("site", "site.local.2").expect("id");
        let mut state = State {
            selected_site_id: Some(first.clone()),
            detail_tab: detail::Tab::Details,
            ..State::default()
        };
        state.select_site(first.clone());
        assert_eq!(state.detail_tab, detail::Tab::Details);
        state.select_site(second.clone());
        assert_eq!(state.selected_site_id(), Some(&second));
        assert_eq!(state.detail_tab, detail::Tab::Overview);
        state.detail_tab = detail::Tab::Arrivals;
        state.select_site(first);
        assert_eq!(state.detail_tab, detail::Tab::Arrivals);
    }

    #[test]
    fn long_original_identity_values_wrap_without_overlapping_labels() {
        let label = "Original source / revision / hash";
        let value = format!("authored.source.point / 17 / {}", "a".repeat(64));
        for width in [360.0, 680.0] {
            let ctx = egui::Context::default();
            crate::install_fonts(&ctx);
            crate::apply_theme(&ctx);
            let mut shapes = Vec::new();
            for _ in 0..3 {
                shapes = ctx
                    .run(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(width, 200.0),
                            )),
                            ..Default::default()
                        },
                        |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| {
                                exact_field(ui, label, &value);
                            });
                        },
                    )
                    .shapes;
            }
            let painted = |wanted: &str| {
                shapes
                    .iter()
                    .find_map(|shape| {
                        if let egui::epaint::Shape::Text(text) = &shape.shape {
                            (text.galley.job.text == wanted)
                                .then_some((shape.clip_rect, text.visual_bounding_rect()))
                        } else {
                            None
                        }
                    })
                    .expect("field text must be painted")
            };
            let (_, label_bounds) = painted(label);
            let (clip, value_bounds) = painted(&value);
            assert!(
                value_bounds.left() > label_bounds.right(),
                "value overlaps label at width {width}: {label_bounds:?} / {value_bounds:?}"
            );
            assert!(clip.contains_rect(value_bounds), "value clipped at {width}");
        }
    }
}
