//! Event products from the current backend cut and its retained history.

use crate::{
    field_ui::{self, NativeField},
    projection::Projected,
    theme::{field, note, section},
};
use eew_products::{
    source::{LifecycleState, MagnitudeEstimate, SourceGeometry, SourceRevision},
    source_prediction::UnavailableReason,
    source_v2::SourceRevisionV2,
};
use eew_protocol::ProductKind;
use eew_viz::format;
use egui::Ui;

/// Opens an original field in the map inspector when requested.
pub(crate) fn show(
    ui: &mut Ui,
    projected: &Projected,
    last_observed: bool,
    allow_private_history: bool,
) -> Option<field_ui::Selection> {
    if last_observed {
        note(ui, "Last observed backend state.");
    }
    let tab = crate::theme::tabs(ui, "event records", &["Sources", "Hypotheses", "History"]);
    if tab == 1 {
        section(ui, "Event hypotheses");
        if projected.hypotheses().is_empty() {
            note(ui, "No event hypotheses published.");
        }
        for hypothesis in projected.hypotheses() {
            egui::CollapsingHeader::new(format!(
                "{} · {:?}",
                hypothesis.hypothesis_id, hypothesis.lifecycle
            ))
            .id_salt(("hypothesis", &hypothesis.hypothesis_id))
            .default_open(projected.hypotheses().len() == 1)
            .show(ui, |ui| {
                field(
                    ui,
                    "Created in replay",
                    &format::replay_clock(hypothesis.created_time_s),
                );
                let revisions = hypothesis
                    .revisions
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                field(
                    ui,
                    "Reported source revisions",
                    if revisions.is_empty() {
                        format::UNAVAILABLE
                    } else {
                        &revisions
                    },
                );
                field(
                    ui,
                    "Assigned onsets",
                    &hypothesis.assigned_pick_ids.len().to_string(),
                );
                if let Some(reason) = &hypothesis.cancelled_reason {
                    field(ui, "Reason", reason);
                }
            });
        }

        return None;
    }
    let mut selected = None;
    if tab == 0 {
        section(ui, "Source revisions");
        if projected.source_revisions().is_empty() && projected.source_estimates().is_empty() {
            note(ui, "No source revisions published.");
        }
        let fields = field_ui::fields(projected);
        for source in projected
            .source_revisions()
            .iter()
            .map(SourceDetails::from)
            .chain(projected.source_estimates().iter().map(SourceDetails::from))
        {
            egui::CollapsingHeader::new(format!(
                "{} · revision {} · {:?}",
                source.id, source.revision, source.state
            ))
            .id_salt(("source", source.id))
            .default_open(
                projected.source_revisions().len() + projected.source_estimates().len() == 1,
            )
            .show(ui, |ui| {
                source.show(ui);
                if let Some(field) = source.linked_fields(ui, projected, &fields) {
                    selected = Some(field);
                }
            });
        }

        return selected;
    }
    section(ui, "Retained event records");
    let retained: Vec<_> = projected
        .withdrawn()
        .into_iter()
        .chain(
            projected
                .current()
                .into_iter()
                .filter(|row| row.display_withheld_reason.is_some() || row.decode_failed),
        )
        .filter(|row| {
            matches!(
                row.kind,
                ProductKind::EventHypothesis | ProductKind::SourceRevision
            )
        })
        .collect();
    let has_retained = !retained.is_empty();
    for row in retained {
        ui.label(format!(
            "{} · revision {} · {:?}",
            row.product_id,
            row.revision.get(),
            row.lifecycle
        ));
        if let Some(reason) = row
            .display_withheld_reason
            .as_deref()
            .or(row.status_reason.as_deref())
        {
            note(ui, reason);
        } else if row.decode_failed {
            note(ui, "Source or hypothesis payload refused.");
        }
    }
    if !projected.lifecycle_views().is_empty() {
        egui::CollapsingHeader::new("Acknowledged lifecycle records").show(ui, |ui| {
            crate::views::lifecycle_details(ui, projected);
        });
    }
    let event_decisions =
        allow_private_history && crate::views::event_decision_details(ui, projected);
    if !has_retained && projected.lifecycle_views().is_empty() && !event_decisions {
        note(
            ui,
            "No withdrawn, withheld or acknowledged lifecycle records are available.",
        );
    }
    selected
}

pub(super) struct SourceDetails<'a> {
    id: &'a str,
    revision: u32,
    state: LifecycleState,
    geometry: &'a SourceGeometry,
    magnitude: &'a MagnitudeEstimate,
    nominal_s: f64,
    interval_s: Option<(f64, f64)>,
    horizontal_km: Option<f64>,
    depth_km: Option<f64>,
    supersedes: Option<u32>,
    evidence: &'a str,
    estimate: Option<&'a SourceRevisionV2>,
}

impl<'a> From<&'a SourceRevision> for SourceDetails<'a> {
    fn from(source: &'a SourceRevision) -> Self {
        Self {
            id: &source.product_id,
            revision: source.revision,
            state: source.lifecycle,
            geometry: &source.geometry,
            magnitude: &source.magnitude,
            nominal_s: source.origin_time.nominal_s(),
            interval_s: Some((
                source.origin_time.earliest_s(),
                source.origin_time.latest_s(),
            )),
            horizontal_km: Some(source.horizontal_uncertainty_km),
            depth_km: Some(source.depth_uncertainty_km),
            supersedes: source.supersedes_revision,
            evidence: &source.evidence_class,
            estimate: None,
        }
    }
}

impl<'a> From<&'a SourceRevisionV2> for SourceDetails<'a> {
    fn from(source: &'a SourceRevisionV2) -> Self {
        Self {
            id: &source.product_id,
            revision: source.revision,
            state: source.lifecycle,
            geometry: &source.geometry,
            magnitude: &source.magnitude,
            nominal_s: source.origin_time.nominal_s,
            interval_s: source
                .origin_time
                .earliest_s
                .zip(source.origin_time.latest_s),
            horizontal_km: source.horizontal_uncertainty_km,
            depth_km: source.depth_uncertainty_km,
            supersedes: source.supersedes_revision,
            evidence: &source.evidence_class,
            estimate: Some(source),
        }
    }
}

impl SourceDetails<'_> {
    pub(super) fn show(&self, ui: &mut Ui) {
        field(ui, "Geometry", &self.geometry.label().replace('_', " "));
        if let SourceGeometry::ExternalReviewedSource { provider, .. } = self.geometry {
            field(ui, "Reviewed authority", provider);
        }
        if let Some(point) = self.geometry.hypocenter() {
            field(
                ui,
                "Hypocentre",
                &format!(
                    "{}, {} · {} depth",
                    format::coordinate(point.latitude_deg()),
                    format::coordinate(point.longitude_deg()),
                    format::distance_km(Some(point.depth_km()))
                ),
            );
        } else {
            field(ui, "Hypocentre", format::UNAVAILABLE);
        }
        field(
            ui,
            "Origin relative to session",
            &format!("{:.3} s", self.nominal_s),
        );
        field(
            ui,
            "Reported origin interval",
            &self.interval_s.map_or_else(
                || format::UNAVAILABLE.to_owned(),
                |(earliest, latest)| format!("{earliest:.3} to {latest:.3} s"),
            ),
        );
        field(
            ui,
            "Horizontal uncertainty",
            &format::distance_km(self.horizontal_km),
        );
        field(ui, "Depth uncertainty", &format::distance_km(self.depth_km));
        field(ui, "Magnitude", &magnitude_label(self.magnitude));
        field(ui, "Evidence", &self.evidence.replace('_', " "));
        if let Some(previous) = self.supersedes {
            field(ui, "Supersedes revision", &previous.to_string());
        }
        if let Some(source) = self.estimate {
            if let Some(timing) = &source.live_timing {
                field(
                    ui,
                    "Source publication UTC",
                    &eew_protocol::ProtocolTimestamp::from_utc(timing.published_utc).to_string(),
                );
                field(ui, "Clock basis", &timing.clock_basis);
            }
            note(ui, &source.qualification);
        }
    }

    fn linked_fields(
        &self,
        ui: &mut Ui,
        projected: &Projected,
        fields: &[NativeField<'_>],
    ) -> Option<field_ui::Selection> {
        section(ui, "Linked arrivals and shaking");
        let revision_id = format!("{}:{}", self.id, self.revision);
        let linked = fields.iter().copied().filter(|field| {
            self.state.may_drive_display() && self.matches_field(*field, &revision_id)
        });
        let live_source = self.state.may_drive_display()
            && self
                .estimate
                .is_some_and(|source| source.live_timing.is_some());
        let mut found = false;
        let mut found_prediction = false;
        let mut selected = None;
        for field in linked {
            found = true;
            found_prediction |= matches!(field, NativeField::Prediction(_));
            let caption = field.label();
            if fields
                .iter()
                .filter(|other| other.id() == field.id())
                .count()
                != 1
            {
                note(ui, &format!("{caption} · field identity is ambiguous"));
                continue;
            }
            let Some(binding) =
                field_ui::Selection::from_event(projected, field.id(), self.id, self.revision)
            else {
                note(
                    ui,
                    &format!("{caption} · original field identity unavailable"),
                );
                continue;
            };
            if ui.button(format!("Inspect {caption}")).clicked() {
                selected = Some(binding);
            }
            if live_source && let NativeField::Prediction(prediction) = field {
                let incompatible = prediction
                    .cells
                    .iter()
                    .filter(|cell| {
                        cell.unavailable_reason == Some(UnavailableReason::IncompatibleMagnitude)
                    })
                    .count();
                if incompatible > 0 {
                    note(
                        ui,
                        &format!(
                            "Original field has {incompatible} of {} cells unavailable because the source magnitude is incompatible with the forecast model.",
                            prediction.cells.len()
                        ),
                    );
                } else if prediction
                    .cells
                    .iter()
                    .all(|cell| cell.prediction.is_none())
                {
                    note(
                        ui,
                        "The original source prediction field has no available cells.",
                    );
                }
            }
        }
        if live_source && !found_prediction {
            note(
                ui,
                "No current source prediction field is attached to this revision.",
            );
        } else if !found {
            note(
                ui,
                "No arrival or shaking field identifies this source revision.",
            );
        }
        selected
    }

    fn matches_field(&self, field: NativeField<'_>, revision_id: &str) -> bool {
        match field {
            NativeField::Arrival(field) => field.source_revision_id == revision_id,
            NativeField::Motion(field) => field.source_revision_id.as_deref() == Some(revision_id),
            NativeField::Prediction(field) => self.estimate == Some(&field.source),
            NativeField::Intensity(field) => self.estimate == Some(&field.input_prediction.source),
            NativeField::Direct(_) => false,
        }
    }
}

pub(super) fn magnitude_label(magnitude: &MagnitudeEstimate) -> String {
    let (value, scale, uncertainty, state) = match magnitude {
        MagnitudeEstimate::Unavailable => return "Unavailable".to_owned(),
        MagnitudeEstimate::LowerBound {
            value,
            scale,
            uncertainty,
        } => (value, scale, uncertainty, "lower bound"),
        MagnitudeEstimate::ProvisionalUncalibrated {
            value,
            scale,
            uncertainty,
        } => (value, scale, uncertainty, "provisional, uncalibrated"),
        MagnitudeEstimate::Calibrated {
            value,
            scale,
            uncertainty,
        } => (value, scale, uncertainty, "calibrated"),
    };
    let uncertainty = uncertainty.map_or_else(
        || "uncertainty unavailable".to_owned(),
        |sigma| format!("reported sigma {sigma:.2}"),
    );
    format!("{value:.2} {scale} · {state} · {uncertainty}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_products::{arrival::Phase, ground_motion::ProductKind};

    #[test]
    fn the_bundled_source_lists_only_original_fields_for_its_exact_revision() {
        let early = crate::projection::bundled_at_for_tests(0);
        assert!(early.source_revisions().is_empty());
        let projected = crate::projection::bundled_at_for_tests(6_000_000_000);
        let source = projected
            .source_revisions()
            .iter()
            .find(|source| source.product_id == "event.demo.source")
            .expect("the backend published the original demo source");
        let source = SourceDetails::from(source);
        let fields = field_ui::fields(&projected);
        let linked: Vec<_> = fields
            .iter()
            .copied()
            .filter(|field| source.matches_field(*field, "event.demo.source:1"))
            .collect();
        for phase in [Phase::P, Phase::S] {
            assert!(linked.iter().any(|field| {
                matches!(field, NativeField::Arrival(field) if field.phase == phase)
            }));
        }
        assert!(linked.iter().any(|field| {
            matches!(field, NativeField::Motion(field) if field.product_kind == ProductKind::SourcePrediction)
        }));
        assert!(
            !fields
                .iter()
                .copied()
                .any(|field| { source.matches_field(field, "event.demo.source:2") })
        );
        let tree = crate::a11y::tree_of(|ui| {
            assert!(show(ui, &projected, true, true).is_none());
        });
        let text: Vec<_> = tree
            .nodes
            .iter()
            .flat_map(|(_, node)| node.label().into_iter().chain(node.value()))
            .collect();
        assert!(text.iter().any(|text| text.contains("event.demo.source")));
        assert!(text.iter().any(|text| {
            text.to_ascii_lowercase()
                .contains("last observed backend state")
        }));
    }
}
