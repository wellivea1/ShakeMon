//! Offline cartography. Terrain texels, road paths, labels and scientific marks
//! share a geographic transform. Only visible texture tiles reach the GPU.
mod gpu;
mod raster;
mod surface;
use eew_viz::camera::DisplayTransform;
use egui::{Color32, FontId, Painter, Pos2, Rect, Stroke, TextureHandle, pos2, vec2};
use raster::{SPECS, Sheet};
use serde::Deserialize;
use std::{collections::VecDeque, sync::mpsc};

const TILE: usize = 512;
const MAX_RESIDENT: usize = 48;
type Bounds = [f64; 4];
const WORLD: Bounds = [-180., -90., 180., 90.];
const WEST: Bounds = [-125., 31., -112., 43.];
const BAY: Bounds = [-119.3, 33.1, -117.3, 34.55];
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
    Water(surface::Surfaces),
    Error(String),
}
enum Texture {
    Egui(TextureHandle),
    Native(wgpu::BindGroup),
}
struct Resident {
    key: (usize, usize, usize, usize, bool, bool),
    texture: Texture,
}

pub(super) struct Atlas {
    pending: mpsc::Receiver<Loaded>,
    request: mpsc::Sender<usize>,
    requested: Vec<bool>,
    surfaces: Option<surface::Surfaces>,
    gpu: Option<gpu::Gpu>,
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

/// Once one source pixel spans many display pixels its shade yields to the
/// paper base. Water, roads, stations and observations retain their geometry.
fn relief_weight(physical_pixels_per_source_sample: f32) -> f32 {
    let t = ((physical_pixels_per_source_sample - 3.) / 11.).clamp(0., 1.);
    1. - t * t * (3. - 2. * t)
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

pub(super) fn credits(ui: &mut egui::Ui) {
    ui.hyperlink_to(
        "Natural Earth land and lakes",
        "https://www.naturalearthdata.com/about/terms-of-use/",
    );
    ui.hyperlink_to(
        "Mapzen terrain and provider credits",
        "https://github.com/tilezen/joerd/blob/master/docs/attribution.md",
    );
    ui.label("USGS 3DEP and GNIS · U.S. Census TIGER/Line");
    ui.hyperlink_to(
        "Ogasawara shoreline · Japan MLIT · CC BY 4.0",
        "https://nlftp.mlit.go.jp/ksj/gml/datalist/KsjTmplt-N03-2026.html",
    );
    ui.label(
        "Regional water derived from ESA WorldCover 2021 and modified Copernicus Sentinel data.",
    );
    ui.hyperlink_to(
        "ESA WorldCover 2021 v200 · CC BY 4.0",
        "https://doi.org/10.5281/zenodo.7254221",
    );
}

impl Atlas {
    pub(super) fn start(ctx: &egui::Context) -> Self {
        let (out, pending) = mpsc::channel();
        let (request, regions) = mpsc::channel();
        let ctx = ctx.clone();
        let run = move |event| {
            let ok = out.send(event).is_ok();
            ctx.request_repaint();
            ok
        };
        let load = run.clone();
        std::thread::spawn(move || {
            for id in [0, 1] {
                if !load(Sheet::decode(id).map_or_else(Loaded::Error, Loaded::Terrain)) {
                    return;
                }
            }
            for id in regions {
                if !load(Sheet::decode(id).map_or_else(Loaded::Error, Loaded::Terrain)) {
                    return;
                }
            }
        });
        std::thread::spawn(move || {
            if run(vectors().map_or_else(Loaded::Error, Loaded::Lines)) {
                run(surface::Surfaces::load().map_or_else(Loaded::Error, Loaded::Water));
            }
        });
        let mut requested = vec![false; SPECS.len()];
        requested[..2].fill(true);
        Self {
            pending,
            request,
            requested,
            sheets: Vec::new(),
            vectors: None,
            surfaces: None,
            gpu: None,
            textures: VecDeque::new(),
            error: None,
        }
    }

    pub(super) fn enable_gpu(&mut self, state: &eframe::egui_wgpu::RenderState) {
        self.gpu = Some(gpu::Gpu::new(state));
    }

    pub(super) fn poll(&mut self) {
        while let Ok(layer) = self.pending.try_recv() {
            match layer {
                Loaded::Terrain(s) => {
                    self.sheets.push(s);
                    self.sheets.sort_by_key(|s| s.id);
                }
                Loaded::Lines(v) => self.vectors = Some(v),
                Loaded::Water(w) => self.surfaces = Some(w),
                Loaded::Error(e) => self.error = Some(e),
            }
        }
    }
    pub(super) fn settled(&self) -> bool {
        (self.sheets.len() == self.requested.iter().filter(|r| **r).count()
            && self.vectors.is_some()
            && self.surfaces.is_some())
            || self.error.is_some()
    }
    pub(super) fn ready(&self) -> bool {
        !self.sheets.is_empty()
    }
    pub(super) fn base(&mut self, p: &Painter, tx: DisplayTransform, dark: bool) {
        self.base_extent(
            p,
            geographic_rect(tx, p.clip_rect()),
            tx.kilometres_per_logical_pixel(),
            |b| rect(tx, b),
            dark,
        );
    }
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Bundled sheet dimensions, source tile indices, and clamped display opacity are bounded."
    )]
    pub(super) fn base_extent(
        &mut self,
        p: &Painter,
        geo: Bounds,
        km_per_point: f64,
        project_bounds: impl Fn(Bounds) -> Rect + Copy,
        dark: bool,
    ) {
        self.poll();
        let view = p.clip_rect();
        let dpi = p.pixels_per_point();
        let detailed = km_per_point / f64::from(dpi) <= 4.;
        if detailed {
            for (id, spec) in SPECS.iter().enumerate().skip(2) {
                if !self.requested[id]
                    && intersects(geo, spec.bounds)
                    && self.request.send(id).is_ok()
                {
                    self.requested[id] = true;
                }
            }
        }
        let vector = detailed && self.surfaces.is_some();
        let indexed = raster::colours(dark, true, vector);
        let shade = raster::colours(dark, false, true);
        let water = raster::colours(dark, true, false)[0];
        p.rect_filled(view, 0., water);
        if vector {
            let earth = project_bounds(WORLD).intersect(view);
            if earth.is_positive() {
                p.rect_filled(earth, 0., shade[0]);
            }
        }
        let world_loaded = self.sheets.iter().any(|s| s.id == 1);
        for sheet in &self.sheets {
            if (sheet.id == 0 && world_loaded) || (sheet.id >= 2 && !vector) {
                continue;
            }
            let spec = &SPECS[sheet.id];
            if !intersects(geo, spec.bounds) {
                continue;
            }
            let bounds = project_bounds(spec.bounds);
            let visible = view.intersect(bounds);
            if !visible.is_positive() {
                continue;
            }
            // The Terrarium sheets have full coverage. Omit hidden global
            // terrain only inside their feathered geographic boundary.
            if sheet.id < 2
                && vector
                && self.sheets.iter().any(|s| {
                    if !(2..=6).contains(&s.id) {
                        return false;
                    }
                    let region = &SPECS[s.id];
                    let r = project_bounds(region.bounds);
                    r.shrink2(vec2(
                        r.width() / region.size[0] as f32 * 25.,
                        r.height() / region.size[1] as f32 * 25.,
                    ))
                    .contains_rect(view)
                })
            {
                continue;
            }
            let native = (bounds.width() / spec.size[0] as f32)
                .max(bounds.height() / spec.size[1] as f32)
                * dpi;
            let weight = if vector { relief_weight(native) } else { 1. };
            if weight <= 0. {
                continue;
            }
            let level = sheet.level(bounds, dpi);
            let l = sheet.levels[level];
            let scale = vec2(
                bounds.width() / l.width as f32,
                bounds.height() / l.height as f32,
            );
            let tile_at = |v: f32, origin: f32, step: f32, count: usize| {
                (((v - origin) / (step * TILE as f32)).floor().max(0.) as usize)
                    .min(count.div_ceil(TILE) - 1)
            };
            let left = tile_at(visible.left(), bounds.left(), scale.x, l.width);
            let right = tile_at(visible.right(), bounds.left(), scale.x, l.width);
            let top = tile_at(visible.top(), bounds.top(), scale.y, l.height);
            let bottom = tile_at(visible.bottom(), bounds.top(), scale.y, l.height);
            let mut gpu_tiles = Vec::new();
            for y in top..=bottom {
                for x in left..=right {
                    let key = (sheet.id, level, x, y, dark, vector && sheet.id < 2);
                    let cached = self
                        .textures
                        .iter()
                        .position(|t| t.key == key)
                        .and_then(|i| self.textures.remove(i));
                    let tile = cached.unwrap_or_else(|| {
                        let image =
                            sheet.tile(level, x, y, if sheet.id < 2 { &indexed } else { &shade });
                        let texture = match &self.gpu {
                            Some(gpu) => Texture::Native(gpu.upload(&image)),
                            None => Texture::Egui(p.ctx().load_texture(
                                format!("terrain/{key:?}"),
                                image,
                                egui::TextureOptions::LINEAR,
                            )),
                        };
                        Resident { key, texture }
                    });
                    let w = (l.width - x * TILE).min(TILE);
                    let h = (l.height - y * TILE).min(TILE);
                    let point = |i: usize, j: usize| {
                        bounds.min + vec2(i as f32 * scale.x, j as f32 * scale.y)
                    };
                    let r = Rect::from_min_max(
                        point(x * TILE, y * TILE),
                        point(x * TILE + w, y * TILE + h),
                    );
                    let uv = raster::uv(w, h);
                    match &tile.texture {
                        Texture::Native(group) => gpu_tiles.push((r, uv, group.clone())),
                        Texture::Egui(texture) => {
                            p.image(
                                texture.id(),
                                r,
                                uv,
                                Color32::from_white_alpha((weight * 255.).round() as u8),
                            );
                        }
                    }
                    self.textures.push_back(tile);
                    if self.textures.len() > MAX_RESIDENT {
                        self.textures.pop_front();
                    }
                }
            }
            if let Some(gpu) = &self.gpu {
                gpu.draw(p, gpu_tiles, weight, vector);
            }
        }
        if vector && let Some(surfaces) = &self.surfaces {
            surfaces.paint(p, geo, project_bounds, dark, water);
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terrain_yields_only_after_native_detail_is_exhausted() {
        assert_eq!(relief_weight(2.), 1.);
        assert!(relief_weight(5.) > relief_weight(10.));
        assert_eq!(relief_weight(15.), 0.);
    }
    #[test]
    fn overview_distinguishes_land_and_ocean() {
        let map = Sheet::decode(0).expect("bundled overview");
        let image = map.tile(0, 0, 0, &raster::colours(false, true, false));
        let ocean = raster::colours(false, true, false)[0];
        // Samples at 130 W, 34 N (Pacific) and 105 W, 40 N (Colorado).
        assert_eq!(image[(142 + raster::GUTTER, 159 + raster::GUTTER)], ocean);
        assert_ne!(image[(213 + raster::GUTTER, 142 + raster::GUTTER)], ocean);
    }
}
