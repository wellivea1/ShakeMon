//! Explicit inspection of original native cells. Geographic lookup selects a
//! cell; it never interpolates values or reuses another field's array index.

use crate::{
    projection::Projected,
    theme::{field, note, section},
};
use eew_backend::site::policy::current::{CurrentSiteDecisionStatus, DirectMotionParent};
use eew_domain::ContentHash;
use eew_products::{
    arrival::ArrivalField,
    direct_motion::{DirectMotionNowcast, MotionMeasure},
    geometry::GeoPoint,
    grid::Grid,
    ground_motion::{CellQuality, GroundMotionGrid},
    source_intensity::SourceIntensityField,
    source_prediction::SourcePredictionField,
};
use eew_protocol::{OpaqueId, Revision};
use eew_viz::{
    camera::{DisplayTransform, MapCameraState},
    format,
    marks::push_pin,
    raster::Scene,
};

#[derive(Clone, Copy)]
pub(crate) enum NativeField<'a> {
    Arrival(&'a ArrivalField),
    Direct(&'a DirectMotionNowcast),
    Prediction(&'a SourcePredictionField),
    Intensity(&'a SourceIntensityField),
    Motion(&'a GroundMotionGrid),
}

pub(crate) fn fields(projected: &Projected) -> Vec<NativeField<'_>> {
    let mut fields: Vec<_> = projected
        .arrival_fields()
        .into_iter()
        .map(NativeField::Arrival)
        .chain(
            projected
                .direct_nowcasts()
                .iter()
                .map(|p| NativeField::Direct(&p.payload)),
        )
        .chain(
            projected
                .source_predictions()
                .iter()
                .map(|p| NativeField::Prediction(&p.payload)),
        )
        .chain(
            projected
                .source_intensities()
                .iter()
                .map(|p| NativeField::Intensity(&p.payload)),
        )
        .chain(projected.motions().into_iter().map(NativeField::Motion))
        .collect();
    fields.sort_by(|a, b| a.id().cmp(b.id()));
    fields
}

impl<'a> NativeField<'a> {
    pub(crate) fn id(self) -> &'a str {
        match self {
            Self::Arrival(f) => &f.product_id,
            Self::Direct(f) => &f.product_id,
            Self::Prediction(f) => &f.product_id,
            Self::Intensity(f) => &f.product_id,
            Self::Motion(f) => &f.product_id,
        }
    }
    pub(crate) fn grid(self) -> &'a Grid {
        match self {
            Self::Arrival(f) => &f.grid,
            Self::Direct(f) => &f.config.grid,
            Self::Prediction(f) => &f.config.grid,
            Self::Intensity(f) => &f.input_prediction.config.grid,
            Self::Motion(f) => &f.grid,
        }
    }
    pub(crate) fn label(self) -> String {
        match self {
            Self::Arrival(f) => format!("Conditional {} · {}", f.phase.label(), self.id()),
            Self::Direct(f) => format!("Direct {} · {}", f.measure.label(), self.id()),
            Self::Prediction(f) => format!("Source {:?} · {}", f.measure, self.id()),
            Self::Intensity(f) => format!(
                "Source MMI from {:?} · {}",
                f.input_prediction.measure,
                self.id()
            ),
            Self::Motion(f) => format!("{} {} · {}", f.product_kind.label(), f.measure, self.id()),
        }
    }
    pub(crate) fn cell(self, point: &GeoPoint) -> Option<(u32, u32, usize)> {
        let grid = self.grid();
        let (row, column) = grid.cell_containing(point.latitude_deg(), point.longitude_deg())?;
        let index = usize::try_from(row)
            .ok()?
            .checked_mul(usize::try_from(grid.columns()).ok()?)?
            .checked_add(usize::try_from(column).ok()?)?;
        Some((row, column, index))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    id: String,
    field_origin: Option<OpaqueId>,
    original: Option<EventField>,
    watch: Option<WatchField>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WatchField {
    parent: DirectMotionParent,
    cut_sha256: ContentHash,
    current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EventField {
    source_id: String,
    source_revision: u32,
    field_revision: Revision,
}

impl Selection {
    pub(crate) fn product(id: String) -> Self {
        Self {
            id,
            field_origin: None,
            original: None,
            watch: None,
        }
    }

    fn from_map(id: &str, field_origin: &OpaqueId) -> Self {
        Self {
            id: id.to_owned(),
            field_origin: Some(field_origin.clone()),
            original: None,
            watch: None,
        }
    }

    pub(crate) fn from_event(
        projected: &Projected,
        id: &str,
        source_id: &str,
        source_revision: u32,
    ) -> Option<Self> {
        let (field_origin, field_revision) = projected.current_field_origin(id)?;
        Some(Self {
            id: id.to_owned(),
            field_origin: Some(field_origin.clone()),
            original: Some(EventField {
                source_id: source_id.to_owned(),
                source_revision,
                field_revision,
            }),
            watch: None,
        })
    }

    pub(crate) fn from_watch(
        projected: &Projected,
        parent: &DirectMotionParent,
    ) -> Option<(Self, MotionMeasure)> {
        let (admitted, cut_sha256) = watch_motion_binding(projected)?;
        if admitted != parent {
            return None;
        }
        let grid = projected.direct_nowcasts().iter().find(|grid| {
            grid.product_id == parent.product_id && grid.revision == parent.revision
        })?;
        let id = &grid.payload.product_id;
        (projected.current_field_origin(id) == Some((&parent.product_id, parent.revision))).then(
            || {
                (
                    Self {
                        id: id.clone(),
                        field_origin: Some(parent.product_id.clone()),
                        original: None,
                        watch: Some(WatchField {
                            parent: parent.clone(),
                            cut_sha256,
                            current: true,
                        }),
                    },
                    grid.payload.measure,
                )
            },
        )
    }

    pub(crate) fn needs_watch_refresh(&self) -> bool {
        self.watch.as_ref().is_some_and(|watch| watch.current)
    }

    pub(crate) fn has_current_watch_binding(&self, projected: &Projected) -> bool {
        self.watch.as_ref().is_some_and(|watch| {
            watch.current
                && watch_motion_binding(projected) == Some((&watch.parent, watch.cut_sha256))
        })
    }

    pub(crate) fn withhold_watch(&mut self) {
        if let Some(watch) = &mut self.watch {
            watch.current = false;
        }
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn original_source_revision(&self) -> Option<(&str, u32)> {
        let original = self.original.as_ref()?;
        Some((&original.source_id, original.source_revision))
    }

    pub(crate) fn resolve<'a>(&self, projected: &'a Projected) -> Option<NativeField<'a>> {
        self.resolve_from(projected, &fields(projected))
    }

    fn resolve_from<'a>(
        &self,
        projected: &'a Projected,
        available: &[NativeField<'a>],
    ) -> Option<NativeField<'a>> {
        let (origin, revision) = projected.current_field_origin(&self.id)?;
        if self
            .field_origin
            .as_ref()
            .is_some_and(|held| held != origin)
        {
            return None;
        }
        let mut matches = available.iter().copied().filter(|f| f.id() == self.id);
        let field = matches.next()?;
        if matches.next().is_some()
            || self.original.as_ref().is_some_and(|original| {
                revision != original.field_revision || !original.matches(projected, field)
            })
            || self.watch.as_ref().is_some_and(|watch| {
                revision != watch.parent.revision
                    || !matches!(field, NativeField::Direct(_))
                    || !self.has_current_watch_binding(projected)
            })
        {
            return None;
        }
        Some(field)
    }
}

fn watch_motion_binding(projected: &Projected) -> Option<(&DirectMotionParent, ContentHash)> {
    match &projected.current_site_decision()?.status {
        CurrentSiteDecisionStatus::Active {
            parent, cut_sha256, ..
        }
        | CurrentSiteDecisionStatus::EvaluatedBelowThreshold {
            parent, cut_sha256, ..
        } => Some((parent, *cut_sha256)),
        _ => None,
    }
}

impl EventField {
    fn matches(&self, projected: &Projected, field: NativeField<'_>) -> bool {
        let source_matches =
            |id: &str, revision: u32| id == self.source_id && revision == self.source_revision;
        let source_current = projected
            .current_source_revisions()
            .any(|(id, revision)| source_matches(id, revision));
        let reference = format!("{}:{}", self.source_id, self.source_revision);
        source_current
            && match field {
                NativeField::Arrival(field) => field.source_revision_id == reference,
                NativeField::Motion(field) => {
                    field.source_revision_id.as_deref() == Some(reference.as_str())
                }
                NativeField::Prediction(field) => {
                    source_matches(&field.source.product_id, field.source.revision)
                }
                NativeField::Intensity(field) => {
                    let source = &field.input_prediction.source;
                    source_matches(&source.product_id, source.revision)
                }
                NativeField::Direct(_) => false,
            }
    }
}

/// Map selections follow the admitted envelope across compatible revisions.
/// Events selects the exact source and field revisions for inspection.
pub(crate) fn picker(
    ui: &mut egui::Ui,
    projected: &Projected,
    selected: &mut Option<Selection>,
) -> bool {
    let available = fields(projected);
    let resolved = selected
        .as_ref()
        .and_then(|selection| selection.resolve_from(projected, &available));
    let caption = resolved.map_or_else(
        || {
            selected.as_ref().map_or_else(
                || "Map inspection".to_owned(),
                |selection| format!("Unavailable · {}", selection.id()),
            )
        },
        NativeField::label,
    );
    let mut changed = false;
    let selector = egui::ComboBox::from_id_salt("native-field-picker")
        .width(ui.available_width())
        .truncate()
        .selected_text(caption)
        .show_ui(ui, |ui| {
            if ui
                .selectable_label(selected.is_none(), "Map inspection")
                .clicked()
            {
                *selected = None;
                changed = true;
            }
            if available
                .windows(2)
                .any(|pair| pair[0].id() == pair[1].id())
            {
                note(
                    ui,
                    "Fields sharing a display ID are unavailable for inspection.",
                );
            }
            for choices in available.chunk_by(|left, right| left.id() == right.id()) {
                for original in choices {
                    let response = ui.add_enabled(
                        choices.len() == 1,
                        egui::Button::selectable(
                            resolved.is_some_and(|held| held.id() == original.id()),
                            original.label(),
                        ),
                    );
                    if response.clicked()
                        && let Some((origin, _)) = projected.current_field_origin(original.id())
                    {
                        *selected = Some(Selection::from_map(original.id(), origin));
                        changed = true;
                    }
                }
            }
        });
    ui.ctx()
        .accesskit_node_builder(selector.response.id, |node| {
            node.set_label("Native scientific field")
        });
    changed
}

/// Native row/column controls also allow inspection without a pointer.
pub(crate) fn cell_picker(
    ui: &mut egui::Ui,
    projected: &Projected,
    selection: &Selection,
    held: &mut Option<GeoPoint>,
) {
    let Some(original) = selection.resolve(projected) else {
        return;
    };
    native_cell_picker(ui, original, held);
}

pub(crate) fn native_cell_picker(
    ui: &mut egui::Ui,
    original: NativeField<'_>,
    held: &mut Option<GeoPoint>,
) {
    let grid = original.grid();
    let (mut row, mut column, _) = held
        .as_ref()
        .and_then(|p| original.cell(p))
        .unwrap_or((0, 0, 0));
    ui.horizontal(|ui| {
        let label = ui.label("Row");
        let row_changed = ui
            .add(egui::DragValue::new(&mut row).range(0..=grid.rows() - 1))
            .labelled_by(label.id)
            .changed();
        let label = ui.label("Column");
        let column_changed = ui
            .add(egui::DragValue::new(&mut column).range(0..=grid.columns() - 1))
            .labelled_by(label.id)
            .changed();
        if ui.button("Hold cell").clicked() || row_changed || column_changed {
            *held = grid.cell_center(row, column).ok();
        }
    });
}

#[expect(
    clippy::cast_precision_loss,
    reason = "original UTC durations converted only for replay presentation"
)]
fn direct_current(value: &DirectMotionNowcast, clock: Option<f64>, live: bool) -> bool {
    if live {
        return value.live_timing.is_some();
    }
    if value.live_timing.is_some() {
        return false;
    }
    let relative = |at| (i128::from(at) - i128::from(value.session_start_unix_nanos)) as f64 / 1e9;
    clock.is_some_and(|now| {
        now >= relative(value.available_at_unix_nanos) && now < relative(value.expiry_unix_nanos)
    })
}

pub(super) fn prediction_current(
    value: &SourcePredictionField,
    clock: Option<f64>,
    live: bool,
) -> bool {
    !live
        && value.source.live_timing.is_none()
        && clock.is_some_and(|now| {
            now >= value.source.generated_time_s
                && value
                    .source
                    .expiry_time_s
                    .is_some_and(|expiry| now < expiry)
        })
}

fn unavailable(ui: &mut egui::Ui, projected: &Projected, selection: &Selection) {
    let id = selection.id();
    field(ui, "Product", id);
    if selection.watch.is_some() {
        note(
            ui,
            "The original Watch decision evidence is no longer current. Open the current assessment from Watch Details.",
        );
        return;
    }
    if let Some(original) = &selection.original {
        field(
            ui,
            "Selected source revision",
            &format!("{}:{}", original.source_id, original.source_revision),
        );
    }
    let origin = selection.field_origin.as_ref().map_or(id, OpaqueId::as_str);
    let reason = projected
        .current()
        .into_iter()
        .chain(projected.withdrawn())
        .find(|p| p.product_id.as_str() == origin)
        .and_then(|p| {
            p.display_withheld_reason
                .as_deref()
                .or(p.status_reason.as_deref())
        });
    note(
        ui,
        reason.unwrap_or_else(|| {
            if selection.original.is_some() {
                "Selected source field is unavailable. Open the current revision in Events."
            } else {
                "Field unavailable in the current coherent backend state."
            }
        }),
    );
}

/// Cell identity, coordinates and the interval must remain readable in the
/// compact inspector. Stacking these avoids truncation in a narrow value column.
fn detail(ui: &mut egui::Ui, label: &str, value: &str) {
    note(ui, label);
    ui.label(egui::RichText::new(value).font(egui::FontId::monospace(crate::theme::MONO_PT)));
}

pub(crate) fn inspector(
    ui: &mut egui::Ui,
    projected: &Projected,
    selection: &Selection,
    point: Option<&GeoPoint>,
    clock: Option<f64>,
    held: bool,
) {
    section(ui, "Original native field");
    let Some(original) = selection.resolve(projected) else {
        unavailable(ui, projected, selection);
        return;
    };
    note(
        ui,
        "This inspects the selected original field. The painted surface keeps its own track and scale.",
    );
    inspect_native_field(ui, original, point, clock, projected.is_live_shadow(), held);
}

pub(crate) fn inspect_native_field(
    ui: &mut egui::Ui,
    original: NativeField<'_>,
    point: Option<&GeoPoint>,
    clock: Option<f64>,
    live: bool,
    held: bool,
) {
    field(ui, "Track", &original.label());
    field(ui, "Native grid", &original.grid().grid_id);
    let Some(point) = point else {
        note(ui, "Hover the map, or click to hold a geographic location.");
        return;
    };
    let Some((row, column, index)) = original.cell(point) else {
        note(
            ui,
            "Selected location is outside this original grid; no value is reported.",
        );
        return;
    };
    let Ok(centre) = original.grid().cell_center(row, column) else {
        return;
    };
    detail(
        ui,
        "Native cell",
        &format!(
            "r{row:03}c{column:03} · index {index}{}",
            if held { " · held" } else { " · hovering" }
        ),
    );
    detail(
        ui,
        "Original cell centre",
        &format!(
            "{:.5}, {:.5}",
            centre.latitude_deg(),
            centre.longitude_deg()
        ),
    );
    let clock = if live {
        None
    } else {
        clock.filter(|now| now.is_finite())
    };
    match original {
        NativeField::Arrival(f) => {
            field(ui, "Source revision", &f.source_revision_id);
            field(ui, "Velocity model", &f.velocity_model_id);
            if let (Some(earliest), Some(nominal), Some(latest)) = (
                f.earliest_s.get(index),
                f.nominal_s.get(index),
                f.latest_s.get(index),
            ) {
                if nominal.is_finite() && *nominal < f64::MAX {
                    let state = clock.map_or(format::Arrival::ReferenceOnly, |now| {
                        format::Arrival::classify(
                            *nominal,
                            now,
                            Some(((*latest - *earliest) / 2.0).max(0.0)),
                        )
                    });
                    field(ui, "Arrival", &state.render(f.phase.label()));
                    detail(
                        ui,
                        "Original earliest / nominal / latest",
                        &format!(
                            "{earliest:.6} / {nominal:.6} / {latest:.6} s; original field epoch"
                        ),
                    );
                } else {
                    note(ui, "Arrival unavailable at this original cell.");
                }
            }
            field(
                ui,
                "Extrapolated",
                &f.extrapolated
                    .get(index)
                    .copied()
                    .unwrap_or(false)
                    .to_string(),
            );
            note(
                ui,
                "Declared model sensitivity; total source/clock uncertainty and calibrated coverage unknown. No live countdown.",
            );
        }
        NativeField::Direct(f) => {
            field(ui, "Revision", &f.revision.to_string());
            field(ui, "Basis", "Source independent; authored spatial envelope");
            if let Some(cell) = f.cells.get(index) {
                if direct_current(f, clock, live) {
                    field(
                        ui,
                        f.measure.label(),
                        &cell.value_si.map_or_else(
                            || "Unavailable; no supported value".to_owned(),
                            |value| format!("{value:.6e} {}", f.measure.units()),
                        ),
                    );
                } else {
                    note(
                        ui,
                        "Values withheld: original publication/expiry or clock basis unavailable.",
                    );
                }
                field(
                    ui,
                    "Station contributors",
                    &cell.contributing_inputs.len().to_string(),
                );
                field(ui, "Extrapolated", &cell.extrapolated.to_string());
            }
            field(ui, "Uncertainty", "Unknown total spatial uncertainty");
            note(ui, &f.qualification);
        }
        NativeField::Prediction(f) => {
            field(ui, "Revision", &f.revision.to_string());
            field(
                ui,
                "Source",
                &format!("{}:{}", f.source.product_id, f.source.revision),
            );
            if let Some(cell) = f.cells.get(index) {
                if (live && f.source.live_timing.is_some()) || prediction_current(f, clock, live) {
                    field(
                        ui,
                        "Original median",
                        &cell.prediction.as_ref().map_or_else(
                            || format!("Unavailable: {:?}", cell.unavailable_reason),
                            |p| format!("{:.6e} {}", p.median_si, f.units),
                        ),
                    );
                    if let Some(value) = &cell.prediction {
                        field(
                            ui,
                            "Model aleatory ln sigma",
                            &value.model_aleatory_sigma_ln.to_string(),
                        );
                    }
                } else {
                    note(
                        ui,
                        "Values withheld: original source publication/expiry or replay clock unavailable.",
                    );
                }
            }
            field(
                ui,
                "Total uncertainty",
                "Unknown; model scatter is not total uncertainty",
            );
            note(ui, &f.qualification);
        }
        NativeField::Intensity(f) => {
            field(ui, "Revision", &f.revision.to_string());
            field(
                ui,
                "Prediction parent",
                &format!(
                    "{}:{}; {:?}",
                    f.input_prediction.product_id,
                    f.input_prediction.revision,
                    f.input_prediction.measure
                ),
            );
            if let Some(cell) = f.cells.get(index) {
                if prediction_current(&f.input_prediction, clock, live) {
                    field(
                        ui,
                        "Cell-centre MMI",
                        &cell.estimate.as_ref().map_or_else(
                            || format!("Unavailable: {:?}", cell.unavailable_reason),
                            |p| format!("{:.3} MMI ({:?})", p.value, p.basis),
                        ),
                    );
                    if let Some(value) = &cell.estimate {
                        field(
                            ui,
                            "GMICE conversion scatter",
                            &format!("{} MMI; clipping {}", value.sigma, value.clipped),
                        );
                    }
                } else {
                    note(
                        ui,
                        "Values withheld: original prediction parent clock/lease unavailable.",
                    );
                }
            }
            field(
                ui,
                "Total uncertainty",
                "Unknown; input, component and GMICE scatter stay separate",
            );
            note(ui, &f.qualification);
        }
        NativeField::Motion(f) => {
            field(ui, "Basis", f.product_kind.label());
            let quality = f
                .quality
                .get(index)
                .copied()
                .unwrap_or(CellQuality::Missing);
            if clock.is_some()
                && !live
                && quality != CellQuality::Missing
                && quality != CellQuality::Unsupported
            {
                if let Some(value) = f.values.get(index) {
                    field(ui, &f.measure, &format!("{value:.6e} {}", f.units));
                }
                if let Some(sigma) = f.sigma_ln.get(index) {
                    field(ui, "Declared ln sigma", &sigma.to_string());
                }
            } else {
                note(
                    ui,
                    "Values withheld: cell unavailable or current clock basis unknown.",
                );
            }
            field(ui, "Quality", &format!("{quality:?}"));
            note(ui, &f.qualification);
        }
    }
    if live {
        note(
            ui,
            "Development live shadow; host/source clocks and delivery accuracy unqualified.",
        );
    }
}

/// Use the chosen grid's transform to mark its original cell. A transform for
/// the painted field would give the wrong cell size and origin on another grid.
pub(crate) fn push_held_cell(
    scene: &mut Scene,
    projected: &Projected,
    selection: &Selection,
    point: &GeoPoint,
    camera: Option<&MapCameraState>,
) {
    let Some(original) = selection.resolve(projected) else {
        return;
    };
    let Some((row, column, _)) = original.cell(point) else {
        return;
    };
    let Some(projection) = camera.and_then(|c| c.display_transform(original.grid()).ok()) else {
        return;
    };
    push_pin(scene, &projection, original.grid(), row, column);
}

pub(crate) fn geographic_focus(
    projection: &DisplayTransform,
    point: eew_viz::raster::Point,
) -> Option<GeoPoint> {
    let (latitude, longitude) = projection.unproject(point);
    GeoPoint::new(latitude, longitude, 0.0).ok()
}

pub(crate) fn accessibility_text(
    projected: &Projected,
    selection: Option<&Selection>,
    point: Option<&GeoPoint>,
) -> String {
    let Some(selection) = selection else {
        return String::new();
    };
    let Some(original) = selection.resolve(projected) else {
        return format!(
            "Selected original field {} unavailable; no retained values.",
            selection.id()
        );
    };
    let cell = point.and_then(|p| original.cell(p)).map_or_else(
        || "no held native cell".to_owned(),
        |(row, column, _)| format!("held original cell row {row}, column {column}"),
    );
    format!(
        "Selected {}; native grid {}; {cell}. Painted surface retains its own track and scale.",
        original.label(),
        original.grid().grid_id
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use eew_products::arrival::{
        ArrivalFieldRequest, Phase, VelocityModel, point_source_arrival_field,
    };

    fn arrival(grid: &Grid, id: &str) -> ArrivalField {
        arrival_for_phase(grid, id, Phase::P)
    }

    fn arrival_for_phase(grid: &Grid, id: &str, phase: Phase) -> ArrivalField {
        point_source_arrival_field(
            ArrivalFieldRequest {
                product_id: id.to_owned(),
                source_revision_id: "source:1".to_owned(),
                phase,
                origin_time_s: 0.0,
                model: &VelocityModel::new("authored", 6.0, 3.5, 0.1).expect("model"),
                grid,
                evidence_class: "synthetic_fault_injection".to_owned(),
            },
            &GeoPoint::new(35.0, -118.0, 10.0).expect("source"),
        )
        .expect("arrival")
    }

    fn projected(values: &[ArrivalField]) -> Projected {
        let template = crate::projection::bundled_envelopes_for_tests(40_000_000_000).remove(0);
        let envelopes: Vec<_> = values
            .iter()
            .map(|value| {
                let mut e = template.clone();
                e.product_id = eew_protocol::OpaqueId::new("test", &value.product_id).expect("id");
                e.product_kind = eew_protocol::ProductKind::ArrivalField;
                e.payload_schema_version = ArrivalField::SCHEMA.to_owned();
                e.payload = serde_json::to_value(value).expect("payload");
                e.lifecycle = eew_protocol::Lifecycle::Active;
                e
            })
            .collect();
        Projected::from_envelopes(&envelopes)
    }

    fn text(projected: &Projected, id: &str, point: &GeoPoint, clock: Option<f64>) -> String {
        let selection = Selection::product(id.to_owned());
        let tree = crate::a11y::tree_of(|ui| {
            inspector(ui, projected, &selection, Some(point), clock, true)
        });
        tree.nodes
            .iter()
            .flat_map(|(_, node)| [node.label(), node.value()])
            .flatten()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn click_picker_option(projected: &Projected, label: &str) -> Option<Selection> {
        let ctx = egui::Context::default();
        crate::install_fonts(&ctx);
        crate::apply_theme(&ctx);
        ctx.enable_accesskit();
        let mut selection = None;
        let frame = |input, selection: &mut Option<Selection>| {
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_min_size(egui::vec2(900.0, 600.0));
                    picker(ui, projected, selection);
                });
            })
            .platform_output
            .accesskit_update
        };
        let target = |tree: accesskit::TreeUpdate, label: &str| {
            tree.nodes
                .into_iter()
                .find_map(|(id, node)| (node.label() == Some(label)).then_some(id))
        };
        let click = |target| egui::RawInput {
            events: vec![egui::Event::AccessKitActionRequest(
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target,
                    data: None,
                },
            )],
            ..Default::default()
        };
        let combo = (0..2)
            .filter_map(|_| frame(egui::RawInput::default(), &mut selection))
            .find_map(|tree| target(tree, "Native scientific field"))
            .expect("native field combo box");
        let opened = frame(click(combo), &mut selection);
        let option = opened
            .into_iter()
            .chain((0..2).filter_map(|_| frame(egui::RawInput::default(), &mut selection)))
            .find_map(|tree| target(tree, label))
            .expect("native field menu option");
        let _ = frame(click(option), &mut selection);
        selection
    }

    #[test]
    fn manual_field_picker_withholds_aliases_and_follows_the_chosen_envelope()
    -> Result<(), Box<dyn std::error::Error>> {
        use eew_protocol::{Lifecycle, Operation, ProductKind, ProductStore, RevisionJournal};

        let journal = RevisionJournal::new(
            OpaqueId::new("test", "service.field-picker")?,
            OpaqueId::new("test", "epoch.field-picker")?,
            16,
        )?;
        let mut store = ProductStore::new(journal);
        let project = |store: &ProductStore| {
            Projected::from_envelopes(&store.products().into_iter().cloned().collect::<Vec<_>>())
        };
        let grid = Grid::new("original-p", 34.0, 36.0, -119.0, -117.0, 2, 2)?;
        let other_grid = Grid::new("original-s", 34.0, 36.0, -119.0, -117.0, 2, 2)?;
        let p = arrival(&grid, "shared-display-id");
        let s = arrival_for_phase(&other_grid, &p.product_id, Phase::S);
        let template = crate::projection::bundled_envelopes_for_tests(40_000_000_000).remove(0);
        let envelope = |id, body: &ArrivalField| -> Result<_, Box<dyn std::error::Error>> {
            let mut envelope = template.clone();
            envelope.product_id = OpaqueId::new("test", id)?;
            envelope.product_kind = ProductKind::ArrivalField;
            envelope.payload_schema_version = ArrivalField::SCHEMA.to_owned();
            envelope.payload = serde_json::to_value(body)?;
            envelope.revision = Revision::FIRST;
            envelope.lifecycle = Lifecycle::Active;
            Ok(envelope)
        };
        let mut original = envelope("original.envelope.p", &p)?;
        store.apply(Operation::Upsert, original.clone())?;
        let first = project(&store);

        original.revision = Revision::new(2)?;
        original.payload["grid"]["grid_id"] = serde_json::json!("revised-p");
        store.apply(Operation::Upsert, original.clone())?;
        let revised = project(&store);

        store.apply(Operation::Upsert, envelope("original.envelope.s", &s)?)?;
        let ambiguous = project(&store);
        assert_eq!(ambiguous.arrival_fields().len(), 2);
        let attempted = click_picker_option(&ambiguous, &NativeField::Arrival(&s).label());
        assert!(
            attempted.is_none(),
            "choosing S with a shared display ID can silently inspect P, got grid {:?}",
            attempted
                .as_ref()
                .and_then(|selection| selection.resolve(&ambiguous))
                .map(|field| field.grid().grid_id.as_str())
        );

        let selected = click_picker_option(&first, &NativeField::Arrival(&p).label())
            .ok_or("explicit selection of the unambiguous P field")?;
        assert_eq!(
            selected
                .resolve(&revised)
                .map(|field| field.grid().grid_id.as_str()),
            Some("revised-p")
        );
        assert!(selected.resolve(&ambiguous).is_none());
        assert!(
            Selection::product(p.product_id)
                .resolve(&ambiguous)
                .is_none()
        );

        original.revision = Revision::new(3)?;
        original.lifecycle = Lifecycle::Cancelled;
        original.status_reason = Some("Authored P origin withdrawn".to_owned());
        store.apply(Operation::Cancel, original)?;
        let remaining = project(&store);
        assert!(selected.resolve(&remaining).is_none());
        let selected = click_picker_option(&remaining, &NativeField::Arrival(&s).label())
            .ok_or("explicit selection of the remaining S field")?;
        assert_eq!(
            selected
                .resolve(&remaining)
                .map(|field| field.grid().grid_id.as_str()),
            Some("original-s")
        );
        Ok(())
    }

    #[test]
    fn different_native_grid_inspection_reads_its_own_original_cell() {
        let painted = Grid::new("painted", 34.0, 36.0, -119.0, -117.0, 2, 2).expect("grid");
        let native = Grid::new("native", 34.0, 36.0, -119.0, -117.0, 3, 4).expect("grid");
        let mut chosen = arrival(&native, "b-native");
        let point = native.cell_center(1, 2).expect("point");
        assert_eq!(NativeField::Arrival(&chosen).cell(&point), Some((1, 2, 6)));
        assert_ne!(
            NativeField::Arrival(&arrival(&painted, "a-painted"))
                .cell(&point)
                .expect("cell")
                .2,
            6
        );
        chosen.earliest_s[6] = 101.0;
        chosen.nominal_s[6] = 102.0;
        chosen.latest_s[6] = 103.0;
        let p = projected(&[arrival(&painted, "a-painted"), chosen]);
        let rendered = text(&p, "b-native", &point, None);
        assert!(rendered.contains("r001c002 · index 6 · held"), "{rendered}");
        assert!(
            rendered.contains("101.000000 / 102.000000 / 103.000000"),
            "{rendered}"
        );
        assert!(
            rendered.contains("conditional reference; no countdown"),
            "{rendered}"
        );
        assert!(!rendered.contains("in 102"), "{rendered}");
    }

    #[test]
    fn outside_native_grid_and_withdrawn_selection_never_fall_back() {
        let grid = Grid::new("native", 34.0, 36.0, -119.0, -117.0, 2, 2).expect("grid");
        let p = projected(&[arrival(&grid, "selected")]);
        let outside = GeoPoint::new(38.0, -118.0, 0.0).expect("point");
        assert!(text(&p, "selected", &outside, Some(0.0)).contains("outside this original grid"));
        assert!(text(&p, "gone", &outside, Some(0.0)).contains("Field unavailable"));
        assert!(
            accessibility_text(&p, Some(&Selection::product("gone".into())), Some(&outside))
                .contains("no retained values")
        );
    }

    #[test]
    fn native_cell_controls_have_keyboard_accessible_names() {
        let grid = Grid::new("native", 34.0, 36.0, -119.0, -117.0, 2, 2).expect("grid");
        let p = projected(&[arrival(&grid, "selected")]);
        let mut held = None;
        let selection = Selection::product("selected".into());
        let tree = crate::a11y::tree_of(|ui| cell_picker(ui, &p, &selection, &mut held));
        for expected in ["Row", "Column", "Hold cell"] {
            assert!(
                tree.nodes.iter().any(|(_, node)| {
                    node.label() == Some(expected)
                        || node.labelled_by().iter().any(|label| {
                            tree.nodes
                                .iter()
                                .any(|(id, value)| id == label && value.value() == Some(expected))
                        })
                }),
                "{expected}"
            );
        }
    }
}
