//! Display-only water and land-cover meshes. Cells share geographic edges.
use super::{Bounds, geographic_rect, rect};
use eew_viz::camera::DisplayTransform;
use egui::{Color32, Mesh, Painter, Pos2, Stroke, pos2};
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::io::Read;

const STEP: f64 = 3.;
const COLS: usize = 120;
const ROWS: usize = 60;

#[derive(Deserialize)]
struct Record(usize, u8, Vec<[u16; 2]>, Vec<u32>, Vec<u32>);

struct Layer {
    role: u8,
    vertices: Vec<[u16; 2]>,
    indices: Vec<u32>,
    /// Only geographic boundaries are stroked. Artificial cell edges stay invisible.
    shores: Vec<Vec<usize>>,
}

pub(super) struct Surfaces(Vec<Vec<Layer>>);

fn on_same_edge(a: [u16; 2], b: [u16; 2]) -> bool {
    (0..2).any(|axis| a[axis] == b[axis] && matches!(a[axis], 0 | u16::MAX))
}

fn boundaries(verts: &[[u16; 2]], ends: &[u32]) -> Vec<Vec<usize>> {
    let mut lines = Vec::new();
    let mut first = 0;
    for &end in ends {
        let end = end as usize;
        let mut line = Vec::new();
        for i in first..end {
            let j = if i + 1 == end { first } else { i + 1 };
            if on_same_edge(verts[i], verts[j]) {
                if line.len() > 1 {
                    lines.push(std::mem::take(&mut line));
                }
            } else {
                if line.is_empty() {
                    line.push(i);
                }
                line.push(j);
            }
        }
        if line.len() > 1 {
            lines.push(line);
        }
        first = end;
    }
    lines
}

impl Surfaces {
    pub(super) fn load() -> Result<Self, String> {
        let compressed =
            include_bytes!("../../../../assets/map-context/operator/surface-mesh.json.gz");
        let mut bytes = Vec::new();
        GzDecoder::new(&compressed[..])
            .take(24 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        let records: Vec<Record> = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let mut cells: Vec<Vec<Layer>> = (0..COLS * ROWS).map(|_| Vec::new()).collect();
        for Record(id, role, vertices, indices, ends) in records {
            let cell = cells.get_mut(id).ok_or("Invalid surface extent")?;
            if role > 2
                || indices.iter().any(|&i| i as usize >= vertices.len())
                || !indices.len().is_multiple_of(3)
                || ends.last().copied().unwrap_or_default() as usize != vertices.len()
                || ends.windows(2).any(|w| w[0] >= w[1])
                || (vertices.is_empty() && role != 0)
            {
                return Err("Invalid cartographic mesh".into());
            }
            let shores = if role == 0 {
                boundaries(&vertices, &ends)
            } else {
                Vec::new()
            };
            cell.push(Layer {
                role,
                vertices,
                indices,
                shores,
            });
        }
        Ok(Self(cells))
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "Clamped atlas coordinates index 120 by 60 cells; local u16 fractions project to screen points."
    )]
    pub(super) fn paint(&self, p: &Painter, tx: DisplayTransform, dark: bool, water: Color32) {
        let view = p.clip_rect();
        let [w, s, e, n] = geographic_rect(tx, view);
        if w > 180. || e < -180. || s > 90. || n < -90. {
            return;
        }
        let column_index =
            |lon: f64| ((lon + 180.) / STEP).floor().clamp(0., (COLS - 1) as f64) as usize;
        let row_index =
            |lat: f64| ((lat + 90.) / STEP).floor().clamp(0., (ROWS - 1) as f64) as usize;
        let park = if dark {
            Color32::from_rgba_unmultiplied(26, 75, 49, 85)
        } else {
            Color32::from_rgba_unmultiplied(109, 150, 86, 65)
        };
        let airport = if dark {
            Color32::from_rgba_unmultiplied(108, 97, 82, 52)
        } else {
            Color32::from_rgba_unmultiplied(143, 136, 123, 52)
        };
        for y in row_index(s)..=row_index(n) {
            for x in column_index(w)..=column_index(e) {
                let layers = &self.0[y * COLS + x];
                if layers.is_empty() {
                    continue;
                }
                let west = x as f64 * STEP - 180.;
                let south = y as f64 * STEP - 90.;
                let bounds: Bounds = [west, south, west + STEP, south + STEP];
                let r = rect(tx, bounds);
                for layer in layers {
                    let colour = match layer.role {
                        0 => water,
                        1 => park,
                        _ => airport,
                    };
                    if layer.vertices.is_empty() {
                        p.rect_filled(r, 0., colour);
                        continue;
                    }
                    let point = |[x, y]: [u16; 2]| -> Pos2 {
                        pos2(
                            r.left() + r.width() * (f32::from(x) / 65535.),
                            r.bottom() - r.height() * (f32::from(y) / 65535.),
                        )
                    };
                    let mut mesh = Mesh::default();
                    mesh.indices.clone_from(&layer.indices);
                    mesh.reserve_vertices(layer.vertices.len());
                    for &v in &layer.vertices {
                        mesh.colored_vertex(point(v), colour);
                    }
                    p.add(mesh);
                    // A subpixel fringe antialiases the visible shoreline at every DPI.
                    let edge = Stroke::new(0.75 / p.pixels_per_point(), water);
                    for shore in &layer.shores {
                        p.add(egui::Shape::line(
                            shore.iter().map(|&i| point(layer.vertices[i])).collect(),
                            edge,
                        ));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clipped_polygon_edges_do_not_draw_tile_lines() {
        let v = [[0, 10], [0, 90], [50, 55]];
        assert_eq!(boundaries(&v, &[3]), vec![vec![1, 2, 0]]);
        assert!(!on_same_edge([20, 10], [20, 80]));
    }
}
