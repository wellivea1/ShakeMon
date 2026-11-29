//! Offline cartography. Terrain texels, road paths, labels and scientific marks
//! share a geographic transform. Only visible texture tiles reach the GPU.
use eew_viz::camera::DisplayTransform;
use egui::{Color32, FontId, Painter, Pos2, Rect, Stroke, TextureHandle, pos2, vec2};
use serde::Deserialize;
use std::{collections::VecDeque, io::Cursor, sync::mpsc};

const TILE: usize = 512;
const MAX_RESIDENT: usize = 48;
const UV: Rect = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
type Bounds = [f64; 4];
const WORLD: Bounds = [-180., -90., 180., 90.];
const WEST: Bounds = [-125., 31., -112., 43.];
const JAPAN: Bounds = [122., 23., 150., 47.];
const BAY: Bounds = [-119.3, 33.1, -117.3, 34.55];
const BASE: &str = env!("CARGO_PKG_NAME");
struct Sheet {
    id: u8,
    bounds: Bounds,
    width: usize,
    height: usize,
    indices: Vec<u8>,
}
struct Road {
    bounds: Bounds,
    points: Vec<[f64; 2]>,
    grade: u8,
}
struct Place {
    name: String,
    point: [f64; 2],
    rank: u8,
    bay: bool,
    water: bool,
}
struct Vectors {
    roads: Vec<Road>,
    places: Vec<Place>,
}
enum Loaded {
    Terrain(Sheet),
    Lines(Vectors),
    Error(String),
}
struct Resident {
    key: (u8, usize, usize, bool),
    texture: TextureHandle,
}

pub(super) struct Atlas {
    pending: mpsc::Receiver<Loaded>,
    sheets: Vec<Sheet>,
    vectors: Option<Vectors>,
    textures: VecDeque<Resident>,
    pub(super) error: Option<String>,
}

fn project(tx: DisplayTransform, lon: f64, lat: f64) -> Pos2 {
    let pt = tx.project(lat, lon);
    pos2(pt.x, pt.y)
}
fn rect(tx: DisplayTransform, b: Bounds) -> Rect {
    Rect::from_two_pos(project(tx, b[0], b[3]), project(tx, b[2], b[1]))
}
fn geographic_rect(tx: DisplayTransform, screen: Rect) -> Bounds {
    let (n, w) = tx.unproject(eew_viz::raster::Point::new(screen.left(), screen.top()));
    let (s, e) = tx.unproject(eew_viz::raster::Point::new(screen.right(), screen.bottom()));
    [w, s, e, n]
}
fn intersects(a: Bounds, b: Bounds) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

fn decode(id: u8, bounds: Bounds, bytes: &[u8]) -> Result<Sheet, String> {
    let mut reader = png::Decoder::new(Cursor::new(bytes))
        .read_info()
        .map_err(|e| e.to_string())?;
    let info = reader.info();
    if info.color_type != png::ColorType::Grayscale
        || info.bit_depth != png::BitDepth::Eight
        || info.width > 8192
        || info.height > 4096
    {
        return Err("Unsupported terrain texture".into());
    }
    let width = info.width as usize;
    let height = info.height as usize;
    let mut indices = vec![0; width * height];
    reader.next_frame(&mut indices).map_err(|e| e.to_string())?;
    Ok(Sheet {
        id,
        bounds,
        width,
        height,
        indices,
    })
}

#[derive(Deserialize)]
struct Local {
    roads: Vec<Street>,
    labels: Vec<Label>,
}
#[derive(Deserialize)]
struct Street {
    kind: String,
    points: Vec<[f64; 2]>,
}
#[derive(Deserialize)]
struct Label {
    name: String,
    lon: f64,
    lat: f64,
    rank: u8,
    #[serde(rename = "type")]
    kind: String,
}

fn vectors() -> Result<Vectors, String> {
    let local: Local = serde_json::from_slice(include_bytes!(
        "../../../assets/map-context/operator/south-bay.json"
    ))
    .map_err(|e| e.to_string())?;
    type Highway = (Bounds, Vec<[f64; 2]>);
    type City = (String, [f64; 2]);
    let (highways, _): (Vec<Highway>, Vec<City>) = serde_json::from_slice(include_bytes!(
        "../../../assets/map-context/western-us/detail.json"
    ))
    .map_err(|e| e.to_string())?;
    let mut roads: Vec<_> = highways
        .into_iter()
        .map(|(bounds, points)| Road {
            bounds,
            points,
            grade: 3,
        })
        .collect();
    for street in local.roads {
        let mut b = [180_f64, 90_f64, -180_f64, -90_f64];
        for &[x, y] in &street.points {
            b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
        }
        let grade = match street.kind.as_str() {
            "freeway" => 2,
            "arterial" => 1,
            _ => 0,
        };
        roads.push(Road {
            bounds: b,
            points: street.points,
            grade,
        });
    }
    roads.sort_by_key(|r| r.grade);
    let mut places: Vec<_> = local
        .labels
        .into_iter()
        .map(|l| Place {
            name: l.name,
            point: [l.lon, l.lat],
            rank: l.rank,
            bay: true,
            water: l.kind == "water",
        })
        .collect();
    let world: Vec<(u8, String, f64, f64)> = serde_json::from_slice(include_bytes!(
        "../../../assets/map-context/operator/places.json"
    ))
    .map_err(|e| e.to_string())?;
    places.extend(world.into_iter().map(|(rank, name, x, y)| Place {
        name,
        point: [x, y],
        rank,
        bay: false,
        water: false,
    }));
    Ok(Vectors { roads, places })
}

impl Atlas {
    pub(super) fn start(ctx: &egui::Context) -> Self {
        let (out, pending) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let send = |event| {
                if out.send(event).is_err() {
                    return false;
                }
                ctx.request_repaint();
                true
            };
            let sheets: &[(u8, Bounds, &[u8])] = &[
                (
                    0,
                    WORLD,
                    include_bytes!("../../../assets/map-context/operator/overview.png"),
                ),
                (
                    4,
                    BAY,
                    include_bytes!("../../../assets/map-context/operator/south-bay.png"),
                ),
                (
                    2,
                    WEST,
                    include_bytes!("../../../assets/map-context/operator/western.png"),
                ),
                (
                    3,
                    JAPAN,
                    include_bytes!("../../../assets/map-context/operator/japan.png"),
                ),
                (
                    1,
                    WORLD,
                    include_bytes!("../../../assets/map-context/operator/world.png"),
                ),
            ];
            for &(id, bounds, bytes) in sheets {
                if !send(decode(id, bounds, bytes).map_or_else(Loaded::Error, Loaded::Terrain)) {
                    return;
                }
                if id == 0 && !send(vectors().map_or_else(Loaded::Error, Loaded::Lines)) {
                    return;
                }
            }
        });
        Self {
            pending,
            sheets: Vec::new(),
            vectors: None,
            textures: VecDeque::new(),
            error: None,
        }
    }
    pub(super) fn poll(&mut self) {
        while let Ok(layer) = self.pending.try_recv() {
            match layer {
                Loaded::Terrain(sheet) => {
                    self.sheets.push(sheet);
                    self.sheets.sort_by_key(|s| s.id);
                }
                Loaded::Lines(v) => self.vectors = Some(v),
                Loaded::Error(e) => self.error = Some(e),
            }
        }
    }
    pub(super) fn settled(&self) -> bool {
        self.sheets.len() == 5 && self.vectors.is_some() || self.error.is_some()
    }
    pub(super) fn ready(&self) -> bool {
        !self.sheets.is_empty()
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Bundled raster dimensions and clamped opacity are converted to display pixels and 8-bit color."
    )]
    pub(super) fn base(&mut self, p: &Painter, tx: DisplayTransform, dark: bool) {
        self.poll();
        let view = p.clip_rect();
        let geo = geographic_rect(tx, view);
        let km = tx.kilometres_per_logical_pixel();
        let palette = palette(dark);
        p.rect_filled(view, 0., palette[0]);
        for sheet in &self.sheets {
            if !intersects(geo, sheet.bounds)
                || (sheet.id == 1 && km > 10.)
                || (sheet.id == 4 && km >= 0.42)
            {
                continue;
            }
            let bounds = rect(tx, sheet.bounds);
            if bounds.width() < 1. || bounds.height() < 1. {
                continue;
            }
            let scale = vec2(
                bounds.width() / sheet.width as f32,
                bounds.height() / sheet.height as f32,
            );
            let visible = view.intersect(bounds);
            if !visible.is_positive() {
                continue;
            }
            let to_tile = |v: f32, origin: f32, scale: f32, limit: usize| -> usize {
                (((v - origin) / scale / TILE as f32).floor().max(0.) as usize).min(limit - 1)
            };
            let nx = sheet.width.div_ceil(TILE);
            let ny = sheet.height.div_ceil(TILE);
            let left = to_tile(visible.left(), bounds.left(), scale.x, nx).min(nx - 1);
            let right = to_tile(visible.right(), bounds.left(), scale.x, nx).min(nx - 1);
            let top = to_tile(visible.top(), bounds.top(), scale.y, ny).min(ny - 1);
            let bottom = to_tile(visible.bottom(), bounds.top(), scale.y, ny).min(ny - 1);
            for y in top..=bottom {
                for x in left..=right {
                    let key = (sheet.id, x, y, dark);
                    let index = self.textures.iter().position(|r| r.key == key);
                    let tile = if let Some(resident) = index.and_then(|i| self.textures.remove(i)) {
                        resident
                    } else {
                        let image = sheet.tile(x, y, &palette);
                        Resident {
                            key,
                            texture: p.ctx().load_texture(
                                format!("{BASE}/terrain/{key:?}"),
                                image,
                                egui::TextureOptions::LINEAR,
                            ),
                        }
                    };
                    let w = (sheet.width - x * TILE).min(TILE);
                    let h = (sheet.height - y * TILE).min(TILE);
                    let a =
                        bounds.min + vec2((x * TILE) as f32 * scale.x, (y * TILE) as f32 * scale.y);
                    let b = bounds.min
                        + vec2(
                            (x * TILE + w) as f32 * scale.x,
                            (y * TILE + h) as f32 * scale.y,
                        );
                    let mix = if sheet.id == 4 {
                        ((0.42 - km) / 0.20).clamp(0., 1.)
                    } else {
                        1.
                    };
                    p.image(
                        tile.texture.id(),
                        Rect::from_min_max(a, b),
                        UV,
                        Color32::from_white_alpha((mix * 255.).round() as u8),
                    );
                    self.textures.push_back(tile);
                    if self.textures.len() > MAX_RESIDENT {
                        self.textures.pop_front();
                    }
                }
            }
        }
    }

    pub(super) fn roads(&self, p: &Painter, tx: DisplayTransform, dark: bool) {
        let Some(v) = &self.vectors else { return };
        let geo = geographic_rect(tx, p.clip_rect());
        let km = tx.kilometres_per_logical_pixel();
        if km > 3.0 || !intersects(geo, WEST) {
            return;
        }
        let colours = if dark {
            [[59, 77, 78], [74, 92, 91], [115, 120, 103]]
        } else {
            [[202, 204, 193], [175, 179, 162], [156, 148, 121]]
        };
        for r in &v.roads {
            if !intersects(geo, r.bounds)
                || r.grade == 0 && km > 0.105
                || r.grade == 1 && km > 0.35
                || r.grade == 2 && km > 0.9
            {
                continue;
            }
            if r.grade == 3
                && km < 0.30
                && r.bounds[0] >= BAY[0]
                && r.bounds[2] <= BAY[2]
                && r.bounds[1] >= BAY[1]
                && r.bounds[3] <= BAY[3]
            {
                continue;
            }
            let points = r
                .points
                .iter()
                .map(|ll| project(tx, ll[0], ll[1]))
                .collect();
            let g = usize::from(r.grade.min(2));
            let [a, b, c] = colours[g];
            p.add(egui::Shape::line(
                points,
                Stroke::new([0.52_f32, 0.85_f32, 1.3_f32][g], Color32::from_rgb(a, b, c)),
            ));
        }
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "A clamped positive screen-area estimate bounds the number of labels."
    )]
    pub(super) fn labels(
        &self,
        p: &Painter,
        tx: DisplayTransform,
        dark: bool,
        reserved: &mut Vec<Rect>,
    ) {
        let Some(v) = &self.vectors else { return };
        let km = tx.kilometres_per_logical_pixel();
        let clip = p.clip_rect().shrink(3.);
        let geo = geographic_rect(tx, clip);
        let mut names = std::collections::BTreeSet::new();
        let max = (clip.area() / 9600.).clamp(10., 95.) as usize;
        for l in &v.places {
            let [lon, lat] = l.point;
            if lon < geo[0]
                || lon > geo[2]
                || lat < geo[1]
                || lat > geo[3]
                || l.bay && (km > 0.72 || km > 0.3 && l.rank > 1)
                || !l.bay && km > 7. && l.rank > 4
                || names.contains(l.name.as_str())
            {
                continue;
            }
            let at = project(tx, lon, lat);
            let ink = if dark {
                Color32::from_rgb(211, 222, 215)
            } else if l.water {
                Color32::from_rgb(242, 244, 230)
            } else {
                Color32::from_rgb(50, 69, 63)
            };
            let font = FontId::proportional(if l.rank <= 2 { 13. } else { 11. });
            let text = p.layout_no_wrap(l.name.clone(), font, ink);
            let size = text.size();
            let halo = if dark {
                Color32::from_black_alpha(135)
            } else if l.water {
                Color32::from_rgb(84, 128, 138)
            } else {
                Color32::from_rgba_unmultiplied(238, 237, 225, 220)
            };
            let bounds = Rect::from_center_size(at, size);
            if !clip.contains_rect(bounds) || reserved.iter().any(|r| r.intersects(bounds)) {
                continue;
            }
            for d in [vec2(-1., 0.), vec2(1., 0.), vec2(0., -1.), vec2(0., 1.)] {
                p.galley_with_override_text_color(bounds.min + d, text.clone(), halo);
            }
            p.galley(bounds.min, text, ink);
            reserved.push(bounds.expand2(vec2(5., 2.)));
            names.insert(l.name.as_str());
            if names.len() == max {
                break;
            }
        }
    }
}

impl Sheet {
    #[expect(
        clippy::cast_precision_loss,
        reason = "A tile edge distance of at most 32 texels becomes a display alpha."
    )]
    fn tile(&self, x: usize, y: usize, palette: &[Color32; 256]) -> egui::ColorImage {
        let left = x * TILE;
        let top = y * TILE;
        let w = (self.width - left).min(TILE);
        let h = (self.height - top).min(TILE);
        let mut pixels = Vec::with_capacity(w * h);
        for yy in top..top + h {
            for xx in left..left + w {
                let color = palette[usize::from(self.indices[yy * self.width + xx])];
                let edge = xx
                    .min(self.width - 1 - xx)
                    .min(yy.min(self.height - 1 - yy));
                pixels.push(if self.id >= 2 && edge < 32 {
                    color.gamma_multiply(edge as f32 / 32.)
                } else {
                    color
                });
            }
        }
        egui::ColorImage::new([w, h], pixels)
    }
}
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "The 256-entry palette maps bounded terrain shades to 8-bit color components."
)]
fn palette(dark: bool) -> [Color32; 256] {
    let roles = if dark {
        [[25, 43, 49], [51, 68, 69], [43, 66, 57], [62, 72, 70]]
    } else {
        [
            [100, 150, 162],
            [235, 234, 222],
            [203, 215, 190],
            [220, 220, 208],
        ]
    };
    std::array::from_fn(|v| {
        let (role, shade) = if v == 0 {
            (0, 0)
        } else {
            (1 + ((v - 1) / 80).min(2), ((v - 1) % 80) as u8)
        };
        let scale = if dark { 0.56 } else { 0.88 };
        let amount = (f32::from(shade) * scale) as u8;
        let [r, g, b]: [u8; 3] = roles[role];
        Color32::from_rgb(
            r.saturating_sub(amount),
            g.saturating_sub(amount),
            b.saturating_sub(amount),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn texture_tile_edges_preserve_interior_cartography_in_both_palettes() {
        let sheet = Sheet {
            id: 4,
            bounds: BAY,
            width: 1024,
            height: 128,
            indices: vec![20; 1024 * 128],
        };
        for dark in [false, true] {
            let colors = palette(dark);
            let left = sheet.tile(0, 0, &colors);
            let right = sheet.tile(1, 0, &colors);
            assert_eq!(left[(511, 64)], colors[20]);
            assert_eq!(right[(0, 64)], colors[20]);
            assert_eq!(left[(0, 64)].a(), 0);
        }
    }
    #[test]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "Known locations inside the bundled world raster are mapped to texel indices."
    )]
    fn land_and_ocean_use_real_geography_before_any_products_arrive() {
        let world = decode(
            0,
            WORLD,
            include_bytes!("../../../assets/map-context/operator/overview.png"),
        )
        .unwrap();
        let value = |lon: f64, lat: f64| {
            let x = ((lon + 180.) / 360. * world.width as f64) as usize;
            let y = ((90. - lat) / 180. * world.height as f64) as usize;
            world.indices[y * world.width + x]
        };
        assert_eq!(value(-130., 34.), 0);
        assert!(value(-105., 40.) > 0);
    }
}
