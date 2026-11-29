//! The console's top-level destinations.
//!
//! The map is one view of the run, not the whole of it. Three others exist
//! because the map cannot answer their questions without lying about scale:
//! comparing whole surfaces across product kinds, reading every station at
//! once, and following a value back to what produced it.
//!
//! Every view is built from the same bundled products the map draws. None of
//! them computes a scientific value; where a view has nothing to show it says
//! so, rather than filling the space.

use crate::{
    field_ui::{NativeField, Selection},
    paint::paint_surface,
    projection::{Projected, StationProduct},
    theme::{self, Tone, chip, field, note, paint, section},
};
use eew_products::{
    arrival::{ArrivalField, Phase},
    detection::{DetectionCandidate, Eligibility, ThresholdBasis},
    geometry::GeoPoint,
    ground_motion::ProductKind,
    phase_pick::{OnsetUncertainty, PhaseFamily, PhasePick, PickState, Polarity},
    timing::StationProcessingTiming,
};
use eew_viz::{
    format,
    layers::{Basis, LayerSet},
    layout::{Rect as VizRect, rhythm},
    ramp::Measure,
    tokens::neutral,
};
use egui::{Align, FontFamily, FontId, Layout, RichText, Ui};

/// Which destination the navigation rail has selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum View {
    /// Geographic watch and local alert card.
    Watch,
    /// Map analysis with layers and inspection.
    Map,
    /// Synchronized component columns grouped by station and instrument.
    Array,
    /// Current and recorded decisions.
    Alerts,
    /// Event hypotheses, source revisions and their original linked fields.
    Events,
    /// Whole surfaces compared across product kinds.
    Products,
    /// Every station observation as a table.
    Stations,
    /// Component traces from the open session.
    Waveforms,
    /// Private monitored-site references and local configuration.
    Sites,
    /// Product lineage and identities.
    Provenance,
}

impl View {
    pub(crate) fn focus_id(self) -> egui::Id {
        egui::Id::new(("eew-console-navigation", self.label()))
    }

    pub(crate) fn for_capture(name: &str) -> Option<Self> {
        if matches!(name, "watch" | "map-alert") {
            return Some(Self::Watch);
        }
        if name == "array" {
            return Some(Self::Array);
        }
        if name == "decisions" {
            return Some(Self::Products);
        }
        Self::all()
            .into_iter()
            .find(|view| view.label().eq_ignore_ascii_case(name))
    }

    /// Every destination, in rail order.
    pub const fn all() -> [Self; 10] {
        [
            Self::Watch,
            Self::Map,
            Self::Array,
            Self::Alerts,
            Self::Events,
            Self::Products,
            Self::Stations,
            Self::Waveforms,
            Self::Sites,
            Self::Provenance,
        ]
    }

    /// The label under the glyph.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Watch => "Map + alert",
            Self::Map => "Map",
            Self::Array => "Station array",
            Self::Alerts => "Alerts",
            Self::Events => "Events",
            Self::Products => "Products",
            Self::Stations => "Stations",
            Self::Waveforms => "Waveforms",
            Self::Sites => "Sites",
            Self::Provenance => "Lineage",
        }
    }
}

/// Compact workspace chooser shared by the watch card and desktop command strip.
pub fn destinations(ui: &mut Ui, current: &mut View) {
    let views = View::all();
    let columns = if ui.available_width() >= 265. { 2 } else { 1 };
    for row in views.chunks(columns) {
        if columns == 1 {
            destination(ui, current, row[0]);
        } else {
            ui.columns(columns, |cols| {
                for (col, view) in cols.iter_mut().zip(row) {
                    destination(col, current, *view);
                }
            });
        }
    }
}
fn destination(ui: &mut Ui, current: &mut View, view: View) {
    let active = *current == view;
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width().max(104.), 23.),
        egui::Sense::hover(),
    );
    let response = ui.interact(rect, view.focus_id(), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            true,
            active,
            view.label(),
        )
    });
    let painter = ui.painter_at(rect);
    if active || response.hovered() {
        painter.rect_filled(
            rect,
            2.,
            paint(if active {
                neutral::SELECTION_BG
            } else {
                neutral::SURFACE_2
            }),
        );
    }
    if response.has_focus() {
        painter.rect_stroke(
            rect.shrink(1.),
            2.,
            egui::Stroke::new(1.5_f32, paint(neutral::ACCENT)),
            egui::StrokeKind::Inside,
        );
    }
    painter.text(
        rect.left_center() + egui::vec2(7., 0.),
        egui::Align2::LEFT_CENTER,
        view.label(),
        FontId::proportional(13.),
        paint(neutral::TEXT_PRIMARY),
    );
    if response.clicked() {
        *current = view;
        ui.close();
    }
}

/// Compares whole surfaces across product kinds, planning/12 section 9.1.
///
/// The inspector compares one cell across kinds; this compares the entire
/// surface. Both exist because the two questions have different answers: a
/// prediction and an assimilated grid can agree at the cell a reader happens
/// to pin while disagreeing everywhere else.
pub fn products(
    ui: &mut Ui,
    projected: &Projected,
    clock_s: f64,
    measure: Measure,
    layers: &LayerSet,
) {
    source_magnitude_observations(ui, projected, clock_s);
    surface_comparison(ui, projected, clock_s, measure, layers);
    direct_nowcast_details(ui, projected);
    source_prediction_details(ui, projected);
    source_intensity_details(ui, projected);
    station_product_details(ui, projected);
    ui.add_space(rhythm::SECTION_GAP);
    lifecycle_details(ui, projected);
    ui.add_space(rhythm::SECTION_GAP);
    decision_details(ui, projected, None);
    ui.add_space(rhythm::SECTION_GAP);
    product_ledger(ui, projected);
}

pub(super) fn product_workspace(
    ui: &mut Ui,
    projected: &Projected,
    clock: f64,
    measure: Measure,
    layers: &LayerSet,
) {
    match theme::tabs(
        ui,
        "product selector",
        &["Fields", "Stations", "History", "All records"],
    ) {
        0 => {
            surface_comparison(ui, projected, clock, measure, layers);
            egui::CollapsingHeader::new("Field inputs and uncertainty").show(ui, |ui| {
                direct_nowcast_details(ui, projected);
                source_prediction_details(ui, projected);
                source_intensity_details(ui, projected);
            });
        }
        1 => {
            source_magnitude_observations(ui, projected, clock);
            station_product_details(ui, projected);
        }
        2 => product_ledger(ui, projected),
        _ => products(ui, projected, clock, measure, layers),
    }
}
fn surface_comparison(
    ui: &mut Ui,
    projected: &Projected,
    clock: f64,
    measure: Measure,
    layers: &LayerSet,
) {
    let kinds = [
        ProductKind::SourcePrediction,
        ProductKind::ObservationUpdated,
        ProductKind::DirectObservedNowcast,
        ProductKind::Fused,
        ProductKind::FinalizedReference,
    ];
    let mut present = Vec::new();
    let mut absent = Vec::new();
    for kind in kinds {
        if (kind == ProductKind::SourcePrediction && projected.source_prediction(measure).is_some())
            || (kind == ProductKind::DirectObservedNowcast
                && projected.direct_nowcast(measure).is_some())
            || projected.motions().iter().any(|f| f.product_kind == kind)
        {
            present.push(kind);
        } else {
            absent.push(kind.label().replace('_', " "));
        }
    }
    if present.is_empty() {
        ui.label("No scalar fields published.");
    }
    for row in present.chunks(if ui.available_width() > 760. { 2 } else { 1 }) {
        ui.columns(row.len(), |cols| {
            for (ui, kind) in cols.iter_mut().zip(row) {
                let h = (ui.available_width() * 0.38).clamp(100., 265.);
                product_card(ui, projected, *kind, clock, measure, layers, h);
            }
        });
    }
    if !absent.is_empty() {
        ui.weak(format!("Unavailable · {}", absent.join(", ")));
    }
}

pub(crate) fn lifecycle_details(ui: &mut Ui, projected: &Projected) {
    use eew_backend::lifecycle::LifecycleViewScope;
    section(ui, "Event lifecycle");
    note(
        ui,
        "Source solutions unavailable. Recorded leases have no client countdown; data age and host UTC quality are unqualified.",
    );
    if projected.lifecycle_views().is_empty() {
        note(ui, "No lifecycle owner view has been published.");
    }
    for projection in projected.lifecycle_views() {
        let view = &projection.view;
        ui.label(format!("Authority {}", view.authority_sha256.to_hex()));
        ui.label(format!(
            "Evidence: {:?}; journal generation {}; acknowledged commit {}",
            view.current_writer.evidence_class,
            view.journal_generation,
            view.acknowledged_head.sequence
        ));
        ui.label(format!(
            "Registration {}; checkpoint {}",
            view.registration_sha256.to_hex(),
            view.checkpoint_sha256.to_hex()
        ));
        if view.storage_faulted {
            note(
                ui,
                "Storage degraded: showing the last acknowledged state; verified reopen is required.",
            );
        }
        if view.lease_clock_faulted {
            note(
                ui,
                "Lease clock degraded: deadlines remain as recorded; expiry processing is unavailable.",
            );
        }
        match view.scope {
            LifecycleViewScope::ModeMismatch => note(
                ui,
                "Lifecycle records are unavailable in the current session mode.",
            ),
            LifecycleViewScope::PublicationBound => note(
                ui,
                "Lifecycle records exceed the configured publication bounds and are unavailable.",
            ),
            LifecycleViewScope::Admitted => {
                if projection.rows.is_empty() {
                    note(
                        ui,
                        "No event records are retained in the current owner cache.",
                    );
                }
                for row in &projection.rows {
                    ui.separator();
                    ui.label(format!(
                        "Event {} / revision {} — {} ({})",
                        row.event_sequence, row.revision, row.state, row.change
                    ));
                    if let Some(previous) = row.supersedes_revision {
                        ui.label(format!("Supersedes revision {previous}"));
                    }
                    ui.label(format!(
                        "Reported host UTC {}; clock epoch {}",
                        row.generated_utc, row.clock_epoch
                    ));
                    ui.label(format!(
                        "Recorded monotonic generation {} ns; expiry {} ns",
                        row.generated_monotonic_nanos, row.expiry_monotonic_nanos
                    ));
                    for parent in &row.parents {
                        ui.label(format!("Parent {parent}"));
                    }
                    for replacement in &row.replacements {
                        ui.label(format!("Replacement {replacement}"));
                    }
                    for reference in &row.evidence_refs {
                        ui.label(format!("Evidence {reference}"));
                    }
                }
            }
        }
    }
}

pub(crate) fn decision_details(
    ui: &mut Ui,
    projected: &Projected,
    viewport_rows: Option<&mut Vec<serde_json::Value>>,
) {
    show_decision_details(ui, projected, viewport_rows, false);
}

pub(crate) fn event_decision_details(ui: &mut Ui, projected: &Projected) -> bool {
    if !projected
        .decision_views()
        .iter()
        .flat_map(|view| &view.records)
        .any(|record| !record.basis.event_refs.is_empty())
    {
        return false;
    }
    show_decision_details(ui, projected, None, true);
    true
}

fn show_decision_details(
    ui: &mut Ui,
    projected: &Projected,
    mut viewport_rows: Option<&mut Vec<serde_json::Value>>,
    event_linked_only: bool,
) {
    use crate::projection::RegionalDecisionEnd;
    use eew_backend::decision::DecisionViewScope;
    section(
        ui,
        if event_linked_only {
            "Event-linked decision history"
        } else {
            "Local decision lifecycle"
        },
    );
    note(
        ui,
        "Recorded bookkeeping. Scientific policy and notifications unavailable. Policy references are unverified; data age and host UTC quality are unqualified. Recorded leases have no client countdown.",
    );
    if projected.decision_views().is_empty() {
        note(ui, "No decision owner view has been published.");
    }
    for projection in projected.decision_views() {
        let records = projection
            .records
            .iter()
            .filter(|record| !event_linked_only || !record.basis.event_refs.is_empty());
        if event_linked_only && records.clone().next().is_none() {
            continue;
        }
        let view = &projection.view;
        match projection.regional_end {
            Some(RegionalDecisionEnd::UpstreamClosed) => {
                note(
                    ui,
                    "Final regional decision cut. The producer confirmed upstream closure.",
                );
            }
            Some(RegionalDecisionEnd::UpstreamLost) => {
                note(
                    ui,
                    "Final regional decision cut. The producer recorded upstream loss.",
                );
            }
            Some(RegionalDecisionEnd::ClockRecovered) => {
                note(
                    ui,
                    "Final regional decision cut. The restarted producer retired the earlier clock epoch.",
                );
            }
            None => {}
        }
        ui.label(format!(
            "Decision authority {}; evidence {:?}; acknowledged commit {}",
            view.authority_sha256.to_hex(),
            view.current_writer.evidence_class,
            view.acknowledged_head.sequence
        ));
        ui.label(format!(
            "Registration {}; checkpoint {}",
            view.registration_sha256.to_hex(),
            view.checkpoint_sha256.to_hex()
        ));
        if view.storage_faulted {
            note(
                ui,
                "Decision storage degraded: showing the last acknowledged state; verified reopen is required.",
            );
        }
        if view.lease_clock_faulted {
            note(
                ui,
                "Decision lease clock degraded: deadlines remain as recorded; expiry processing is unavailable.",
            );
        }
        match view.scope {
            DecisionViewScope::ModeMismatch => note(
                ui,
                "Decision records are unavailable in the current session mode.",
            ),
            DecisionViewScope::PublicationBound => note(
                ui,
                "Decision records exceed the configured publication bounds and are unavailable.",
            ),
            DecisionViewScope::Admitted => {
                if projection.records.is_empty() {
                    note(
                        ui,
                        "No decision records are retained in the current owner cache.",
                    );
                }
                for record in records {
                    ui.separator();
                    let summary = ui.label(format!(
                        "Decision {} / revision {} — {:?} ({:?}); cause {:?}",
                        record.identity.decision_id.sequence,
                        record.identity.revision,
                        record.state,
                        record.action,
                        record.cause
                    ));
                    if let Some(rows) = viewport_rows.as_mut()
                        && summary.rect.is_positive()
                        && ui.is_visible()
                        && ui.clip_rect().contains_rect(summary.rect)
                    {
                        rows.push(serde_json::json!({
                            "identity": record.identity,
                            "registration_sha256": view.registration_sha256,
                            "acknowledged_head": view.acknowledged_head,
                            "checkpoint_sha256": view.checkpoint_sha256,
                            "evaluation_sha256": record.basis.evaluation_sha256,
                            "summary_rect_logical_points": [
                                summary.rect.min.x, summary.rect.min.y,
                                summary.rect.max.x, summary.rect.max.y,
                            ],
                        }));
                    }
                    if let Some(previous) = record.supersedes_revision {
                        ui.label(format!("Supersedes revision {previous}"));
                    }
                    ui.label(format!(
                        "Policy class {:?}; level {} (policy ordinal)",
                        record.basis.policy_class, record.level
                    ));
                    ui.label(format!(
                        "Policy {}; evaluation {}",
                        record.basis.policy_sha256.to_hex(),
                        record.basis.evaluation_sha256.to_hex()
                    ));
                    ui.label(format!(
                        "Reported host UTC {}; clock epoch {}",
                        eew_protocol::ProtocolTimestamp::from_utc(record.generated_at_utc.utc()),
                        record.clock_epoch_sha256.to_hex()
                    ));
                    ui.label(format!(
                        "Recorded monotonic generation {} ns; expiry {} ns",
                        record.generated_at_monotonic.nanos(),
                        record.expires_at_monotonic.nanos()
                    ));
                    for target in &record.basis.targets {
                        ui.label(format!(
                            "Target {}; snapshot {}",
                            target.identity_sha256.to_hex(),
                            target.snapshot_sha256.to_hex()
                        ));
                    }
                    for evidence in &record.basis.evidence_refs {
                        ui.label(format!("Evidence {}", evidence.to_hex()));
                    }
                    for event in &record.basis.event_refs {
                        ui.label(format!(
                            "Event reference authority {}; event {} / revision {}",
                            event.event_id.authority_sha256.to_hex(),
                            event.event_id.sequence,
                            event.revision
                        ));
                    }
                }
            }
        }
    }
}

/// Validated station detections and phase picks, without event aggregation.
fn station_product_details(ui: &mut Ui, projected: &Projected) {
    section(ui, "Station detections and phase picks");
    station_product_scope(ui, projected);

    if projected.detections().is_empty() && projected.picks().is_empty() {
        note(
            ui,
            "No current detection or phase-pick product has been published.",
        );
        return;
    }

    for detection in projected.detections() {
        detection_card(ui, detection);
        ui.add_space(rhythm::LABEL_GAP);
    }
    for pick in projected.picks() {
        pick_card(ui, pick);
        ui.add_space(rhythm::LABEL_GAP);
    }
}

/// The threshold provenance every product in view agrees on.
///
/// `None` when nothing is in view, and `Some(None)` when they disagree. The
/// section chip used to state "development thresholds" as a constant while the
/// cards below it read their real basis off each product and said "thresholds
/// unselected" -- two different claims about the same products, on one screen,
/// and the stronger of the two was the one that was wrong.
fn shared_threshold_basis(projected: &Projected) -> Option<Option<ThresholdBasis>> {
    let mut bases = projected
        .detections()
        .iter()
        .map(|detection| detection.payload.detector.threshold_basis)
        .chain(
            projected
                .picks()
                .iter()
                .map(|pick| pick.payload.picker.threshold_basis),
        );
    let first = bases.next()?;
    Some(if bases.all(|basis| basis == first) {
        first
    } else {
        // Deliberately collapsed to "unavailable" rather than to the weakest
        // of them. A screen showing two provenances has no single answer, and
        // naming one would be choosing which product the reader believes.
        None
    })
}

fn station_product_scope(ui: &mut Ui, projected: &Projected) {
    ui.horizontal_wrapped(|ui| {
        chip(ui, "station observation", Tone::Info);
        chip(ui, "no event association", Tone::Warn);
        match shared_threshold_basis(projected) {
            Some(basis) => chip(
                ui,
                threshold_basis_label(basis),
                threshold_basis_tone(basis),
            ),
            // Nothing in view, so there is no threshold provenance to state.
            // A chip here would describe products that are not on the screen.
            None => chip(ui, "no products in view", Tone::Info),
        }
        chip(ui, "no warning capability", Tone::Fail);
    });
    note(
        ui,
        "These records describe one station representation. The console does not associate, \
         locate, estimate magnitude, or issue a warning.",
    );
    ui.add_space(rhythm::CONTROL_GAP);
}

fn detection_card(ui: &mut Ui, product: &StationProduct<DetectionCandidate>) {
    let candidate = &product.payload;
    theme::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("DETECTION CANDIDATE")
                    .size(theme::SMALL_PT)
                    .color(paint(neutral::TEXT_PRIMARY)),
            );
            chip(
                ui,
                threshold_basis_label(candidate.detector.threshold_basis),
                threshold_basis_tone(candidate.detector.threshold_basis),
            );
            chip(ui, "no event", Tone::Warn);
            chip(ui, "no warning", Tone::Fail);
        });
        ui.add_space(rhythm::LABEL_GAP);
        field(ui, "Product", product.product_id.as_str());
        field(ui, "Envelope revision", &product.revision.get().to_string());
        field(ui, "Envelope lifecycle", lifecycle_label(product.lifecycle));
        field(ui, "Producer", &product.producer);
        field(ui, "Candidate", &candidate.candidate_id);
        field(
            ui,
            "Station",
            &format!("{}.{}", candidate.stream.network, candidate.stream.station),
        );
        field(ui, "Stream", &candidate.stream.canonical_source);
        field(
            ui,
            "Contributing sources",
            &empty_as_unavailable(&candidate.stream.contributing_sources),
        );
        field(ui, "Metadata epoch", &candidate.stream.metadata_epoch);
        field(ui, "First evidence", &utc(candidate.first_sample_utc));
        field(ui, "Latest evidence", &utc(candidate.latest_sample_utc));
        field(ui, "First crossing", &utc(candidate.first_crossing_utc));
        field(ui, "Created", &utc(candidate.created_at_utc));
        field(ui, "Detector", &candidate.detector.detector);
        field(ui, "Detector version", &candidate.detector.detector_version);
        field(
            ui,
            "Configuration",
            &candidate.detector.configuration_sha256,
        );
        field(
            ui,
            "Threshold version",
            &candidate.detector.threshold_version,
        );
        field(
            ui,
            "Characteristic / threshold",
            &format!(
                "{:.6} / {:.6}",
                candidate.characteristic_value, candidate.threshold
            ),
        );
        field(
            ui,
            "Peak characteristic",
            &format!("{:.6}", candidate.peak_characteristic_value),
        );
        field(ui, "Eligibility", eligibility_label(candidate.eligibility));
        field(
            ui,
            "Eligibility reasons",
            &debug_list(&candidate.eligibility_reasons),
        );
        field(ui, "Input condition", &condition_label(candidate));
        field(ui, "Pipeline", &candidate.lineage.pipeline_identity);
        field(
            ui,
            "Representation",
            &format!(
                "{} @ {} Hz; response corrected {}; canonical orientation {}",
                candidate.lineage.unit,
                candidate.lineage.sample_rate_hz,
                yes_no(candidate.lineage.response_corrected),
                yes_no(candidate.lineage.canonical_orientation)
            ),
        );
        field(
            ui,
            "Reset lineage",
            &empty_as_unavailable(&candidate.lineage.reset_reasons),
        );
        match &candidate.timing {
            Some(timing) => station_timing_fields(ui, timing),
            None => {
                field(
                    ui,
                    "Legacy nested arrival-to-product",
                    &duration(candidate.latency.observation_wait_nanos),
                );
                field(
                    ui,
                    "Legacy preprocessing",
                    &duration(candidate.latency.preprocessing_nanos),
                );
                field(ui, "Legacy queue", &duration(candidate.latency.queue_nanos));
                field(
                    ui,
                    "Legacy adapter compute",
                    &duration(candidate.latency.compute_nanos),
                );
            }
        }
    });
}

fn pick_card(ui: &mut Ui, product: &StationProduct<PhasePick>) {
    let pick = &product.payload;
    theme::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("PHASE PICK")
                    .size(theme::SMALL_PT)
                    .color(paint(neutral::TEXT_PRIMARY)),
            );
            chip(ui, phase_label(pick.family), Tone::Info);
            chip(
                ui,
                pick_state_label(pick.state),
                pick_state_tone(pick.state),
            );
            chip(
                ui,
                threshold_basis_label(pick.picker.threshold_basis),
                threshold_basis_tone(pick.picker.threshold_basis),
            );
            chip(ui, "no event", Tone::Warn);
            chip(ui, "no warning", Tone::Fail);
        });
        ui.add_space(rhythm::LABEL_GAP);
        field(ui, "Product", product.product_id.as_str());
        field(ui, "Envelope revision", &product.revision.get().to_string());
        field(ui, "Envelope lifecycle", lifecycle_label(product.lifecycle));
        field(ui, "Producer", &product.producer);
        field(ui, "Pick", &pick.pick_id);
        field(ui, "Candidate", &pick.candidate_id);
        field(ui, "Onset", &utc(pick.onset_utc));
        field(ui, "Uncertainty", &uncertainty_label(pick.uncertainty));
        field(ui, "Confidence", &confidence_label(pick));
        field(ui, "Polarity", polarity_label(pick.polarity));
        field(ui, "Component evidence", &component_evidence_label(pick));
        field(ui, "Picker", &pick.picker.algorithm);
        field(ui, "Picker version", &pick.picker.algorithm_version);
        field(ui, "Threshold version", &pick.picker.threshold_version);
        match &pick.picker.refiner {
            Some(refiner) => {
                field(ui, "Refiner", &refiner.algorithm);
                field(ui, "Refiner version", &refiner.algorithm_version);
                field(ui, "Refiner configuration", &refiner.configuration_version);
                field(
                    ui,
                    "Refiner threshold basis",
                    threshold_basis_label(refiner.threshold_basis),
                );
            }
            None => field(ui, "Refiner", "unavailable in payload schema"),
        }
        match &pick.timing {
            Some(timing) => {
                station_timing_fields(ui, &timing.station_processing);
                field(
                    ui,
                    "Refinement observation wait",
                    &format!("{} ns", timing.refinement_observation_wait.nanos()),
                );
            }
            None => field(
                ui,
                "Legacy refinement wait",
                &duration(pick.refinement_wait_nanos),
            ),
        }
        field(
            ui,
            "State reason",
            pick.state_reason.as_deref().unwrap_or(format::UNAVAILABLE),
        );
    });
}

fn utc(timestamp: eew_domain::UtcTimestamp) -> String {
    eew_protocol::ProtocolTimestamp::from_utc(timestamp).to_string()
}

const fn threshold_basis_label(basis: Option<ThresholdBasis>) -> &'static str {
    match basis {
        Some(ThresholdBasis::Unselected) => "thresholds unselected",
        Some(ThresholdBasis::Synthetic) => "synthetic thresholds",
        Some(ThresholdBasis::Development) => "development thresholds",
        Some(ThresholdBasis::ProtectedFrozen) => "protected-frozen thresholds",
        None => "threshold basis unavailable",
    }
}

const fn threshold_basis_tone(basis: Option<ThresholdBasis>) -> Tone {
    match basis {
        Some(ThresholdBasis::ProtectedFrozen) => Tone::Info,
        Some(
            ThresholdBasis::Unselected | ThresholdBasis::Synthetic | ThresholdBasis::Development,
        )
        | None => Tone::Warn,
    }
}

const fn eligibility_label(eligibility: Eligibility) -> &'static str {
    match eligibility {
        Eligibility::Eligible => "eligible",
        Eligibility::DetectOnly => "detect only",
        Eligibility::Excluded => "excluded",
    }
}

fn debug_list<T: std::fmt::Debug>(values: &[T]) -> String {
    if values.is_empty() {
        return format::UNAVAILABLE.to_owned();
    }
    values
        .iter()
        .map(|value| format!("{value:?}").to_lowercase())
        .collect::<Vec<_>>()
        .join(", ")
}

fn empty_as_unavailable(values: &[String]) -> String {
    if values.is_empty() {
        format::UNAVAILABLE.to_owned()
    } else {
        values.join(", ")
    }
}

fn condition_label(candidate: &DetectionCandidate) -> String {
    let condition = candidate.condition;
    let mut labels = Vec::new();
    for (present, label) in [
        (condition.gap, "gap"),
        (condition.overlap, "overlap"),
        (condition.clipped, "clipped"),
        (condition.saturated, "saturated"),
        (condition.warming_up, "warming up"),
        (condition.degraded, "degraded"),
    ] {
        if present {
            labels.push(label);
        }
    }
    if labels.is_empty() {
        "nominal".to_owned()
    } else {
        labels.join(", ")
    }
}

fn duration(nanos: Option<u64>) -> String {
    nanos.map_or_else(
        || format::UNAVAILABLE.to_owned(),
        |value| format!("{value} ns"),
    )
}

fn station_timing_fields(ui: &mut Ui, timing: &StationProcessingTiming) {
    for (label, nanos) in [
        (
            "Observation accumulation",
            timing.observation_accumulation.duration.nanos(),
        ),
        (
            "Preprocessing compute",
            timing.preprocessing_compute.duration.nanos(),
        ),
        ("Adapter handoff", timing.adapter_handoff.duration.nanos()),
        ("Adapter compute", timing.adapter_compute.duration.nanos()),
        (
            "Arrival to completed product",
            timing.arrival_to_product.duration.nanos(),
        ),
    ] {
        field(ui, label, &format!("{nanos} ns"));
    }
}

const fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

const fn phase_label(family: PhaseFamily) -> &'static str {
    match family {
        PhaseFamily::P => "P family",
        PhaseFamily::S => "S family",
        PhaseFamily::Indeterminate => "phase indeterminate",
    }
}

const fn pick_state_label(state: PickState) -> &'static str {
    match state {
        PickState::Preliminary => "preliminary",
        PickState::Refined => "refined",
        PickState::Retracted => "retracted",
        PickState::Expired => "expired",
    }
}

const fn pick_state_tone(state: PickState) -> Tone {
    match state {
        PickState::Preliminary => Tone::Warn,
        PickState::Refined => Tone::Info,
        PickState::Retracted | PickState::Expired => Tone::Fail,
    }
}

fn uncertainty_label(uncertainty: OnsetUncertainty) -> String {
    match uncertainty {
        OnsetUncertainty::StandardDeviationSeconds { seconds } => {
            format!("standard deviation {seconds:.6} s")
        }
        OnsetUncertainty::IntervalSeconds { earlier, later } => {
            format!("-{earlier:.6} / +{later:.6} s")
        }
        OnsetUncertainty::Categorical { quality } => {
            format!("categorical {}", format!("{quality:?}").to_lowercase())
        }
        OnsetUncertainty::Unavailable => "unavailable".to_owned(),
    }
}

fn confidence_label(pick: &PhasePick) -> String {
    match pick.confidence.calibration_version.as_deref() {
        Some(version) => format!("{:.6}; calibrated {version}", pick.confidence.score),
        None => format!("{:.6}; uncalibrated score", pick.confidence.score),
    }
}

const fn polarity_label(polarity: Polarity) -> &'static str {
    match polarity {
        Polarity::Up => "up",
        Polarity::Down => "down",
        Polarity::Undetermined => "undetermined",
        Polarity::NotSupported => "not supported",
    }
}

fn component_evidence_label(pick: &PhasePick) -> String {
    format!(
        "vertical {}; horizontal {}; polarization {}; amplitude evolution {}",
        yes_no(pick.evidence.vertical_available),
        yes_no(pick.evidence.horizontal_available),
        yes_no(pick.evidence.polarization_used),
        yes_no(pick.evidence.amplitude_evolution_used)
    )
}

/// Every product the backend holds, drawn or not.
///
/// The panels above show what this console can render. This shows what it was
/// sent. Campaign section 9.1 requires the client to accept the whole product
/// set — detections, picks, hypotheses, magnitude state, intensity, and
/// experimental decisions — before any of it can be produced; a kind that
/// arrives with no view is listed here rather than dropped, so the first real
/// one is visible on the day it appears instead of silently absent.
fn product_ledger(ui: &mut Ui, projected: &Projected) {
    section(ui, "Products held");
    let current = projected.current();
    if current.is_empty() {
        note(ui, "The backend holds no current product.");
    } else {
        for held in &current {
            theme::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(kind_label(held.kind))
                            .size(theme::SMALL_PT)
                            .color(paint(neutral::TEXT_PRIMARY)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // Said on every row, because "not drawn" is the state a
                        // reader is most likely to mistake for "not sent".
                        if held.decode_failed {
                            chip(ui, "payload refused", Tone::Fail);
                        } else if held.drawn {
                            chip(ui, "drawn", Tone::Info);
                        } else if held.display_withheld_reason.is_some() {
                            chip(ui, "display withheld", Tone::Warn);
                        } else {
                            chip(ui, "held, no view", Tone::Warn);
                        }
                    });
                });
                ui.add_space(rhythm::LABEL_GAP);
                field(ui, "Product", held.product_id.as_str());
                field(ui, "Revision", &held.revision.get().to_string());
                field(ui, "Lifecycle", lifecycle_label(held.lifecycle));
                if let Some(reason) = &held.display_withheld_reason {
                    note(ui, reason);
                }
                field(ui, "Producer", &held.producer);
                field(ui, "Payload schema", &held.payload_schema_version);
            });
            ui.add_space(rhythm::LABEL_GAP);
        }
    }

    // Disagreement is shown, never resolved. This console has no basis for
    // preferring one component's answer to another's, and choosing quietly
    // would hide that a choice was made.
    let contested = projected.contested_kinds();
    if !contested.is_empty() {
        ui.add_space(rhythm::LABEL_GAP);
        note(
            ui,
            &format!(
                "More than one producer published: {}. Both are held; this console does not \
                 choose between them.",
                contested
                    .iter()
                    .map(|kind| kind_label(*kind))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }

    let withdrawn = projected.withdrawn();
    if !withdrawn.is_empty() {
        section(ui, "Withdrawn");
        note(
            ui,
            "Retained with the producer's reason. A value that was on the screen \
             and then was not is a different event from one that never arrived.",
        );
        ui.add_space(rhythm::LABEL_GAP);
        for held in withdrawn {
            theme::card(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(kind_label(held.kind))
                            .size(theme::SMALL_PT)
                            .color(paint(neutral::TEXT_PRIMARY)),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        chip(ui, lifecycle_label(held.lifecycle), Tone::Fail);
                    });
                });
                ui.add_space(rhythm::LABEL_GAP);
                field(ui, "Product", held.product_id.as_str());
                field(ui, "Revision", &held.revision.get().to_string());
                field(
                    ui,
                    "Reason",
                    held.status_reason
                        .as_deref()
                        .or(held.display_withheld_reason.as_deref())
                        .unwrap_or(format::UNAVAILABLE),
                );
            });
            ui.add_space(rhythm::LABEL_GAP);
        }
    }
}

fn kind_label(kind: eew_protocol::ProductKind) -> String {
    format!("{kind:?}")
        .chars()
        .enumerate()
        .flat_map(|(index, character)| {
            if character.is_uppercase() && index > 0 {
                vec![' ', character]
            } else {
                vec![character]
            }
        })
        .collect::<String>()
        .to_uppercase()
}

const fn lifecycle_label(lifecycle: eew_protocol::Lifecycle) -> &'static str {
    match lifecycle {
        eew_protocol::Lifecycle::Active => "active",
        eew_protocol::Lifecycle::Final => "final",
        eew_protocol::Lifecycle::Cancelled => "cancelled",
        eew_protocol::Lifecycle::Expired => "expired",
    }
}

fn product_card(
    ui: &mut Ui,
    projected: &Projected,
    kind: ProductKind,
    clock_s: f64,
    measure: Measure,
    layers: &LayerSet,
    height: f32,
) {
    theme::card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(kind.label().replace('_', " "))
                    .size(theme::SMALL_PT)
                    .color(paint(neutral::TEXT_PRIMARY)),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kind.is_review_only() {
                    chip(ui, "review only", Tone::Fail);
                }
            });
        });
        note(ui, Basis::for_product(kind).label());
        ui.add_space(rhythm::LABEL_GAP);

        let direct = (kind == ProductKind::DirectObservedNowcast)
            .then(|| projected.direct_nowcast(measure))
            .flatten();
        let source = (kind == ProductKind::SourcePrediction)
            .then(|| projected.source_prediction(measure))
            .flatten();
        let grid = projected
            .motions()
            .into_iter()
            .find(|candidate| candidate.product_kind == kind);
        if direct.is_none() && source.is_none() && grid.is_none() {
            ui.weak("Unavailable");
            return;
        }
        // Each preview retains its own native grid and spatial support.
        let preview = |ui: &mut Ui| {
            let (rect, response) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), height),
                egui::Sense::hover(),
            );
            let viewport = VizRect::new(rect.min.x, rect.min.y, rect.width(), rect.height());
            let thumbnail = crate::scene::build_product_preview(
                projected,
                kind,
                viewport,
                ui.ctx().pixels_per_point(),
                clock_s,
                measure,
                layers,
            );
            let accessible_thumbnail = match &thumbnail {
            Ok(_) => "Scientific product map thumbnail. Regional fitted display; no basemap; camera state is presentation only.".to_owned(),
            Err(error) => format!("Scientific product map thumbnail unavailable. {error}"),
        };
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Label,
                    true,
                    accessible_thumbnail.clone(),
                )
            });
            match thumbnail {
                Ok(scene) => paint_surface(&ui.painter_at(rect), &scene),
                Err(error) => {
                    ui.painter_at(rect).text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        error.to_string(),
                        FontId::new(theme::SMALL_PT, FontFamily::Proportional),
                        paint(neutral::TEXT_SECONDARY),
                    );
                }
            }
        };
        let readings = |ui: &mut Ui| {
            if let Some(frame) = direct {
                field(
                    ui,
                    "Measure",
                    &format!("{} {}", frame.measure.label(), frame.measure.units()),
                );
                field(
                    ui,
                    "Cells reported",
                    &format!(
                        "{} / {}",
                        frame.cells.iter().filter(|c| c.value_si.is_some()).count(),
                        frame.cells.len()
                    ),
                );
                field(ui, "Model", &frame.model_id);
                field(ui, "Uncertainty", "unknown spatial and total uncertainty");
                note(
                    ui,
                    "Experimental local envelope; correlated windows; no warning capability.",
                );
                return;
            }
            if let Some(source) = source {
                field(
                    ui,
                    "Measure",
                    &format!("{:?} {}", source.measure, source.units),
                );
                field(
                    ui,
                    "Cells reported",
                    &format!(
                        "{} / {}",
                        source
                            .cells
                            .iter()
                            .filter(|c| c.prediction.is_some())
                            .count(),
                        source.cells.len()
                    ),
                );
                field(ui, "Model", &source.config.model_id);
                field(
                    ui,
                    "Uncertainty",
                    "conditional model scatter; total uncertainty unknown",
                );
                note(ui, &source.qualification);
                return;
            }
            let Some(grid) = grid else {
                return;
            };
            let supported = grid.supported_cell_count();
            let total = grid.grid.cell_count();
            field(ui, "Measure", &format!("{} {}", grid.measure, grid.units));
            field(ui, "Cells reported", &format!("{supported} / {total}"));
            field(ui, "Model", &grid.model_id);
            ui.horizontal(|ui| {
                chip(ui, &grid.qualification.replace('_', " "), Tone::Warn);
            });
        };
        if ui.available_width() > 600. {
            ui.columns(2, |columns| {
                preview(&mut columns[0]);
                readings(&mut columns[1]);
            });
        } else {
            preview(ui);
            ui.add_space(rhythm::LABEL_GAP);
            readings(ui);
        }
    });
}

/// Read-only original inputs and field diagnostics; the console computes no envelope.
fn direct_nowcast_details(ui: &mut Ui, projected: &Projected) {
    if projected.direct_nowcasts().is_empty() {
        return;
    }
    section(ui, "Direct observed-motion nowcast provenance");
    for product in projected.direct_nowcasts() {
        let frame = &product.payload;
        egui::CollapsingHeader::new(format!("{} · revision {}", frame.measure.label(), frame.revision))
            .id_salt(&frame.product_id).show(ui, |ui| {
                note(ui, &frame.qualification);
                field(ui, "Configuration SHA-256", &frame.configuration_sha256);
                field(ui, "Spatial operator", &format!("radius {} km; distance exponent {}; extrapolation beyond {} km", frame.config.radius_km, frame.config.decay_exponent, frame.config.extrapolation_radius_km));
                field(ui, "Maximum data age", &format!("{} ns", frame.config.maximum_data_age_nanos));
                field(ui, "Availability / expiry UTC ns", &format!("{} / {}", frame.available_at_unix_nanos, frame.expiry_unix_nanos));
                for (index,input) in frame.inputs.iter().enumerate() {
                    egui::CollapsingHeader::new(format!("Input {index}: {} revision {}", input.motion.observation_id, input.revision))
                        .id_salt((&frame.product_id,index)).show(ui, |ui| {
                            field(ui, "Original payload SHA-256", &input.payload_sha256);
                            field(ui, "Site / component group", &format!("{} / {}",input.site_id,input.motion.component_group));
                            field(ui, "Quality / clipping / clock accuracy", &format!("{} / {:?} / {}",input.motion.quality,input.motion.clipped,input.motion.source_clock_accuracy));
                            // Full typed original input includes source, provider, epochs,
                            // units, causal boundaries, delays and unavailable reasons.
                            match serde_json::to_string_pretty(&input.motion) {
                                Ok(text) => {ui.label(RichText::new(text).monospace());}
                                Err(error) => note(ui,&error.to_string()),
                            }
                        });
                }
                egui::CollapsingHeader::new("Cell values, support and optional relation-only MMI")
                    .id_salt((&frame.product_id,"cells")).show(ui,|ui| {
                        for (index,cell) in frame.cells.iter().enumerate() {
                            ui.label(format!("cell {index}: value SI {:?}; sigma ln unknown; contributing inputs {:?}; winning {:?}; oldest age ns {:?}; nearest km {:?}; clipping {:?}; extrapolated {}; MMI {:?} (conversion scatter only; total MMI sigma unknown)",cell.value_si,cell.contributing_inputs,cell.winning_input,cell.oldest_data_age_nanos,cell.nearest_eligible_input_km,cell.clipped,cell.extrapolated,cell.mmi));
                        }
                    });
            });
    }
}

/// Inspect original source, named reference assumptions and per-cell outcomes.
fn source_prediction_details(ui: &mut Ui, projected: &Projected) {
    if projected.source_predictions().is_empty() {
        return;
    }
    section(ui, "Source prediction reference scenarios");
    for product in projected.source_predictions() {
        let field_product = &product.payload;
        egui::CollapsingHeader::new(format!("{:?} · revision {}",field_product.measure,field_product.revision))
            .id_salt(&field_product.product_id).show(ui,|ui| {
                note(ui,&field_product.qualification);
                field(ui,"Model",&field_product.config.model_id);
                field(ui,"Component / units",&format!("{} / {}",field_product.component,field_product.units));
                field(ui,"Source revision / payload SHA-256",&format!("{}:{} / {}",field_product.source.product_id,field_product.source.revision,field_product.source_payload_sha256));
                field(ui,"Original magnitude",&format!("{:?}",field_product.source.magnitude));
                field(ui,"Reference site scenario",&format!("{}; Vs30 {} m/s",field_product.config.reference_site.label,field_product.config.reference_site.vs30_mps));
                field(ui,"Region / distance basis / fault style",&format!("{:?} / {:?} / {:?}",field_product.config.region,field_product.config.distance_basis,field_product.config.fault_style));
                field(ui,"Configuration / coefficient bits SHA-256",&format!("{} / {}",field_product.configuration_sha256,field_product.coefficient_bits_sha256));
                field(ui,"Source publication / expiry replay seconds",&format!("{} / {:?}",field_product.source.generated_time_s,field_product.source.expiry_time_s));
                egui::CollapsingHeader::new("Native grid and conditional cell values")
                    .id_salt((&field_product.product_id,"cells")).show(ui,|ui| {
                        field(ui,"Grid",&format!("{}; {} rows × {} columns",field_product.config.grid.grid_id,field_product.config.grid.rows(),field_product.config.grid.columns()));
                        for (index,cell) in field_product.cells.iter().enumerate() {
                            ui.label(format!("cell {index}: point-projection distance km {:?}; unavailable {:?}; prediction {:?}; total uncertainty unknown",cell.point_surface_projection_distance_km,cell.unavailable_reason,cell.prediction));
                        }
                    });
            });
    }
}

fn source_intensity_details(ui: &mut Ui, projected: &Projected) {
    if projected.source_intensities().is_empty() {
        return;
    }
    section(ui, "Conditional source intensity");
    for product in projected.source_intensities() {
        let intensity = &product.payload;
        let prediction = &intensity.input_prediction;
        egui::CollapsingHeader::new(format!("MMI from {:?} · revision {}",prediction.measure,intensity.revision))
            .id_salt(&intensity.product_id).show(ui,|ui| {
                note(ui,&intensity.qualification);
                field(ui,"Prediction parent / payload SHA-256",&format!("{}:{} / {}",prediction.product_id,prediction.revision,intensity.input_prediction_payload_sha256));
                field(ui,"Component relation / GMICE",&format!("{} / {}",intensity.config.component_model_id,intensity.config.gmice_model_id));
                field(ui,"Region / rupture-distance scenario",&format!("{:?} / {:?}",intensity.config.region,intensity.config.distance_basis));
                field(ui,"Native grid",&format!("{}; {} rows × {} columns",prediction.config.grid.grid_id,prediction.config.grid.rows(),prediction.config.grid.columns()));
                field(ui,"Source publication / expiry replay seconds",&format!("{} / {:?}",prediction.source.generated_time_s,prediction.source.expiry_time_s));
                field(ui,"Configuration / component / GMICE coefficient SHA-256",&format!("{} / {} / {}",intensity.configuration_sha256,intensity.component_coefficient_bits_sha256,intensity.gmice_coefficient_bits_sha256));
                field(ui,"Uncertainty","Input-model ln scatter, component ln scatter and GMICE MMI scatter are separate; correlation and total uncertainty unknown");
                for (index,(cell,input)) in intensity.cells.iter().zip(&prediction.cells).enumerate() {
                    ui.label(format!("cell {index}: point rupture km {:?}; MMI {:?}; component {:?}; input model ln sigma {:?}; unavailable {:?}",cell.point_hypocentral_rupture_distance_km,cell.estimate,cell.component_conversion,input.prediction.as_ref().map(|p|p.model_aleatory_sigma_ln),cell.unavailable_reason));
                }
            });
    }
}

/// Every station observation, section 8.1's observation surface.
pub fn stations(
    ui: &mut Ui,
    projected: &Projected,
    clock_s: f64,
    selected: Option<&eew_protocol::OpaqueId>,
    selected_field: Option<&Selection>,
) -> Option<eew_protocol::OpaqueId> {
    let choice = crate::motion_ui::selector(ui, projected, selected);
    station_records(ui, projected, clock_s, selected_field);
    choice
}

enum StationArrivalScope {
    Automatic,
    Exact(String),
    Ambiguous,
    Unavailable,
}

impl StationArrivalScope {
    fn selected(projected: &Projected, selected_field: Option<&Selection>) -> Self {
        let mut current_sources = projected.current_source_revisions();
        if let Some((id, revision)) = selected_field.and_then(Selection::original_source_revision) {
            return if current_sources.any(|source| source == (id, revision)) {
                Self::Exact(format!("{id}:{revision}"))
            } else {
                Self::Unavailable
            };
        }
        let Some(id) = projected.map_source.as_deref() else {
            return Self::Automatic;
        };
        let mut revisions = current_sources
            .filter(|(source, _)| *source == id)
            .map(|(_, revision)| revision);
        let Some(revision) = revisions.next() else {
            return Self::Unavailable;
        };
        if revisions.any(|other| other != revision) {
            Self::Ambiguous
        } else {
            Self::Exact(format!("{id}:{revision}"))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum StationArrival {
    Unavailable,
    Ambiguous,
    Nominal(f64),
}

fn station_arrivals(
    fields: &[&ArrivalField],
    point: &GeoPoint,
    scope: &StationArrivalScope,
) -> [(Phase, StationArrival); 2] {
    let empty = match scope {
        StationArrivalScope::Ambiguous => StationArrival::Ambiguous,
        _ => StationArrival::Unavailable,
    };
    let mut arrivals = [(Phase::P, empty), (Phase::S, empty)];
    if matches!(
        scope,
        StationArrivalScope::Ambiguous | StationArrivalScope::Unavailable
    ) {
        return arrivals;
    }
    let mut source = None;
    let mut competing_sources = false;
    for field in fields {
        if matches!(scope, StationArrivalScope::Exact(id) if id != &field.source_revision_id) {
            continue;
        }
        let Some((_, _, cell)) = NativeField::Arrival(field).cell(point) else {
            continue;
        };
        let Some(&nominal) = field.nominal_s.get(cell) else {
            continue;
        };
        if !nominal.is_finite() || nominal >= f64::MAX {
            continue;
        }
        let reference = field.source_revision_id.as_str();
        competing_sources |= *source.get_or_insert(reference) != reference;
        for (phase, arrival) in &mut arrivals {
            if *phase == field.phase {
                *arrival = if *arrival == StationArrival::Unavailable {
                    StationArrival::Nominal(nominal)
                } else {
                    StationArrival::Ambiguous
                };
            }
        }
    }
    if competing_sources {
        for (_, arrival) in &mut arrivals {
            if matches!(arrival, StationArrival::Nominal(_)) {
                *arrival = StationArrival::Ambiguous;
            }
        }
    }
    arrivals
}

fn station_records(
    ui: &mut Ui,
    projected: &Projected,
    clock_s: f64,
    selected_field: Option<&Selection>,
) {
    if !projected.station_motion().is_empty() {
        egui::CollapsingHeader::new("Original observation records and timing")
            .id_salt("station-original-motion-records")
            .show(ui, |ui| station_motion_observations(ui, projected, clock_s));
    }
    station_mmi_observations(ui, projected, clock_s);
    post_event_reviews(ui, projected);
    egui::CollapsingHeader::new("Detection and pick history")
        .id_salt("station-detection-history")
        .default_open(projected.station_motion().is_empty() && projected.station_mmi().is_empty())
        .show(ui, |ui| station_detection_history(ui, projected));
    let stations = projected.stations();
    if stations.is_empty() {
        if projected.station_motion().is_empty()
            && projected.station_mmi().is_empty()
            && projected.post_event_reviews().is_empty()
        {
            ui.add_space(rhythm::SECTION_GAP);
            section(ui, "Ground-motion station observations");
            note(ui, "No station reported in this run.");
        }
        return;
    }
    ui.add_space(rhythm::SECTION_GAP);
    section(ui, "Ground-motion station observations");
    note(
        ui,
        &format!(
            "{} stations \u{b7} bundled synthetic values",
            stations.len()
        ),
    );
    ui.add_space(rhythm::CONTROL_GAP);

    let arrival_fields = projected.arrival_fields();
    let arrival_scope = StationArrivalScope::selected(projected, selected_field);

    egui::Grid::new("station-table")
        .num_columns(7)
        .striped(true)
        .spacing(egui::vec2(rhythm::SECTION_GAP, 6.0))
        .show(ui, |ui| {
            for heading in ["Station", "Value", "sigma ln", "Age", "Quality", "P", "S"] {
                ui.label(
                    RichText::new(heading.to_uppercase())
                        .size(10.0)
                        .color(paint(neutral::TEXT_TERTIARY)),
                );
            }
            ui.end_row();

            for observation in stations {
                let mono = |text: String| {
                    RichText::new(text)
                        .font(FontId::new(theme::MONO_PT, FontFamily::Monospace))
                        .color(paint(neutral::TEXT_PRIMARY))
                };
                ui.label(mono(observation.station_id.clone()));
                ui.label(mono(format!(
                    "{:.2} {}",
                    observation.value, observation.units
                )));
                ui.label(mono(format!("{:.2}", observation.sigma_ln)));
                ui.label(mono(format::age(observation.data_age_s)));
                chip(
                    ui,
                    &observation.quality,
                    if observation.quality == "ok" {
                        Tone::Ok
                    } else {
                        Tone::Warn
                    },
                );

                for (phase, arrival) in
                    station_arrivals(&arrival_fields, &observation.location, &arrival_scope)
                {
                    let text = match arrival {
                        StationArrival::Unavailable => format::UNAVAILABLE.to_owned(),
                        StationArrival::Ambiguous => "Ambiguous".to_owned(),
                        StationArrival::Nominal(seconds) => {
                            format::Arrival::classify(seconds, clock_s, None).render(phase.label())
                        }
                    };
                    ui.label(
                        RichText::new(text)
                            .font(FontId::new(theme::MONO_PT, FontFamily::Monospace))
                            .color(paint(neutral::TEXT_SECONDARY)),
                    );
                }
                ui.end_row();
            }
        });

    ui.add_space(rhythm::SECTION_GAP);
    // An archive session and the bundled demo produce empty tables for opposite
    // reasons, and saying the wrong one is a false statement about where the
    // absence came from.
    note(
        ui,
        if projected.session().is_some() {
            "This run publishes no station-state product. Station detections, \
             phase picks and source estimates have separate product views."
        } else {
            "These are fixture values from the bundled scenario. \
             No instrument produced them."
        },
    );
}

fn post_event_reviews(ui: &mut Ui, projected: &Projected) {
    if projected.post_event_reviews().is_empty() {
        return;
    }
    section(ui, "Post-session station review — final / review only");
    note(ui, eew_products::post_event::QUALIFICATION);
    for item in projected.post_event_reviews() {
        let review = &item.payload;
        egui::CollapsingHeader::new(format!(
            "{} · {} · final review",
            review.station_id, review.component_group
        ))
        .id_salt(item.product_id.as_str())
        .default_open(true)
        .show(ui, |ui| {
            field(ui, "Review product", item.product_id.as_str());
            field(ui, "Session", &review.session_id);
            field(
                ui,
                "Original session interval (UTC ns)",
                &format!(
                    "{} to {} exclusive",
                    review.session_start_utc.unix_nanos(),
                    review.session_end_exclusive_utc.unix_nanos()
                ),
            );
            field(
                ui,
                "Review available (UTC ns)",
                &review.available_at_utc.unix_nanos().to_string(),
            );
            field(
                ui,
                "Retained windows / unavailable PGA / PGV",
                &format!(
                    "{} / {} / {}",
                    review.counts.windows,
                    review.counts.pga_unavailable,
                    review.counts.pgv_unavailable
                ),
            );
            field(
                ui,
                "Clipped / clipping unknown / conversion resets",
                &format!(
                    "{} / {} / {}",
                    review.counts.clipped,
                    review.counts.clipping_unknown,
                    review.counts.conversion_resets
                ),
            );
            field(
                ui,
                "Whole-run unavailable windows / refused / unnormalized records",
                &format!(
                    "{} / {} / {}",
                    review.run_unavailable_windows,
                    review.run_refused_records,
                    review.run_not_normalized_records
                ),
            );
            field(
                ui,
                "Original-window manifest SHA-256",
                &review.input_manifest_sha256,
            );
            for (label, units, peak) in [("PGA", "m/s²", &review.pga), ("PGV", "m/s", &review.pgv)]
            {
                ui.label(label);
                if let Some(peak) = peak {
                    let Ok(input) = peak.observation() else {
                        continue;
                    };
                    field(
                        ui,
                        "Larger-horizontal retained maximum",
                        &format!("{:.6e} {units}", peak.horizontal_amplitude_si),
                    );
                    field(
                        ui,
                        "Original product / revision",
                        &format!("{} / {}", peak.input_product_id, peak.input_revision),
                    );
                    field(
                        ui,
                        "Original availability / effective UTC ns",
                        &format!(
                            "{} / {}",
                            peak.input_created_utc.unix_nanos(),
                            peak.input_effective_utc.unix_nanos()
                        ),
                    );
                    field(ui, "Original payload SHA-256", &peak.input_payload_sha256);
                    field(
                        ui,
                        "Original physical units / clipping",
                        &format!("{:?} / {:?}", input.input_unit, input.clipped),
                    );
                } else {
                    note(
                        ui,
                        "Unavailable: no non-clipped supported causal window; absence is not zero.",
                    );
                }
            }
        });
    }
}

fn station_motion_observations(ui: &mut Ui, projected: &Projected, clock_s: f64) {
    if projected.station_motion().is_empty() {
        return;
    }
    section(ui, "Observed station PGA / PGV");
    note(
        ui,
        "Experimental finite-window values in 0.5–20 Hz. Source independent; unknown calibrated uncertainty and source-clock accuracy. These station points are not an intensity field.",
    );
    for item in projected.station_motion() {
        let motion = &item.payload;
        egui::CollapsingHeader::new(format!(
            "{} {} · PGA {} · PGV {}",
            motion.station_id,
            motion.component_group,
            motion_value(&motion.pga),
            motion_value(&motion.pgv)
        ))
        .id_salt(item.product_id.as_str())
        .show(ui, |ui| {
            field(ui, "Revision", &item.revision.get().to_string());
            field(ui, "Producer", &item.producer);
            field(ui, "Available UTC", &motion_utc(motion.available_at_utc));
            field(
                ui,
                "Conversion history reset",
                motion.conversion_reset.as_deref().unwrap_or("None"),
            );
            field(ui, "Provider", &motion.waveform_provider);
            field(ui, "Endpoint", &motion.waveform_endpoint);
            field(ui, "Evidence", &motion.evidence_class);
            field(ui, "Quality", &motion.quality);
            field(
                ui,
                "Amplitude recommendation",
                &motion.amplitude_recommendation,
            );
            field(
                ui,
                "Clipping",
                match motion.clipped {
                    Some(true) => "Detected",
                    Some(false) => "Not detected by declared assessment",
                    None => "Unknown",
                },
            );
            field(ui, "Clock accuracy", &motion.source_clock_accuracy);
            if let Some(location) = motion.location {
                field(
                    ui,
                    "Metadata position",
                    &format!(
                        "{:.5}, {:.5}",
                        location.latitude_deg(),
                        location.longitude_deg()
                    ),
                );
            }
            for (name, measurement) in [("PGA", &motion.pga), ("PGV", &motion.pgv)] {
                ui.add_space(rhythm::CONTROL_GAP);
                field(ui, name, &motion_value(measurement));
                field(ui, "Processing", &measurement.method);
                field(
                    ui,
                    "Uncertainty",
                    &measurement.sigma_ln.map_or_else(
                        || "Unknown".to_owned(),
                        |sigma| format!("sigma ln {sigma:.4}"),
                    ),
                );
                if let Some(peaks) = &measurement.peaks {
                    field(
                        ui,
                        "Absolute Z / N / E",
                        &format!(
                            "{:.6e} / {:.6e} / {:.6e} {}",
                            peaks.z_up, peaks.north, peaks.east, measurement.units
                        ),
                    );
                    field(
                        ui,
                        "Horizontal vector peak",
                        &format!("{:.6e} {}", peaks.horizontal_vector, measurement.units),
                    );
                    if let (Some(start), Some(end)) = (
                        measurement.valid_grid_start_utc,
                        measurement.valid_grid_end_exclusive_utc,
                    ) {
                        field(
                            ui,
                            "Valid computation-grid window",
                            &format!("{} — {}", motion_utc(start), motion_utc(end)),
                        );
                        field(
                            ui,
                            "Grid data age",
                            &if projected.development_station_health().is_some() {
                                "Unqualified host/source clocks".to_owned()
                            } else {
                                format::age(motion_grid_age(motion.session_start_utc, end, clock_s))
                            },
                        );
                    }
                }
                let delay = measurement.conversion_delay_nanos;
                field(
                    ui,
                    "Conversion signal delay",
                    &format!(
                        "{}.{:03} s",
                        delay / 1_000_000_000,
                        (delay % 1_000_000_000) / 1_000_000
                    ),
                );
                field(
                    ui,
                    "Required valid history",
                    &format!("{} samples", measurement.conversion_history_samples),
                );
            }
            field(
                ui,
                "Core signal delay",
                &motion.core_signal_group_delay_nanos.map_or_else(
                    || "Unknown".to_owned(),
                    |delay| {
                        format!(
                            "{}.{:03} s",
                            delay / 1_000_000_000,
                            (delay % 1_000_000_000) / 1_000_000
                        )
                    },
                ),
            );
            field(
                ui,
                "Instrument residual delay",
                &motion
                    .instrument_residual_delay_nanos
                    .map_or_else(|| "Unknown".to_owned(), |nanos| format!("{nanos} ns")),
            );
            note(ui, &motion.qualification);
        });
    }
}

pub(crate) fn motion_value(value: &eew_products::ground_motion_v2::MotionMeasurement) -> String {
    value.peaks.as_ref().map_or_else(
        || {
            value
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| "Unavailable".to_owned())
        },
        |peaks| {
            format!(
                "{:.6e} {} (three-component vector)",
                peaks.three_component_vector, value.units
            )
        },
    )
}

fn station_mmi_observations(ui: &mut Ui, projected: &Projected, clock_s: f64) {
    if projected.station_mmi().is_empty() {
        return;
    }
    section(ui, "Development station MMI");
    note(
        ui,
        "Causal finite-window conversion inspection in 0.5–20 Hz. PGA and PGV bases remain separate. Total uncertainty and applicability are unknown. This is not finalized JMA intensity or a spatial field.",
    );
    for item in projected.station_mmi() {
        let value = &item.payload;
        let motion = &value.input_motion;
        egui::CollapsingHeader::new(format!(
            "{} {} · MMI from PGA {} · from PGV {}",
            motion.station_id,
            motion.component_group,
            mmi_value(&value.pga),
            mmi_value(&value.pgv)
        ))
        .id_salt(item.product_id.as_str())
        .default_open(projected.station_mmi().len() == 1)
        .show(ui, |ui| {
            field(ui, "Revision", &item.revision.get().to_string());
            field(ui, "Producer", &item.producer);
            field(ui, "Available UTC", &motion_utc(motion.available_at_utc));
            field(ui, "Input motion", &motion.observation_id);
            field(
                ui,
                "Input revision",
                &value.input_motion_revision.to_string(),
            );
            field(
                ui,
                "Input payload SHA-256",
                &value.input_motion_payload_sha256,
            );
            field(ui, "Model", &value.model_id);
            field(
                ui,
                "Coefficient bits SHA-256",
                &value.model_coefficient_bits_sha256,
            );
            field(ui, "Component", &value.component_definition);
            field(ui, "Processing status", &value.processing_status);
            field(
                ui,
                "Total uncertainty",
                "Unknown; conversion scatter alone is not total uncertainty",
            );
            field(ui, "Quality", &motion.quality);
            field(ui, "Source-clock accuracy", &motion.source_clock_accuracy);
            for (name, converted, input) in [
                ("PGA", &value.pga, &motion.pga),
                ("PGV", &value.pgv, &motion.pgv),
            ] {
                field(ui, name, &mmi_value(converted));
                field(ui, "Amplitude processing", &input.method);
                if let Some(amplitude) = converted.input_horizontal_amplitude_si {
                    field(
                        ui,
                        "Horizontal amplitude",
                        &format!("{amplitude:.6e} {}", input.units),
                    );
                }
                if let Some(estimate) = &converted.estimate {
                    field(
                        ui,
                        "Published conversion scatter",
                        &format!("sigma MMI {:.2}; relation only", estimate.sigma),
                    );
                    field(
                        ui,
                        "Relation range clamp",
                        if estimate.clipped {
                            "Applied (MMI 1–10)"
                        } else {
                            "Not applied"
                        },
                    );
                }
                if let (Some(start), Some(end)) = (
                    input.valid_grid_start_utc,
                    input.valid_grid_end_exclusive_utc,
                ) {
                    field(
                        ui,
                        "Valid computation-grid window",
                        &format!("{} — {}", motion_utc(start), motion_utc(end)),
                    );
                    field(
                        ui,
                        "Grid data age",
                        &format::age(motion_grid_age(motion.session_start_utc, end, clock_s)),
                    );
                }
                field(
                    ui,
                    "Conversion signal delay",
                    &format!(
                        "{:.3} s",
                        std::time::Duration::from_nanos(input.conversion_delay_nanos).as_secs_f64()
                    ),
                );
            }
            note(ui, &value.qualification);
        });
    }
}

fn mmi_value(value: &eew_products::station_intensity::StationMmiMeasure) -> String {
    value.estimate.as_ref().map_or_else(
        || {
            value
                .unavailable_reason
                .clone()
                .unwrap_or_else(|| "Unavailable".to_owned())
        },
        |estimate| {
            let qualifier = if estimate.clipped {
                " (relation clamp)"
            } else {
                ""
            };
            format!("{:.2}{qualifier}", estimate.value)
        },
    )
}

pub(crate) fn motion_utc(value: eew_domain::UtcTimestamp) -> String {
    eew_protocol::ProtocolTimestamp::from_utc(value)
        .render()
        .unwrap_or_else(|_| "Unavailable UTC".to_owned())
}

#[expect(
    clippy::cast_precision_loss,
    reason = "display-only difference of validated UTC times; authoritative nanoseconds stay in the product"
)]
fn motion_grid_age(
    origin: eew_domain::UtcTimestamp,
    end: eew_domain::UtcTimestamp,
    clock_s: f64,
) -> f64 {
    let offset =
        (i128::from(end.unix_nanos()) - 20_000_000 - i128::from(origin.unix_nanos())) as f64 / 1e9;
    (clock_s - offset).max(0.0)
}

fn station_detection_history(ui: &mut Ui, projected: &Projected) {
    section(ui, "Detection and pick history by station");
    station_product_scope(ui, projected);
    if projected.detections().is_empty() && projected.picks().is_empty() {
        note(
            ui,
            "No station detection or phase-pick history has been published.",
        );
        return;
    }

    for detection in projected.detections() {
        let candidate = &detection.payload;
        theme::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{}.{}",
                        candidate.stream.network, candidate.stream.station
                    ))
                    .size(theme::BODY_PT)
                    .color(paint(neutral::TEXT_PRIMARY)),
                );
                chip(
                    ui,
                    threshold_basis_label(candidate.detector.threshold_basis),
                    threshold_basis_tone(candidate.detector.threshold_basis),
                );
                chip(ui, "no event", Tone::Warn);
            });
            field(ui, "Candidate", &candidate.candidate_id);
            field(ui, "Stream", &candidate.stream.canonical_source);
            field(ui, "First crossing", &utc(candidate.first_crossing_utc));
            field(ui, "Detector", &candidate.detector.detector);
            field(ui, "Eligibility", eligibility_label(candidate.eligibility));

            let matching: Vec<_> = projected
                .picks()
                .iter()
                .filter(|pick| pick.payload.candidate_id == candidate.candidate_id)
                .collect();
            if matching.is_empty() {
                note(ui, "No current phase pick refines this candidate.");
            } else {
                for pick in matching {
                    ui.horizontal_wrapped(|ui| {
                        chip(ui, phase_label(pick.payload.family), Tone::Info);
                        chip(
                            ui,
                            pick_state_label(pick.payload.state),
                            pick_state_tone(pick.payload.state),
                        );
                        ui.label(
                            RichText::new(format!(
                                "{} at {}",
                                pick.payload.pick_id,
                                utc(pick.payload.onset_utc)
                            ))
                            .font(FontId::new(theme::MONO_PT, FontFamily::Monospace))
                            .color(paint(neutral::TEXT_SECONDARY)),
                        );
                    });
                }
            }
        });
        ui.add_space(rhythm::LABEL_GAP);
    }

    let orphaned: Vec<_> = projected
        .picks()
        .iter()
        .filter(|pick| {
            !projected
                .detections()
                .iter()
                .any(|candidate| candidate.payload.candidate_id == pick.payload.candidate_id)
        })
        .collect();
    if !orphaned.is_empty() {
        note(
            ui,
            &format!(
                "{} current phase pick(s) name a candidate absent from this client state. \
                 They remain visible and are not assigned to a station by inference.",
                orphaned.len()
            ),
        );
        for pick in orphaned {
            theme::card(ui, |ui| {
                field(ui, "Pick", &pick.payload.pick_id);
                field(ui, "Candidate", &pick.payload.candidate_id);
                field(ui, "Onset", &utc(pick.payload.onset_utc));
                field(ui, "Phase", phase_label(pick.payload.family));
            });
            ui.add_space(rhythm::LABEL_GAP);
        }
    }
}

/// Product lineage: what exists, what produced it, and under what claim.
pub fn provenance(ui: &mut Ui, projected: &Projected) {
    section(
        ui,
        if projected.is_live_shadow() {
            "Development live shadow"
        } else {
            "Replay"
        },
    );
    // What is actually loaded. This is the surface a reader consults to find
    // out where a number came from, so naming the bundled demo while an archive
    // is open would be a false provenance statement on the provenance screen.
    if projected.is_live_shadow() {
        note(
            ui,
            "Original bounded development-capture products. Source/host clocks, delivery age and warning latency remain unqualified; no replay clock or countdown applies.",
        );
    } else {
        match projected.session() {
            Some(session) => {
                let text = |key: &str| {
                    session
                        .get(key)
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(format::UNAVAILABLE)
                        .to_owned()
                };
                let count = |key: &str| {
                    session
                        .get(key)
                        .and_then(serde_json::Value::as_u64)
                        .map_or_else(|| format::UNAVAILABLE.to_owned(), |value| value.to_string())
                };
                field(ui, "Name", &text("session_id"));
                field(ui, "Evidence", &text("evidence_class").replace('_', " "));
                field(ui, "Provider", &text("provider"));
                field(ui, "Records admitted", &count("records_read"));
                field(ui, "Records refused", &count("records_refused"));
            }
            None => field(ui, "Session descriptor", format::UNAVAILABLE),
        }
    }
    match projected.grid() {
        Some(grid) => {
            field(ui, "Grid", grid.grid_id.as_str());
            field(ui, "CRS", grid.crs.as_str());
            field(
                ui,
                "Extent",
                &format!(
                    "{} to {} latitude · {} to {} longitude",
                    format::coordinate(grid.min_latitude_deg()),
                    format::coordinate(grid.max_latitude_deg()),
                    format::coordinate(grid.min_longitude_deg()),
                    format::coordinate(grid.max_longitude_deg())
                ),
            );
        }
        // Lineage for products that have not arrived would be lineage for
        // nothing.
        None => note(ui, "No product has been published."),
    }

    section(ui, "Arrival fields");
    for arrival in projected.arrival_fields() {
        theme::card(ui, |ui| {
            ui.label(
                RichText::new(format!("{}-PHASE", arrival.phase.label()))
                    .size(theme::SMALL_PT)
                    .color(paint(neutral::TEXT_PRIMARY)),
            );
            ui.add_space(rhythm::LABEL_GAP);
            field(ui, "Product", &arrival.product_id);
            field(ui, "Source revision", &arrival.source_revision_id);
            field(ui, "Representation", &arrival.source_representation);
            field(ui, "Velocity model", &arrival.velocity_model_id);
            field(ui, "Evidence", &arrival.evidence_class);
        });
        ui.add_space(rhythm::LABEL_GAP);
    }

    section(ui, "Ground-motion products");
    for grid in projected.motions() {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(grid.product_kind.label().replace('_', " "))
                        .size(theme::SMALL_PT)
                        .color(paint(neutral::TEXT_PRIMARY)),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    chip(ui, &grid.qualification.replace('_', " "), Tone::Warn);
                });
            });
            ui.add_space(rhythm::LABEL_GAP);
            field(ui, "Product", &grid.product_id);
            field(ui, "Schema", &grid.schema_version);
            field(ui, "Model", &grid.model_id);
            field(
                ui,
                "Source revision",
                grid.source_revision_id
                    .as_deref()
                    .unwrap_or(format::UNAVAILABLE),
            );
            field(
                ui,
                "Cells reported",
                &format!(
                    "{} / {}",
                    grid.supported_cell_count(),
                    grid.grid.cell_count()
                ),
            );
        });
        ui.add_space(rhythm::LABEL_GAP);
    }

    section(ui, "Qualification");
    field(ui, "Operation", "Experimental");
    field(ui, "Protective action", "Disabled");
    if projected.is_live_shadow() {
        field(ui, "Host UTC", "Unqualified");
    }
}

fn source_magnitude_observations(ui: &mut Ui, projected: &Projected, clock_s: f64) {
    if projected.source_magnitudes().is_empty() {
        return;
    }
    section(ui, "Provisional local magnitude");
    note(
        ui,
        "Uncalibrated waveform-based ML. Conditional source windows and original scale remain visible. Total uncertainty and saturation qualification are unknown.",
    );
    for item in projected.source_magnitudes() {
        let value = &item.payload;
        let estimate = value.estimate.value().map_or_else(
            || "unavailable".to_owned(),
            |v| {
                format!(
                    "{v:.2} {}",
                    value.estimate.scale().unwrap_or("unknown scale")
                )
            },
        );
        egui::CollapsingHeader::new(format!("{} · {}", value.source_product_id, estimate))
            .id_salt(item.product_id.as_str())
            .default_open(true)
            .show(ui, |ui| {
                field(ui, "Source revision", &value.source_revision.to_string());
                field(ui, "Magnitude revision", &item.revision.to_string());
                field(ui, "Lifecycle", &format!("{:?}", item.lifecycle));
                field(ui, "Relation", &value.model_id);
                field(ui, "Waveform processing", &value.waveform_model_id);
                field(ui, "Total uncertainty", "unknown");
                field(ui, "Combination", "mean of available horizontal component ML values at each site; median across distinct sites");
                note(ui, "Overlapping windows remain correlated evidence. The causal waveform response has frequency-dependent phase delay. Known clipping is withheld. No Mw conversion or credible lower-bound claim.");
                if let Some(reason) = &value.unavailable_reason {
                    field(ui, "Availability", reason);
                }
                for station in &value.stations {
                    field(ui, "Station", &station.station_id);
                    field(ui, "Station ML", &station.station_ml.map_or_else(|| "unavailable".to_owned(), |v| format!("{v:.3}")));
                    field(ui, "Hypocentral distance", &format!("{:.3} km", station.hypocentral_distance_km));
                    let peak = |v: Option<f64>| v.map_or_else(|| "unavailable".to_owned(), |v| format!("{v:.6} mm"));
                    field(ui, "North / east WA trace peaks", &format!("{} / {}", peak(station.north_peak_mm), peak(station.east_peak_mm)));
                    field(ui, "Clipping", match station.clipped { Some(true) => "known clipping", Some(false) => "not detected", None => "unknown" });
                    field(ui, "Valid samples", &station.valid_samples.to_string());
                    field(ui, "Conditional P UTC", &magnitude_utc(Some(station.conditional_p_unix_nanos)));
                    field(ui, "Observed output window UTC", &format!("{} to {}", magnitude_utc(station.signal_start_unix_nanos), magnitude_utc(station.signal_end_exclusive_unix_nanos)));
                    if let Some(reason) = &station.unavailable_reason {
                        field(ui, "Station availability", reason);
                    }
                    if let Some(last) = station.inputs.last() {
                        field(ui, "Latest input available UTC", &magnitude_utc(Some(last.available_at_unix_nanos)));
                        let age = if projected.is_live_shadow() {
                            "Unqualified host/source clocks".to_owned()
                        } else {
                            format::age(magnitude_input_age(last.motion.session_start_utc, last.motion.available_at_utc, clock_s))
                        };
                        field(ui, "Input availability age", &age);
                        field(ui, "Source clock accuracy", &last.motion.source_clock_accuracy);
                        field(ui, "Original motion revision", &format!("{} / {}", last.motion_product_id, last.motion_revision));
                    }
                }
                note(ui, &value.qualification);
            });
    }
}

fn magnitude_utc(nanos: Option<i64>) -> String {
    nanos
        .and_then(|v| eew_domain::UtcTimestamp::from_unix_nanos(v).ok())
        .map_or_else(|| "unavailable".to_owned(), motion_utc)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "display-only difference of validated UTC times; authoritative nanoseconds stay in the product"
)]
fn magnitude_input_age(
    origin: eew_domain::UtcTimestamp,
    available: eew_domain::UtcTimestamp,
    clock_s: f64,
) -> f64 {
    let offset =
        (i128::from(available.unix_nanos()) - i128::from(origin.unix_nanos())) as f64 / 1e9;
    (clock_s - offset).max(0.0)
}

#[cfg(test)]
mod station_arrival_tests {
    use super::*;
    use eew_products::grid::Grid;

    fn arrival(
        source_revision: &str,
        phase: Phase,
        grid: Grid,
        nominal_s: Vec<f64>,
    ) -> ArrivalField {
        ArrivalField {
            schema_version: ArrivalField::SCHEMA.to_owned(),
            product_id: format!("{source_revision}.{}", phase.label()),
            source_revision_id: source_revision.to_owned(),
            phase,
            source_representation: "fixture".to_owned(),
            velocity_model_id: "fixture".to_owned(),
            controlling_patch_id: vec![None; grid.cell_count()],
            extrapolated: vec![false; grid.cell_count()],
            grid,
            earliest_s: nominal_s.clone(),
            latest_s: nominal_s.clone(),
            nominal_s,
            evidence_class: "synthetic".to_owned(),
        }
    }

    #[test]
    fn station_arrivals_use_each_phases_own_shifted_grid() -> Result<(), Box<dyn std::error::Error>>
    {
        let point = GeoPoint::new(1.125, 1.0, 0.0)?;
        let p_grid = Grid::new("fixture-p", 0.0, 4.0, 0.0, 6.0, 2, 3)?;
        let s_grid = Grid::new("fixture-s", 0.5, 2.5, 0.75, 2.75, 4, 2)?;
        let p = arrival(
            "event.a:1",
            Phase::P,
            p_grid,
            vec![20., 21., 22., 23., 24., 25.],
        );
        let s = arrival(
            "event.a:1",
            Phase::S,
            s_grid,
            vec![40., 41., 42., 43., 44., 45., 46., 47.],
        );
        assert_eq!(
            station_arrivals(&[&s, &p], &point, &StationArrivalScope::Automatic),
            [
                (Phase::P, StationArrival::Nominal(23.)),
                (Phase::S, StationArrival::Nominal(44.))
            ]
        );
        let p_only = GeoPoint::new(3.0, 1.0, 0.0)?;
        assert_eq!(
            station_arrivals(&[&p, &s], &p_only, &StationArrivalScope::Automatic),
            [
                (Phase::P, StationArrival::Nominal(20.)),
                (Phase::S, StationArrival::Unavailable)
            ]
        );
        Ok(())
    }

    #[test]
    fn station_arrivals_preserve_s_only_and_expose_competing_sources()
    -> Result<(), Box<dyn std::error::Error>> {
        let grid = Grid::new("fixture", 0.0, 2.0, 0.0, 2.0, 1, 1)?;
        let point = grid.cell_center(0, 0)?;
        let s = arrival("event.s:1", Phase::S, grid.clone(), vec![10.]);
        let other_s = arrival("event.other:1", Phase::S, grid.clone(), vec![20.]);
        let p = arrival("event.other:1", Phase::P, grid, vec![5.]);
        let scope = StationArrivalScope::Automatic;
        assert_eq!(
            station_arrivals(&[&s], &point, &scope),
            [
                (Phase::P, StationArrival::Unavailable),
                (Phase::S, StationArrival::Nominal(10.))
            ]
        );
        assert_eq!(
            station_arrivals(&[&other_s, &s], &point, &scope),
            [
                (Phase::P, StationArrival::Unavailable),
                (Phase::S, StationArrival::Ambiguous)
            ]
        );
        assert_eq!(
            station_arrivals(&[&p, &s], &point, &scope),
            [
                (Phase::P, StationArrival::Ambiguous),
                (Phase::S, StationArrival::Ambiguous)
            ]
        );
        Ok(())
    }

    #[test]
    fn station_arrivals_bind_selected_source_revision_without_fallback()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut envelopes = crate::projection::bundled_envelopes_for_tests(6_000_000_000);
        let mut projected = Projected::from_envelopes(&envelopes);
        let original = projected
            .arrival_fields()
            .into_iter()
            .find(|field| {
                field.phase == Phase::P && field.source_revision_id == "event.demo.source:1"
            })
            .ok_or("authored original arrival")?;
        let selection =
            Selection::from_event(&projected, &original.product_id, "event.demo.source", 1)
                .ok_or("authored original event selection")?;
        let grid = Grid::new("fixture", 0.0, 2.0, 0.0, 2.0, 1, 1)?;
        let point = grid.cell_center(0, 0)?;
        let p = arrival("event.demo.source:1", Phase::P, grid.clone(), vec![5.]);
        let newer_s = arrival("event.demo.source:2", Phase::S, grid.clone(), vec![10.]);
        let other_s = arrival("other.source:1", Phase::S, grid, vec![80.]);
        let expected = [
            (Phase::P, StationArrival::Nominal(5.)),
            (Phase::S, StationArrival::Unavailable),
        ];
        let choices = [&p, &newer_s, &other_s];
        assert_eq!(
            station_arrivals(
                &choices,
                &point,
                &StationArrivalScope::selected(&projected, Some(&selection))
            ),
            expected
        );
        projected.map_source = Some("event.demo.source".to_owned());
        assert_eq!(
            station_arrivals(
                &choices,
                &point,
                &StationArrivalScope::selected(&projected, None)
            ),
            expected
        );
        envelopes.retain(|item| item.product_kind != eew_protocol::ProductKind::SourceRevision);
        let without_original = Projected::from_envelopes(&envelopes);
        assert_eq!(
            station_arrivals(
                &choices,
                &point,
                &StationArrivalScope::selected(&without_original, Some(&selection))
            ),
            [
                (Phase::P, StationArrival::Unavailable),
                (Phase::S, StationArrival::Unavailable)
            ]
        );
        Ok(())
    }
}
