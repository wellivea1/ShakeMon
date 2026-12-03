use super::{Editor, StationSubscription, coverage_inventory};
use crate::{atlas::Atlas, theme};
use eew_viz::tokens::neutral;
use egui::{Key, Modifiers, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Tool {
    #[default]
    Pan,
    Box,
    Polygon,
}
#[derive(Clone)]
pub(super) struct Map {
    center: [f64; 2],
    span: f64,
    tool: Tool,
    add: bool,
    points: Vec<[f64; 2]>,
    box_start: Option<[f64; 2]>,
}
impl Default for Map {
    fn default() -> Self {
        Self {
            center: [0., 0.],
            span: 360.,
            tool: Tool::Pan,
            add: true,
            points: Vec::new(),
            box_start: None,
        }
    }
}
fn nearest_lon(lon: f64, reference: f64) -> f64 {
    reference + (lon - reference + 180.).rem_euclid(360.) - 180.
}
impl Map {
    pub(super) fn fit(&mut self, b: [f64; 4]) {
        let [w, s, e, n] = b;
        let e = if e < w { e + 360. } else { e };
        self.center = [nearest_lon(f64::midpoint(w, e), 0.), f64::midpoint(s, n)];
        self.span = ((e - w).max((n - s) * 2.5) * 1.15).clamp(0.25, 360.);
        self.clear_shape();
    }
    fn clear_shape(&mut self) {
        self.points.clear();
        self.box_start = None;
    }
}

#[derive(Clone, Copy)]
struct Projection {
    map: Rect,
    west: f64,
    east: f64,
    south: f64,
    north: f64,
}
#[expect(
    clippy::cast_possible_truncation,
    reason = "bounded geographic display coordinates"
)]
impl Projection {
    fn new(frame: Rect, c: &Map) -> Self {
        let map = if c.span >= 359.999 {
            Rect::from_center_size(
                frame.center(),
                vec2(
                    frame.width().min(frame.height() * 2.),
                    frame.height().min(frame.width() / 2.),
                ),
            )
        } else {
            frame
        };
        let h = if c.span >= 359.999 {
            180.
        } else {
            (c.span
                * f64::from(map.height() / map.width())
                * c.center[1].to_radians().cos().max(0.2))
            .clamp(0.01, 180.)
        };
        let center = c.center[1].clamp(-90. + h / 2., 90. - h / 2.);
        Self {
            map,
            west: c.center[0] - c.span / 2.,
            east: c.center[0] + c.span / 2.,
            south: center - h / 2.,
            north: center + h / 2.,
        }
    }
    fn geo(self, p: Pos2) -> [f64; 2] {
        [
            self.west
                + f64::from((p.x - self.map.left()) / self.map.width()) * (self.east - self.west),
            self.north
                - f64::from((p.y - self.map.top()) / self.map.height()) * (self.north - self.south),
        ]
    }
    fn raw(self, lon: f64, lat: f64) -> Pos2 {
        pos2(
            self.map.left()
                + ((lon - self.west) / (self.east - self.west)) as f32 * self.map.width(),
            self.map.top()
                + ((self.north - lat) / (self.north - self.south)) as f32 * self.map.height(),
        )
    }
    fn at(self, point: [f64; 2]) -> Pos2 {
        self.raw(
            nearest_lon(point[0], f64::midpoint(self.west, self.east)),
            point[1],
        )
    }
    fn basemap(self, ui: &Ui, atlas: &mut Atlas, dark: bool) {
        let km = (self.north - self.south) * 111.195 / f64::from(self.map.height());
        for shift in [-360., 0., 360.] {
            let w = self.west.max(-180. + shift);
            let e = self.east.min(180. + shift);
            if e <= w {
                continue;
            }
            let clip = Rect::from_two_pos(self.raw(w, self.north), self.raw(e, self.south))
                .intersect(self.map);
            let painter = ui.painter_at(clip);
            atlas.base_extent(
                &painter,
                [w - shift, self.south, e - shift, self.north],
                km,
                |b| Rect::from_two_pos(self.raw(b[0] + shift, b[3]), self.raw(b[2] + shift, b[1])),
                dark,
            );
        }
    }
}

/// Include the boundary. Vertices and the tested point use the same unwrapped world.
fn in_polygon(point: [f64; 2], ring: &[[f64; 2]]) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let lo = ring.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
    let hi = ring.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
    let x = nearest_lon(point[0], f64::midpoint(lo, hi));
    let y = point[1];
    let mut inside = false;
    for (a, b) in ring.iter().zip(ring.iter().cycle().skip(1)) {
        let (ax, ay) = (a[0], a[1]);
        let (bx, by) = (b[0], b[1]);
        let cross = (x - ax) * (by - ay) - (y - ay) * (bx - ax);
        if cross.abs() <= 1e-9
            && x >= ax.min(bx) - 1e-9
            && x <= ax.max(bx) + 1e-9
            && y >= ay.min(by) - 1e-9
            && y <= ay.max(by) + 1e-9
        {
            return true;
        }
        if (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax {
            inside = !inside;
        }
    }
    inside
}

// Tessellate the even-odd interior in horizontal strips. Concave selections
// keep their indentations and share the same inside rule as station selection.
fn fill_ring(p: &egui::Painter, points: &[Pos2], colour: egui::Color32) {
    if points.len() < 3 {
        return;
    }
    let mut ys: Vec<_> = points.iter().map(|p| p.y).collect();
    ys.sort_by(f32::total_cmp);
    ys.dedup();
    let mut mesh = egui::Mesh::default();
    for levels in ys.windows(2) {
        let y0 = levels[0];
        let y1 = levels[1];
        let mid = f32::midpoint(y0, y1);
        let mut cuts: Vec<_> = points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .filter(|(a, b)| (a.y > mid) != (b.y > mid))
            .map(|(a, b)| {
                let x = |y: f32| a.x + (b.x - a.x) * (y - a.y) / (b.y - a.y);
                (x(mid), x(y0), x(y1))
            })
            .collect();
        cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        for pair in cuts.chunks_exact(2) {
            let Ok(i) = u32::try_from(mesh.vertices.len()) else {
                return;
            };
            for pt in [
                pos2(pair[0].1, y0),
                pos2(pair[1].1, y0),
                pos2(pair[1].2, y1),
                pos2(pair[0].2, y1),
            ] {
                mesh.colored_vertex(pt, colour);
            }
            mesh.add_triangle(i, i + 1, i + 2);
            mesh.add_triangle(i, i + 2, i + 3);
        }
    }
    p.add(mesh);
}

impl Editor {
    fn finish_area(&mut self, ring: &[[f64; 2]]) {
        if ring.len() < 3 {
            return;
        }
        let stations = coverage_inventory()
            .iter()
            .filter(|s| {
                self.provider.is_none_or(|p| p == s.id.provider) && in_polygon([s.lon, s.lat], ring)
            })
            .map(|s| s.id.clone())
            .collect::<Vec<_>>();
        self.edit_stations(stations, self.map.add);
        self.map.clear_shape();
    }

    pub(super) fn selector_map(
        &mut self,
        ui: &mut Ui,
        atlas: Option<&mut Atlas>,
        dark: bool,
        height: f32,
    ) {
        let bottom = ui.cursor().min.y + height;
        let mut finish = false;
        ui.horizontal_wrapped(|ui| {
            for (tool, name) in [
                (Tool::Pan, "Pan"),
                (Tool::Box, "Box"),
                (Tool::Polygon, "Polygon"),
            ] {
                if ui.selectable_label(self.map.tool == tool, name).clicked() {
                    self.map.tool = tool;
                    self.map.clear_shape();
                }
            }
            ui.separator();
            ui.selectable_value(&mut self.map.add, true, "Add");
            ui.selectable_value(&mut self.map.add, false, "Remove");
            if self.map.tool == Tool::Polygon {
                finish = ui
                    .add_enabled(self.map.points.len() >= 3, egui::Button::new("Finish"))
                    .clicked();
            }
            if ui
                .add_enabled(self.undo.is_some(), egui::Button::new("Undo"))
                .clicked()
            {
                self.undo_edit();
            }
            if ui.small_button("−").on_hover_text("Zoom out").clicked() {
                self.map.span = (self.map.span * 1.7).min(360.);
            }
            if ui.small_button("+").on_hover_text("Zoom in").clicked() {
                self.map.span = (self.map.span / 1.7).max(0.08);
            }
            egui::ComboBox::from_id_salt("map providers")
                .width(95.)
                .selected_text(
                    self.provider
                        .map_or("All providers", super::CoverageProvider::label),
                )
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.provider, None, "All providers");
                    for p in super::CoverageProvider::ALL {
                        ui.selectable_value(&mut self.provider, Some(p), p.label());
                    }
                });
            if ui
                .add_enabled(
                    !self.draft.stations.is_empty(),
                    egui::Button::new("Fit selection"),
                )
                .clicked()
                && let Some(bounds) = self.draft.bounds()
            {
                self.map.fit(bounds);
            }
            if ui.small_button("World").clicked() {
                self.map.center = [0., 0.];
                self.map.span = 360.;
                self.map.clear_shape();
            }
        });
        let prompt = match self.map.tool {
            Tool::Pan => "Drag to pan. Click a station to change its selection.",
            Tool::Box => "Drag across the stations to include in this edit.",
            Tool::Polygon => "Click vertices. Enter finishes. Backspace removes a vertex.",
        };
        ui.small(prompt);
        let (frame, response) = ui.allocate_exact_size(
            vec2(ui.available_width(), (bottom - ui.cursor().min.y).max(46.)),
            Sense::click_and_drag(),
        );
        let proj = Projection::new(frame, &self.map);
        let paint = ui.painter_at(proj.map);
        ui.painter_at(frame)
            .rect_filled(frame, 2., theme::paint(neutral::SURFACE_2));
        if let Some(atlas) = atlas {
            proj.basemap(ui, atlas, dark);
        }
        let pointer = response
            .interact_pointer_pos()
            .filter(|p| proj.map.contains(*p));
        if response.hovered()
            && let Some(at) = pointer
        {
            let delta = ui.ctx().input(|i| i.smooth_scroll_delta.y);
            if delta.abs() > 0.1 {
                let geo = proj.geo(at);
                self.map.span =
                    (self.map.span * (-f64::from(delta) * 0.004).exp()).clamp(0.08, 360.);
                let after = Projection::new(frame, &self.map).geo(at);
                self.map.center = [
                    nearest_lon(self.map.center[0] + geo[0] - after[0], 0.),
                    (self.map.center[1] + geo[1] - after[1]).clamp(-89., 89.),
                ];
                ui.ctx().request_repaint();
            }
        }
        if self.map.box_start.is_some()
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            self.map.box_start = None;
        }
        if response.drag_started() && self.map.tool == Tool::Box {
            self.map.box_start = ui
                .ctx()
                .input(|i| i.pointer.press_origin())
                .map(|p| proj.geo(p));
        }
        if response.dragged() && self.map.tool == Tool::Pan {
            let delta = response.drag_delta();
            self.map.center[0] = nearest_lon(
                self.map.center[0] - f64::from(delta.x / proj.map.width()) * self.map.span,
                0.,
            );
            self.map.center[1] = (self.map.center[1]
                + f64::from(delta.y / proj.map.height()) * (proj.north - proj.south))
                .clamp(-89., 89.);
        }
        let accent = theme::paint(neutral::ACCENT);
        struct Bin<'a> {
            sum: egui::Vec2,
            count: u16,
            picked: u16,
            first: &'a StationSubscription,
        }
        let mut nearest: Option<(f32, Pos2, u16, &StationSubscription)> = None;
        let spacing = if self.map.span > 70. {
            30.
        } else if self.map.span > 12. {
            23.
        } else {
            20.
        };
        let mut groups: BTreeMap<(i32, i32), Bin<'_>> = BTreeMap::new();
        for site in coverage_inventory() {
            if self.provider.is_some_and(|p| p != site.id.provider) {
                continue;
            }
            let at = proj.at([site.lon, site.lat]);
            if !proj.map.contains(at) {
                continue;
            }
            let offset = at - proj.map.min;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "bounded logical-pixel grid indices"
            )]
            let bin = (
                (offset.x / spacing).floor() as i32,
                (offset.y / spacing).floor() as i32,
            );
            let group = groups.entry(bin).or_insert(Bin {
                sum: egui::Vec2::ZERO,
                count: 0,
                picked: 0,
                first: &site.id,
            });
            group.sum += at.to_vec2();
            group.count += 1;
            group.picked += u16::from(self.draft.stations.contains(&site.id));
        }
        let sparse = groups.len() <= 12;
        let mut labels: Vec<Rect> = Vec::new();
        for ((col, row), group) in groups {
            let center = (group.sum / f32::from(group.count)).to_pos2();
            #[expect(
                clippy::cast_precision_loss,
                reason = "cell coordinates are bounded by screen dimensions"
            )]
            let at = if group.count > 1 {
                proj.map.shrink(9.).clamp(
                    proj.map.min + vec2((col as f32 + 0.5) * spacing, (row as f32 + 0.5) * spacing),
                )
            } else {
                center
            };
            let ink = if group.picked > 0 {
                accent
            } else {
                theme::paint(neutral::TEXT_SECONDARY)
            };
            let paper = theme::paint(neutral::CANVAS);
            if group.count > 1 {
                let radius = if group.count >= 100 { 9.5 } else { 7.7 };
                let all = group.picked == group.count;
                paint.circle(
                    at,
                    radius,
                    if all { ink } else { paper },
                    Stroke::new(if group.picked > 0 { 1.8_f32 } else { 1_f32 }, ink),
                );
                paint.text(
                    at,
                    egui::Align2::CENTER_CENTER,
                    group.count,
                    egui::FontId::monospace(9.),
                    if all { paper } else { ink },
                );
            } else {
                let points = vec![
                    at + vec2(0., -4.),
                    at + vec2(3.7, 3.1),
                    at + vec2(-3.7, 3.1),
                ];
                paint.add(egui::Shape::convex_polygon(
                    points,
                    if group.picked > 0 { ink } else { paper },
                    Stroke::new(1_f32, ink),
                ));
                if group.picked > 0 {
                    paint.circle_filled(at, 1_f32, paper);
                }
            }
            if group.count == 1 && self.map.span < 4. && (sparse || group.picked > 0) {
                let text = paint.layout_no_wrap(
                    format!("{}.{}", group.first.network, group.first.station),
                    egui::FontId::monospace(10.),
                    ink,
                );
                let anchor = if at.x + text.size().x + 10. > proj.map.right() {
                    at - vec2(text.size().x + 7., 6.)
                } else {
                    at + vec2(7., -6.)
                };
                let rect = Rect::from_min_size(anchor, text.size()).expand(2.);
                if proj.map.contains_rect(rect)
                    && !labels.iter().any(|other| other.intersects(rect))
                {
                    paint.rect_filled(rect, 2., paper);
                    paint.galley(anchor, text, ink);
                    labels.push(rect);
                }
            }
            if let Some(mouse) = pointer {
                let distance = mouse.distance_sq(at);
                if distance < 100. && nearest.as_ref().is_none_or(|hit| distance < hit.0) {
                    nearest = Some((distance, center, group.count, group.first));
                }
            }
        }
        if self.map.tool == Tool::Box
            && let (Some(a), Some(at)) = (self.map.box_start, response.interact_pointer_pos())
        {
            let b = proj.geo(proj.map.clamp(at));
            let ring = [a, [b[0], a[1]], b, [a[0], b[1]]];
            let rect = Rect::from_two_pos(proj.at(a), proj.at(b));
            paint.rect_filled(rect, 0., accent.gamma_multiply(0.16));
            paint.rect_stroke(
                rect,
                0.,
                Stroke::new(1.5_f32, accent),
                egui::StrokeKind::Inside,
            );
            if response.drag_stopped() {
                self.finish_area(&ring);
            }
        }
        if response.clicked()
            && let Some(p) = pointer
        {
            response.request_focus();
            match self.map.tool {
                Tool::Pan => {
                    if let Some((_, at, count, id)) = nearest {
                        if count > 1 {
                            let geo = proj.geo(at);
                            self.map.center = [nearest_lon(geo[0], 0.), geo[1]];
                            self.map.span = (self.map.span / 2.5).max(0.08);
                        } else {
                            self.edit_stations(vec![id.clone()], !self.draft.stations.contains(id));
                        }
                    }
                }
                Tool::Polygon => {
                    let mut geo = proj.geo(p);
                    if let Some(last) = self.map.points.last() {
                        geo[0] = nearest_lon(geo[0], last[0]);
                    }
                    self.map.points.push(geo);
                }
                Tool::Box => {}
            }
        }
        if self.map.tool == Tool::Polygon {
            if !self.map.points.is_empty() {
                if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Backspace)) {
                    self.map.points.pop();
                }
                if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                    self.map.clear_shape();
                }
                if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter)) {
                    finish = true;
                }
            }
            let pts: Vec<_> = self.map.points.iter().map(|p| proj.at(*p)).collect();
            if !pts.is_empty() {
                fill_ring(&paint, &pts, accent.gamma_multiply(0.15));
                for pair in pts.windows(2) {
                    paint.line_segment([pair[0], pair[1]], Stroke::new(1.5_f32, accent));
                }
                if let Some(at) = pointer {
                    paint.line_segment([pts[pts.len() - 1], at], Stroke::new(1_f32, accent));
                }
                if pts.len() > 2 {
                    paint.line_segment([pts[pts.len() - 1], pts[0]], Stroke::new(1_f32, accent));
                }
                for p in pts {
                    paint.circle_filled(p, 2.4, accent);
                }
            }
            if finish && self.map.points.len() >= 3 {
                self.finish_area(&self.map.points.clone());
            }
        }
        if self.map.tool == Tool::Pan
            && let Some((_, _, count, id)) = nearest
        {
            response.clone().on_hover_text(if count > 1 {
                format!("{count} station sources · click to zoom")
            } else {
                format!("{}.{} · {}", id.network, id.station, id.provider.label())
            });
        }
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Other,
                true,
                "Station selection map. The Custom tab lists the same station sources.",
            )
        });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_polygon_includes_edges_and_crosses_the_date_line_locally() {
        let r = [[179., 0.], [181., 0.], [181., 2.], [179., 2.]];
        assert!(in_polygon([-179.5, 1.], &r));
        assert!(in_polygon([179., 1.], &r));
        assert!(!in_polygon([0., 1.], &r));
    }
}
