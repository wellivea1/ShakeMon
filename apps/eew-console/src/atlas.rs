//! Offline geographic detail for the western US region of the bundled replay.
//! Every position uses the same camera as the admitted scientific products.
use crate::projection::Projected;
use crate::theme::paint;
use eew_viz::{camera::DisplayTransform, tokens::neutral};
use egui::{Color32, FontId, Painter, Pos2, Rect, Stroke, TextureHandle};
use std::io::Cursor;

const WEST: f64 = -125.0;
const SOUTH: f64 = 31.0;
const EAST: f64 = -112.0;
const NORTH: f64 = 43.0;
const SIZE: [usize; 2] = [780, 720];
const SHADE: &[u8] = include_bytes!("../../../assets/map-context/western-us/relief.png");
const DETAIL: &[u8] = include_bytes!("../../../assets/map-context/western-us/detail.json");
type Road = ([f64; 4], Vec<[f64; 2]>);
type Place = (String, [f64; 2]);

pub(super) struct Atlas {
    relief: TextureHandle,
    roads: Vec<Road>,
    places: Vec<Place>,
}

fn pos(proj: DisplayTransform, lon: f64, lat: f64) -> Pos2 {
    let point = proj.project(lat, lon);
    egui::pos2(point.x, point.y)
}

fn extent(proj: DisplayTransform, bounds: [f64; 4]) -> Rect {
    let [west, south, east, north] = bounds;
    Rect::from_two_pos(pos(proj, west, north), pos(proj, east, south))
}

pub(super) fn visible(proj: DisplayTransform, view: Rect) -> bool {
    extent(proj, [WEST, SOUTH, EAST, NORTH]).intersects(view)
        && proj.kilometres_per_logical_pixel() < 4.0
}

impl Atlas {
    pub(super) fn load(ctx: &egui::Context) -> Result<Self, String> {
        let mut reader = png::Decoder::new(Cursor::new(SHADE))
            .read_info()
            .map_err(|e| e.to_string())?;
        let mut pixels = vec![0; SIZE[0] * SIZE[1]];
        let info = reader.next_frame(&mut pixels).map_err(|e| e.to_string())?;
        if info.width != 780
            || info.height != 720
            || info.color_type != png::ColorType::Grayscale
            || info.bit_depth != png::BitDepth::Eight
        {
            return Err("unexpected relief raster format".to_owned());
        }
        let pixels = pixels
            .into_iter()
            .map(|level| {
                // The source's flat water value is neutral. Preserve the vector
                // land/water classification underneath the light and shade.
                if level >= 206 {
                    Color32::from_rgba_unmultiplied(181, 210, 225, level - 206)
                } else {
                    Color32::from_black_alpha(206 - level)
                }
            })
            .collect();
        let (roads, places): (Vec<Road>, Vec<Place>) =
            serde_json::from_slice(DETAIL).map_err(|e| e.to_string())?;
        let relief = ctx.load_texture(
            "Natural Earth shaded relief",
            egui::ColorImage::new(SIZE, pixels),
            egui::TextureOptions::LINEAR,
        );
        Ok(Self {
            relief,
            roads,
            places,
        })
    }

    pub(super) fn relief(&self, painter: &Painter, proj: DisplayTransform) {
        painter.image(
            self.relief.id(),
            extent(proj, [WEST, SOUTH, EAST, NORTH]),
            Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
    }

    pub(super) fn roads(&self, painter: &Painter, proj: DisplayTransform) {
        let clip = extent(proj, [WEST, SOUTH, EAST, NORTH]).intersect(painter.clip_rect());
        let painter = painter.with_clip_rect(clip);
        for (bbox, road) in &self.roads {
            if extent(proj, *bbox).intersects(clip) {
                let points = road
                    .iter()
                    .map(|[lon, lat]| pos(proj, *lon, *lat))
                    .collect();
                painter.add(egui::Shape::line(
                    points,
                    Stroke::new(
                        0.85_f32,
                        Color32::from_rgba_unmultiplied(164, 181, 190, 120),
                    ),
                ));
            }
        }
    }
}

/// Try actual text bounds in four positions around its geographic anchor.
fn label(
    painter: &Painter,
    point: Pos2,
    text: &str,
    station: bool,
    reserved: &mut Vec<Rect>,
) -> bool {
    if !painter.clip_rect().contains(point) || text.is_empty() {
        return false;
    }
    let colour = if station {
        paint(neutral::TEXT_PRIMARY)
    } else {
        Color32::from_rgb(192, 207, 216)
    };
    let font = if station {
        FontId::monospace(11.5)
    } else {
        FontId::proportional(13.0)
    };
    let galley = painter.layout_no_wrap(text.to_owned(), font, colour);
    let size = galley.size() + egui::vec2(8.0, 3.0);
    let offset = if station { 18.0 } else { 5.0 };
    for delta in [
        egui::vec2(offset, -size.y / 2.0),
        egui::vec2(-offset - size.x, -size.y / 2.0),
        egui::vec2(-size.x / 2.0, -offset - size.y),
        egui::vec2(-size.x / 2.0, offset),
    ] {
        let rect = Rect::from_min_size(point + delta, size);
        if painter.clip_rect().contains_rect(rect) && !reserved.iter().any(|r| r.intersects(rect)) {
            if station {
                painter.rect_filled(rect, 3.0, Color32::from_rgba_unmultiplied(8, 17, 26, 226));
            } else {
                painter.circle_filled(point, 2.0, colour);
                let halo = rect.min + egui::vec2(4.0, 1.5);
                for offset in [
                    egui::vec2(1.0, 0.0),
                    egui::vec2(-1.0, 0.0),
                    egui::vec2(0.0, 1.0),
                    egui::vec2(0.0, -1.0),
                ] {
                    painter.galley_with_override_text_color(
                        halo + offset,
                        galley.clone(),
                        Color32::BLACK,
                    );
                }
            }
            painter.galley(rect.min + egui::vec2(4.0, 1.5), galley, colour);
            reserved.push(rect.expand(2.0));
            return true;
        }
    }
    false
}

pub(super) fn labels(
    painter: &Painter,
    proj: DisplayTransform,
    projected: &Projected,
    stations: bool,
    regional: Option<&Atlas>,
    base_labels: &[eew_viz::context::ContextLabel],
    mut reserved: Vec<Rect>,
) {
    if stations {
        let observations = projected
            .stations()
            .iter()
            .map(|s| (s.station_id.as_str(), s.location))
            .chain(projected.station_motion().iter().filter_map(|s| {
                s.payload
                    .location
                    .map(|loc| (s.payload.station_id.as_str(), loc))
            }));
        let mut placed = std::collections::BTreeSet::new();
        for (name, loc) in observations {
            if placed.len() >= 24 {
                break;
            }
            if !placed.contains(name)
                && label(
                    painter,
                    pos(proj, loc.longitude_deg(), loc.latitude_deg()),
                    name,
                    true,
                    &mut reserved,
                )
            {
                placed.insert(name);
            }
        }
    }
    if let Some(atlas) = regional {
        let mut drawn = 0;
        for (name, [lon, lat]) in &atlas.places {
            if base_labels.iter().any(|label| label.text == *name) {
                continue;
            }
            if label(painter, pos(proj, *lon, *lat), name, false, &mut reserved) {
                drawn += 1;
                if drawn == 16 {
                    break;
                }
            }
        }
    }
}
