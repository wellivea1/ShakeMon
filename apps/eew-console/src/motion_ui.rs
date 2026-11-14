//! Selection of original finite-window station observations, without a v1
//! adapter, inferred position, intensity colour or invented data age.

use crate::{
    projection::{Projected, StationProduct},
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
            original_inputs(ui, item, selected)
        });
        keyboard_scroll(ui, &mut output, "Motion observation and original inputs");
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
    keyboard_scroll(ui, &mut values, "Motion values and qualifications");
    theme::rule(ui);
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt("motion-inspector-inputs")
        .min_scrolled_height(0.0)
        .auto_shrink([false, true]);
    if changed {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll
        .show(ui, |ui| original_inputs(ui, item, selected))
        .inner
}

fn identity(ui: &mut egui::Ui, item: &StationProduct<StationMotionObservation>) {
    section(ui, "Selected motion observation");
    field(ui, "Station", &item.payload.station_id);
    field(ui, "Component group", &item.payload.component_group);
    field(ui, "Observation", item.product_id.as_str());
    field(ui, "Revision", &item.revision.get().to_string());
}

fn keyboard_scroll<R>(
    ui: &mut egui::Ui,
    values: &mut egui::scroll_area::ScrollAreaOutput<R>,
    label: &str,
) {
    if values.content_size.y > values.inner_rect.height() {
        let focus = ui.interact(
            values.inner_rect,
            values.id.with("keyboard"),
            egui::Sense::focusable_noninteractive(),
        );
        focus.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Panel,
                true,
                format!("{label}; use arrow keys or Page Up and Page Down to scroll"),
            )
        });
        if focus.has_focus() {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    focus.id,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
            ui.painter().rect_stroke(
                values.inner_rect,
                0.0,
                ui.visuals().selection.stroke,
                egui::StrokeKind::Inside,
            );
            let delta = ui.input_mut(|input| {
                let mut delta = 0.0;
                for (key, distance) in [
                    (egui::Key::ArrowDown, ui.spacing().interact_size.y),
                    (egui::Key::ArrowUp, -ui.spacing().interact_size.y),
                    (egui::Key::PageDown, values.inner_rect.height()),
                    (egui::Key::PageUp, -values.inner_rect.height()),
                ] {
                    if input.consume_key(egui::Modifiers::NONE, key) {
                        delta += distance;
                    }
                }
                delta
            });
            if delta != 0.0 {
                values.state.offset.y = (values.state.offset.y + delta)
                    .clamp(0.0, values.content_size.y - values.inner_rect.height());
                values.state.store(ui.ctx(), values.id);
                ui.ctx().request_repaint();
            }
        }
    }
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
    selected: &OpaqueId,
) -> Option<String> {
    let motion = &item.payload;
    let mut channel = None;
    egui::CollapsingHeader::new("Original window and inputs")
        .id_salt(("motion-selection-details", selected.as_str()))
        .show(ui, |ui| {
            stacked_field(ui, "Original observation identity", selected.as_str());
            field(ui, "Producer", &item.producer);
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
                if ui
                    .button(format!("Open waveform {}", input.canonical_source))
                    .clicked()
                {
                    channel = Some(input.canonical_source.clone());
                }
            }
            theme::note(ui, &motion.qualification);
        });
    channel
}

/// Keyboard/screen-reader equivalent of clicking a marker, including windows
/// without a position. No component is silently chosen for the waveform view.
pub(crate) fn selector(
    ui: &mut egui::Ui,
    projected: &Projected,
    selected: Option<&OpaqueId>,
) -> Option<OpaqueId> {
    let mut choice = None;
    if !projected.station_motion().is_empty() {
        section(ui, "Select motion observation");
    }
    for item in projected.station_motion() {
        let label = format!(
            "{} {} · {} · revision {}{}",
            item.payload.station_id,
            item.payload.component_group,
            item.product_id,
            item.revision.get(),
            if item.payload.location.is_none() {
                " · position unavailable"
            } else {
                ""
            }
        );
        if ui
            .selectable_label(selected == Some(&item.product_id), label)
            .clicked()
        {
            choice = Some(item.product_id.clone());
        }
    }
    choice
}

pub(crate) fn accessibility_text(projected: &Projected, selected: Option<&OpaqueId>) -> String {
    let located = projected
        .station_motion()
        .iter()
        .filter(|p| p.payload.location.is_some())
        .count();
    format!(
        "{located} motion observations with original positions; {} motion windows without a position; {} live products withheld. Selected motion observation: {}. Motion markers use neutral fill, not an intensity scale; a hollow marker means no PGA/PGV value, not low motion; clipping uses a notch. Select motion observations from Stations with the keyboard.",
        projected.station_motion().len() - located,
        projected.display_withheld_count(),
        selected.map_or("none", OpaqueId::as_str)
    )
}
