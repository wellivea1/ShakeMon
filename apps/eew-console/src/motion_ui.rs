//! Selection of original finite-window station observations, without a v1
//! adapter, inferred position, intensity colour or invented data age.

use crate::{
    projection::{Projected, StationMotionProvenance, StationProduct},
    theme::{self, field, note, section, stacked_field},
    views,
};
use eew_products::ground_motion_v2::StationMotionObservation;
use eew_protocol::OpaqueId;
use eew_viz::{
    camera::DisplayTransform,
    raster::{Command, Scene},
    tokens::neutral,
};

pub(crate) const RADIUS: f32 = 6.0;

pub(crate) fn push_marker(
    scene: &mut Scene,
    projection: &DisplayTransform,
    item: &StationProduct<StationMotionObservation>,
    selected: bool,
) {
    let Some(location) = item.payload.location else {
        return;
    };
    let centre = projection.project_point(&location);
    let content = projection.content();
    if centre.x < content.x
        || centre.x > content.right()
        || centre.y < content.y
        || centre.y > content.bottom()
    {
        return;
    }
    let has_value = item.payload.pga.peaks.is_some() || item.payload.pgv.peaks.is_some();
    for (radius, colour) in [
        (if selected { 12.0 } else { 9.5 }, neutral::CANVAS),
        (
            if selected { 10.5 } else { 8.0 },
            if selected || has_value {
                neutral::TEXT_PRIMARY
            } else {
                neutral::TEXT_TERTIARY
            },
        ),
        (
            RADIUS,
            if has_value {
                neutral::SURFACE_3
            } else {
                neutral::CANVAS
            },
        ),
    ] {
        scene.push(Command::Disc {
            centre,
            radius,
            colour,
        });
    }
    if item.payload.clipped == Some(true) {
        scene.push(Command::FilledRect {
            x: centre.x - 2.0,
            y: centre.y - 9.0,
            width: 4.0,
            height: 4.0,
            colour: neutral::CANVAS,
            alpha: 1.0,
        });
    }
}

/// Exact observation identity stays selected even when a later revision is
/// withheld. The inspector then explains absence rather than retaining peaks.
pub(crate) fn inspector(
    ui: &mut egui::Ui,
    projected: &Projected,
    selected: Option<&OpaqueId>,
) -> Option<String> {
    // Navigation belongs to the selected identity, never its revision or values.
    // Keep only the last rendered target so returning to another observation
    // starts at its inputs rather than inheriting an old scroll position.
    let selection_key = ui.id().with("motion-inspector-selection");
    let Some(selected) = selected else {
        ui.data_mut(|data| data.remove::<OpaqueId>(selection_key));
        return None;
    };
    let Some(item) = projected
        .station_motion()
        .iter()
        .find(|p| &p.product_id == selected)
    else {
        // An absent target has not rendered either scroll area. Reset when it
        // reappears rather than consuming its first-render reset here.
        ui.data_mut(|data| data.remove::<OpaqueId>(selection_key));
        section(ui, "Selected motion observation");
        stacked_field(ui, "Observation", selected.as_str());
        let reason = projected
            .current()
            .into_iter()
            .chain(projected.withdrawn())
            .find(|p| &p.product_id == selected)
            .and_then(|p| {
                p.display_withheld_reason
                    .as_deref()
                    .or(p.status_reason.as_deref())
            });
        note(
            ui,
            reason.unwrap_or("Observation unavailable in the current backend state."),
        );
        return None;
    };
    let provenance = projected.station_motion_provenance(item);
    let changed = ui.data_mut(|data| {
        let previous = data.get_temp::<OpaqueId>(selection_key);
        data.insert_temp(selection_key, selected.clone());
        previous.as_ref() != Some(selected)
    });
    // At enlarged text scales a fixed summary would leave no usable viewport.
    // Let the whole observation scroll in that case, including its identity.
    if ui.available_height() < 240.0 {
        let mut scroll = egui::ScrollArea::vertical()
            .id_salt("motion-inspector-short")
            .min_scrolled_height(0.0)
            .auto_shrink([false, true]);
        if changed {
            scroll = scroll.vertical_scroll_offset(0.0);
        }
        let mut output = scroll.show(ui, |ui| {
            identity(ui, item);
            qualified_values(ui, &item.payload, projected.is_live_shadow());
            theme::rule(ui);
            original_inputs(ui, item, provenance, selected)
        });
        theme::keyboard_scroll(ui, &mut output, "Motion observation and original inputs");
        return output.inner;
    }
    identity(ui, item);
    // Preserve room for the original-input disclosure at the minimum window
    // height or when the reader expands map controls. At ordinary heights the
    // complete values/qualifications fit and stay pinned; in a short inspector
    // they scroll together while the original identity remains fixed.
    let input_space = 3.0 * ui.spacing().interact_size.y + 2.0 * ui.spacing().item_spacing.y;
    let mut values = egui::ScrollArea::vertical()
        .id_salt("motion-inspector-values")
        .max_height((ui.available_height() - input_space).max(3.0 * ui.spacing().interact_size.y))
        .min_scrolled_height(0.0)
        .auto_shrink([false, true]);
    if changed {
        values = values.vertical_scroll_offset(0.0);
    }
    let mut values = values.show(ui, |ui| {
        qualified_values(ui, &item.payload, projected.is_live_shadow())
    });
    theme::keyboard_scroll(ui, &mut values, "Motion values and qualifications");
    theme::rule(ui);
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt("motion-inspector-inputs")
        .min_scrolled_height(0.0)
        .auto_shrink([false, true]);
    if changed {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll
        .show(ui, |ui| original_inputs(ui, item, provenance, selected))
        .inner
}

fn identity(ui: &mut egui::Ui, item: &StationProduct<StationMotionObservation>) {
    section(ui, "Selected motion observation");
    field(ui, "Station", &item.payload.station_id);
    field(ui, "Component group", &item.payload.component_group);
    field(ui, "Observation", item.product_id.as_str());
    field(ui, "Revision", &item.revision.get().to_string());
}

fn qualified_values(ui: &mut egui::Ui, motion: &StationMotionObservation, live_shadow: bool) {
    stacked_field(ui, "PGA", &views::motion_value(&motion.pga));
    stacked_field(ui, "PGV", &views::motion_value(&motion.pgv));
    stacked_field(ui, "Source-clock accuracy", &motion.source_clock_accuracy);
    stacked_field(
        ui,
        "Clipping",
        match motion.clipped {
            Some(true) => "Detected",
            Some(false) => "Not detected by declared assessment",
            None => "Unknown",
        },
    );
    stacked_field(ui, "Basis", "Source independent; finite window, 0.5–20 Hz");
    stacked_field(ui, "Uncertainty", "Unknown calibrated uncertainty");
    if live_shadow {
        note(
            ui,
            "Development live shadow; original monotonic display lease. Host UTC and source clocks unqualified.",
        );
    }
}

fn original_inputs(
    ui: &mut egui::Ui,
    item: &StationProduct<StationMotionObservation>,
    provenance: Option<&StationMotionProvenance>,
    selected: &OpaqueId,
) -> Option<String> {
    let motion = &item.payload;
    let mut channel = None;
    egui::CollapsingHeader::new("Original window and inputs")
        .id_salt(("motion-selection-details", selected.as_str()))
        .show(ui, |ui| {
            stacked_field(ui, "Original observation identity", selected.as_str());
            field(ui, "Producer", &item.producer);
            stacked_field(
                ui,
                "Pipeline configuration SHA-256",
                &motion.pipeline_configuration_sha256,
            );
            if let Some(provenance) = provenance {
                stacked_field(
                    ui,
                    "Producer configuration SHA-256",
                    &provenance.producer_configuration_sha256.to_hex(),
                );
                for model in &provenance.models {
                    stacked_field(ui, "Original model reference", model.id.as_str());
                    if let Some(digest) = model.sha256 {
                        stacked_field(ui, "Model SHA-256", &digest.to_hex());
                    }
                }
            }
            field(ui, "Evidence", &motion.evidence_class);
            field(ui, "Quality", &motion.quality);
            if let Some(location) = motion.location {
                stacked_field(
                    ui,
                    "Original metadata position",
                    &format!(
                        "{:.5}, {:.5}",
                        location.latitude_deg(),
                        location.longitude_deg()
                    ),
                );
            } else {
                stacked_field(
                    ui,
                    "Original metadata position",
                    "Unavailable; no map marker",
                );
            }
            for (name, measurement) in [("PGA", &motion.pga), ("PGV", &motion.pgv)] {
                stacked_field(ui, name, &views::motion_value(measurement));
                if let Some(peaks) = &measurement.peaks {
                    stacked_field(
                        ui,
                        "Absolute Z / N / E",
                        &format!(
                            "{:.6e} / {:.6e} / {:.6e} {}",
                            peaks.z_up, peaks.north, peaks.east, measurement.units
                        ),
                    );
                    if let (Some(start), Some(end)) = (
                        measurement.valid_grid_start_utc,
                        measurement.valid_grid_end_exclusive_utc,
                    ) {
                        stacked_field(
                            ui,
                            "Original computation window UTC",
                            &format!("{} — {}", views::motion_utc(start), views::motion_utc(end)),
                        );
                    }
                }
                field(ui, "Processing", &measurement.method);
            }
            for input in &motion.inputs {
                ui.add_space(4.0);
                field(ui, "Canonical input", &input.canonical_source);
                field(ui, "Metadata epoch SHA-256", &input.metadata_epoch_sha256);
                field(
                    ui,
                    "Metadata snapshot SHA-256",
                    &input.metadata_snapshot_sha256,
                );
                field(ui, "Response SHA-256", &input.response_sha256);
                if ui
                    .button(format!("Open waveform {}", input.canonical_source))
                    .clicked()
                {
                    channel = Some(input.canonical_source.clone());
                }
            }
            if let Some(evidence) = provenance.and_then(|item| item.response_eligibility.as_ref()) {
                stacked_field(
                    ui,
                    "Assembled window UTC",
                    &format!(
                        "{} — {}",
                        views::motion_utc(evidence.window_start_utc),
                        views::motion_utc(evidence.window_end_exclusive_utc),
                    ),
                );
                if evidence.incomplete_component_coverage {
                    note(ui, "Incomplete component coverage in this window.");
                }
                for input in &evidence.channels {
                    ui.add_space(4.0);
                    field(ui, "Original channel", &input.canonical_source);
                    stacked_field(ui, "Response eligibility", &response_eligibility(input));
                    stacked_field(ui, "Original capture record", &input.capture_record_id);
                    field(ui, "Metadata epoch SHA-256", &input.metadata_epoch_sha256);
                    field(
                        ui,
                        "Metadata snapshot SHA-256",
                        &input.metadata_snapshot_sha256,
                    );
                    if let Some(digest) = &input.response_sha256 {
                        field(ui, "Response SHA-256", digest);
                    }
                    if ui
                        .button(format!("Open waveform {}", input.canonical_source))
                        .clicked()
                    {
                        channel = Some(input.canonical_source.clone());
                    }
                }
            }
            theme::note(ui, &motion.qualification);
        });
    channel
}

fn response_eligibility(
    input: &eew_backend::live_station::motion::ResponseEligibilityChannel,
) -> String {
    if let Some(validity) = &input.validity {
        if let Some(index) = validity.valid_from_sample_index {
            return format!("Response correction valid from input sample {index} (zero-based)");
        }
        return format!(
            "Response warm-up: {} of {} samples",
            validity.samples_after_record, validity.required_warmup_samples,
        );
    }
    crate::panels::response_correction_reason(&input.correction["reason"])
        .unwrap_or_else(|| "Response eligibility unavailable".to_owned())
}

/// Keyboard/screen-reader equivalent of clicking a marker, including windows
/// without a position. No component is silently chosen for the waveform view.
pub(crate) fn selector(
    ui: &mut egui::Ui,
    projected: &Projected,
    selected: Option<&OpaqueId>,
) -> Option<OpaqueId> {
    let observations = projected.station_motion();
    if observations.is_empty() {
        return None;
    }
    section(ui, "Observed station PGA / PGV");
    note(
        ui,
        "PGA and PGV are three-component vector peaks in the original 0.5–20 Hz window. Unknown calibrated uncertainty and source-clock accuracy.",
    );
    let wide = ui.available_width() >= 620.0;
    let mut choice = None;
    egui::Grid::new("observed-motion-table")
        .striped(true)
        .spacing(egui::vec2(12.0, 7.0))
        .show(ui, |ui| {
            for heading in if wide {
                &["Station", "PGA", "PGV", "Revision", "Position"][..]
            } else {
                &["Station", "Vector peaks"][..]
            } {
                ui.strong(*heading);
            }
            ui.end_row();
            for item in observations {
                let motion = &item.payload;
                let position = if motion.location.is_some() {
                    "Located"
                } else {
                    "Unavailable"
                };
                let pga = compact_peak(&motion.pga);
                let pgv = compact_peak(&motion.pgv);
                let selected = selected == Some(&item.product_id);
                let label = format!("{}  {}", motion.station_id, motion.component_group);
                let full = format!(
                    "{label} · PGA {} · PGV {} · revision {} · position {position} · {}",
                    views::motion_value(&motion.pga),
                    views::motion_value(&motion.pgv),
                    item.revision.get(),
                    item.product_id
                );
                let response = ui.selectable_label(selected, label);
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::SelectableLabel,
                        true,
                        selected,
                        &full,
                    )
                });
                if response.on_hover_text(full).clicked() {
                    choice = Some(item.product_id.clone());
                }
                if wide {
                    ui.monospace(&pga)
                        .on_hover_text(views::motion_value(&motion.pga));
                    ui.monospace(&pgv)
                        .on_hover_text(views::motion_value(&motion.pgv));
                    ui.monospace(item.revision.get().to_string());
                    ui.label(position);
                } else {
                    ui.vertical(|ui| {
                        ui.monospace(format!("PGA  {pga}"))
                            .on_hover_text(views::motion_value(&motion.pga));
                        ui.monospace(format!("PGV  {pgv}"))
                            .on_hover_text(views::motion_value(&motion.pgv));
                        ui.small(format!(
                            "Revision {} · position {position}",
                            item.revision.get()
                        ));
                    });
                }
                ui.end_row();
            }
        });
    choice
}

fn compact_peak(measurement: &eew_products::ground_motion_v2::MotionMeasurement) -> String {
    measurement.peaks.as_ref().map_or_else(
        || "Unavailable".to_owned(),
        |peaks| format!("{:.3e} {}", peaks.three_component_vector, measurement.units),
    )
}

pub(crate) fn accessibility_text(projected: &Projected, selected: Option<&OpaqueId>) -> String {
    let located = projected
        .station_motion()
        .iter()
        .filter(|p| p.payload.location.is_some())
        .count();
    format!(
        "{located} motion observations with original positions; {} motion windows without a position; {} live products withheld. Selected motion observation: {}. Station squares identify observed motion. A hollow square means the displayed measure has no value. A clipped corner indicates clipping and an outer outline marks selection. Select motion observations from Stations with the keyboard.",
        projected.station_motion().len() - located,
        projected.display_withheld_count(),
        selected.map_or("none", OpaqueId::as_str)
    )
}
