//! Archived JMA station intensities. Coordinates are the original station positions.
use eew_products::jma_bulletin::{Bulletin, Class, Station};
use eew_viz::{camera::DisplayTransform, raster::Point};
use egui::{Color32, Pos2, RichText, Stroke, Ui};

/// Verify the final bulletin against the session manifest and source-object lineage.
pub(super) fn matches_session(
    product: &eew_protocol::ProductEnvelope,
    envelopes: &[eew_protocol::ProductEnvelope],
) -> bool {
    use eew_protocol::{LineageKind, ProductKind};
    use sha2::{Digest, Sha256};
    let Some(session) = envelopes.iter().find(|e| {
        e.product_kind == ProductKind::HistoricalSession
            && e.product_id.as_str() == "session.open"
            && e.lifecycle.is_current()
    }) else {
        return false;
    };
    let digest = |value: &serde_json::Value| {
        serde_json::to_vec(value)
            .ok()
            .map(|bytes| format!("{:x}", Sha256::digest(bytes)))
    };
    let Some(body_hash) = digest(&product.payload) else {
        return false;
    };
    let Some(session_hash) = digest(&session.payload) else {
        return false;
    };
    let lineage_matches = |kind, id: &str, hash: Option<&str>| {
        product.lineage.iter().any(|parent| {
            parent.kind == kind
                && parent.id.as_str() == id
                && parent
                    .sha256
                    .is_some_and(|h| Some(h.to_hex().as_str()) == hash)
        })
    };
    session.payload["jma_bulletin"]["payload_sha256"].as_str() == Some(body_hash.as_str())
        && lineage_matches(LineageKind::Product, "session.open", Some(&session_hash))
        && lineage_matches(
            LineageKind::ProviderObject,
            "jma.bulletin",
            product.payload["bulletin_sha256"].as_str(),
        )
        && lineage_matches(
            LineageKind::ProviderObject,
            "jma.station-epochs",
            product.payload["station_epochs_sha256"].as_str(),
        )
}

#[derive(Clone, Debug)]
pub(crate) struct Observations {
    pub data: Bulletin,
    pub bounds: (f64, f64, f64, f64),
    counts: std::collections::BTreeMap<Class, usize>,
}

impl Observations {
    pub fn new(mut data: Bulletin) -> Self {
        // At national scale, preserve the strongest marker at coincident pixels.
        data.stations.sort_by_key(|s| s.class);
        let mut bounds = (90.0_f64, -90.0_f64, 180.0_f64, -180.0_f64);
        let mut counts = std::collections::BTreeMap::new();
        for s in &data.stations {
            bounds.0 = bounds.0.min(s.latitude_deg);
            bounds.1 = bounds.1.max(s.latitude_deg);
            bounds.2 = bounds.2.min(s.longitude_deg);
            bounds.3 = bounds.3.max(s.longitude_deg);
            *counts.entry(s.class).or_default() += 1;
        }
        Self {
            data,
            bounds,
            counts,
        }
    }

    pub fn paint(&self, painter: &egui::Painter, proj: DisplayTransform, selected: Option<&str>) {
        let mut pinned = None;
        let mut mesh = egui::Mesh::default();
        for s in &self.data.stations {
            let pos = proj.project(s.latitude_deg, s.longitude_deg);
            let center = Pos2::new(pos.x, pos.y);
            if !painter.clip_rect().expand(6.0).contains(center) {
                continue;
            }
            let size = match s.class {
                Class::One | Class::Two => 2.2,
                Class::Three | Class::Four => 2.9,
                Class::FiveLower => 3.8,
                _ => 5.1,
            };
            let color = colour(s.class);
            let r = egui::Rect::from_center_size(center, egui::vec2(size * 2., size * 2.));
            mesh.add_colored_rect(r.expand(0.7), Color32::from_rgb(43, 59, 56));
            mesh.add_colored_rect(r, color);
            if selected == Some(&s.code) {
                pinned = Some(center);
            }
        }
        painter.add(egui::Shape::mesh(mesh));
        if let Some(center) = pinned {
            for x in [-1., 1.] {
                for y in [-1., 1.] {
                    let c = center + egui::vec2(9. * x, 9. * y);
                    painter.add(egui::Shape::line(
                        vec![c - egui::vec2(3. * x, 0.), c, c - egui::vec2(0., 3. * y)],
                        Stroke::new(1.6_f32, Color32::from_rgb(39, 83, 82)),
                    ));
                }
            }
        }
    }

    pub fn station_at(&self, proj: DisplayTransform, point: Point) -> Option<&Station> {
        self.data
            .stations
            .iter()
            .rev()
            .filter_map(|s| {
                let p = proj.project(s.latitude_deg, s.longitude_deg);
                let d = (p.x - point.x).hypot(p.y - point.y);
                (d <= 8.0).then_some((d, s))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, s)| s)
    }

    pub fn legend(&self, ui: &mut Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.strong("JMA seismic intensity");
            ui.label(RichText::new("Final station reports").small());
            for &class in self.counts.keys() {
                ui.horizontal(|ui| {
                    let (r, _) =
                        ui.allocate_exact_size(egui::vec2(8.0, 12.0), egui::Sense::hover());
                    ui.painter().rect_filled(
                        egui::Rect::from_center_size(r.center(), egui::vec2(7., 7.)),
                        0.,
                        colour(class),
                    );
                    ui.label(RichText::new(class.label()).small());
                });
            }
        });
    }

    pub fn inspector(&self, ui: &mut Ui, selected: &mut String) {
        crate::theme::section(ui, "JMA station observations");
        crate::theme::field(ui, "Catalogue event", &self.data.catalog_event_id);
        crate::theme::field(
            ui,
            "Reporting stations",
            &self.data.stations.len().to_string(),
        );
        let code_label = ui.label("Inspect a station");
        ui.add(
            egui::TextEdit::singleline(selected)
                .char_limit(7)
                .hint_text("Click a point or enter its station code"),
        )
        .labelled_by(code_label.id);
        if let Some(s) = self.data.stations.iter().find(|s| s.code == *selected) {
            station_name_font(ui.ctx());
            ui.label(&s.name);
            crate::theme::field(ui, "Reported intensity", s.class.label());
            crate::theme::field(
                ui,
                "Latitude / longitude",
                &format!("{:.3}°, {:.3}°", s.latitude_deg, s.longitude_deg),
            );
        } else if selected.len() == 7 {
            ui.label("No station in this bulletin has that code.");
        }
        egui::Grid::new("jma-report-counts")
            .num_columns(2)
            .show(ui, |ui| {
                ui.strong("JMA class");
                ui.strong("Stations");
                ui.end_row();
                for (class, count) in self.counts.iter().rev() {
                    ui.colored_label(colour(*class), class.label());
                    ui.monospace(count.to_string());
                    ui.end_row();
                }
            });
        ui.label(RichText::new("Japan Meteorological Agency · Post-event bulletin").small());
    }
}

// Load a local Japanese fallback only on first inspection of a station name.
fn station_name_font(ctx: &egui::Context) {
    use egui::epaint::text::{FontInsert, FontPriority, InsertFontFamily};
    let key = egui::Id::new("jma-local-name-font");
    if ctx.data_mut(|d| d.get_temp::<bool>(key).unwrap_or(false)) {
        return;
    }
    ctx.data_mut(|d| d.insert_temp(key, true));
    let mut candidates = Vec::new();
    if let Some(windows) = std::env::var_os("WINDIR") {
        let fonts = std::path::Path::new(&windows).join("Fonts");
        candidates.extend(["YuGothR.ttc", "msgothic.ttc"].map(|p| fonts.join(p)));
    }
    candidates.extend(
        [
            "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        ]
        .map(std::path::PathBuf::from),
    );
    if let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) {
        ctx.add_font(FontInsert {
            name: "jma-station-name".into(),
            data: egui::FontData::from_owned(bytes),
            families: vec![InsertFontFamily {
                family: egui::FontFamily::Proportional,
                priority: FontPriority::Lowest,
            }],
        });
    }
}

fn colour(class: Class) -> Color32 {
    let (r, g, b) = match class {
        Class::One => (136, 170, 194),
        Class::Two => (66, 174, 205),
        Class::Three => (239, 203, 84),
        Class::Four => (247, 142, 67),
        Class::FiveLower => (252, 95, 99),
        Class::FiveUpper => (249, 76, 158),
        Class::SixLower => (210, 117, 250),
        Class::SixUpper => (167, 134, 255),
        Class::Seven => (254, 237, 250),
    };
    Color32::from_rgb(r, g, b)
}
