//! Bounded, georeferenced relief sheets and GPU tiles with shared sample borders.
use super::{Bounds, TILE};
use egui::{Color32, ColorImage, Rect, pos2};
use std::io::Cursor;

pub(super) const GUTTER: usize = 4;
pub(super) struct Spec {
    pub bounds: Bounds,
    pub size: [usize; 2],
    pub bytes: &'static [u8],
}
macro_rules! sheet {
    ($file:literal,$bounds:expr,$w:expr,$h:expr) => {
        Spec {
            bounds: $bounds,
            size: [$w, $h],
            bytes: include_bytes!(concat!(
                "../../../../assets/map-context/operator/",
                $file,
                ".png"
            )),
        }
    };
}
pub(super) const SPECS: &[Spec] = &[
    sheet!("overview", super::WORLD, 1024, 512),
    sheet!("world", super::WORLD, 8192, 4096),
    sheet!("western", super::WEST, 2080, 1920),
    sheet!("japan", [122., 23., 150., 47.], 3920, 3360),
    sheet!("france", [-5.8, 41., 9.9, 51.5], 3925, 2625),
    sheet!("southeast-france", [4.4, 42.9, 7.7, 46.6], 1980, 2220),
    sheet!("ogasawara", [141.95, 26.5, 142.45, 27.35], 650, 1105),
    sheet!(
        "southern-california",
        [-121.25, 31.5, -115., 36.5],
        4000,
        3200
    ),
    sheet!("south-bay", super::BAY, 4000, 2900),
];

#[derive(Clone, Copy)]
pub(super) struct Level {
    pub width: usize,
    pub height: usize,
    x: usize,
    y: usize,
}
pub(super) struct Sheet {
    pub id: usize,
    pub levels: Vec<Level>,
    stride: usize,
    data: Vec<u8>,
}

impl Sheet {
    pub fn decode(id: usize) -> Result<Self, String> {
        let spec = &SPECS[id];
        let [width, height] = spec.size;
        let stride = if id == 0 {
            width
        } else {
            width + width.div_ceil(2)
        };
        let mut reader = png::Decoder::new(Cursor::new(spec.bytes))
            .read_info()
            .map_err(|e| e.to_string())?;
        let info = reader.info();
        if info.color_type != png::ColorType::Grayscale
            || info.bit_depth != png::BitDepth::Eight
            || info.width as usize != stride
            || info.height as usize != height
        {
            return Err("Unexpected bundled relief dimensions or encoding".into());
        }
        let mut data = vec![0; stride * height];
        reader.next_frame(&mut data).map_err(|e| e.to_string())?;
        let mut levels = vec![Level {
            width,
            height,
            x: 0,
            y: 0,
        }];
        let (mut w, mut h, mut row) = (width, height, 0);
        while id != 0 && w.max(h) > 256 {
            w = w.div_ceil(2);
            h = h.div_ceil(2);
            if row + h > height {
                return Err("Invalid relief mip layout".into());
            }
            levels.push(Level {
                width: w,
                height: h,
                x: width,
                y: row,
            });
            row += h;
        }
        Ok(Self {
            id,
            levels,
            stride,
            data,
        })
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "Bundled geographic sheets are at most 8192 source pixels wide."
    )]
    pub fn level(&self, rect: Rect, dpi: f32) -> usize {
        self.levels
            .iter()
            .position(|l| {
                (rect.width() / l.width as f32).max(rect.height() / l.height as f32) * dpi >= 0.75
            })
            .unwrap_or(self.levels.len() - 1)
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "The edge weights cover at most 24 native texels."
    )]
    pub fn tile(&self, level: usize, x: usize, y: usize, palette: &[Color32; 256]) -> ColorImage {
        let l = self.levels[level];
        let left = x * TILE;
        let top = y * TILE;
        let w = (l.width - left).min(TILE);
        let h = (l.height - top).min(TILE);
        let padded_w = w + 2 * GUTTER;
        let padded_h = h + 2 * GUTTER;
        let mut pixels = Vec::with_capacity(padded_w * padded_h);
        let feather = (24usize >> level).max(1);
        for j in 0..padded_h {
            let yy = (top + j).saturating_sub(GUTTER).min(l.height - 1);
            let row = (l.y + yy) * self.stride + l.x;
            let hedge = yy.min(l.height - 1 - yy);
            for i in 0..padded_w {
                let xx = (left + i).saturating_sub(GUTTER).min(l.width - 1);
                let c = palette[usize::from(self.data[row + xx])];
                let edge = hedge.min(xx.min(l.width - 1 - xx));
                pixels.push(if self.id >= 2 && edge < feather {
                    c.gamma_multiply(edge as f32 / feather as f32)
                } else {
                    c
                });
            }
        }
        ColorImage::new([padded_w, padded_h], pixels)
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "Tile extents are bounded to 512 source samples."
)]
pub(super) fn uv(w: usize, h: usize) -> Rect {
    let gx = GUTTER as f32 / (w + 2 * GUTTER) as f32;
    let gy = GUTTER as f32 / (h + 2 * GUTTER) as f32;
    Rect::from_min_max(pos2(gx, gy), pos2(1. - gx, 1. - gy))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "The colour lookup has exactly 256 entries."
)]
pub(super) fn colours(dark: bool, indexed: bool, vector: bool) -> [Color32; 256] {
    let land = if dark {
        [51u8, 68, 69]
    } else {
        [235u8, 234, 222]
    };
    let water = if dark {
        Color32::from_rgb(25, 43, 49)
    } else {
        Color32::from_rgb(100, 150, 162)
    };
    std::array::from_fn(|v| {
        if indexed && v == 0 && !vector {
            return water;
        }
        if !indexed && v == 255 {
            return Color32::TRANSPARENT;
        }
        let shade = (if indexed { v.saturating_sub(1) % 80 } else { v }) as u8;
        let [r, g, b] = land.map(|channel| {
            channel.saturating_sub(if dark { shade / 2 } else { shade - shade / 6 })
        });
        Color32::from_rgb(r, g, b)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_sampling_across_interior_and_partial_tiles_has_the_same_neighbours() {
        let width = 2 * TILE + 3;
        let height = 5;
        let sheet = Sheet {
            id: 1,
            levels: vec![Level {
                width,
                height,
                x: 0,
                y: 0,
            }],
            stride: width,
            data: (0..width * height)
                .map(|i| u8::try_from(i % 73 + 1).unwrap())
                .collect(),
        };
        for dark in [false, true] {
            let palette = colours(dark, true, true);
            for tile_x in [0, 1] {
                let left = sheet.tile(0, tile_x, 0, &palette);
                let right = sheet.tile(0, tile_x + 1, 0, &palette);
                for i in 0..2 * GUTTER {
                    assert_eq!(left[(TILE + i, 2 + GUTTER)], right[(i, 2 + GUTTER)]);
                }
            }
        }
        let ratio = uv(3, height);
        assert!((ratio.width() * 11. - 3.).abs() < 1e-5);
    }

    #[test]
    fn mip_choice_uses_physical_pixels_and_base_geometry() {
        let base = Level {
            width: 1024,
            height: 600,
            x: 0,
            y: 0,
        };
        let sheet = Sheet {
            id: 1,
            levels: vec![
                base,
                Level {
                    width: 512,
                    height: 300,
                    x: 1024,
                    y: 0,
                },
                Level {
                    width: 256,
                    height: 150,
                    x: 1024,
                    y: 300,
                },
            ],
            stride: 1536,
            data: Vec::new(),
        };
        let r = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(250., 150.));
        assert_eq!(sheet.level(r, 1.), 2);
        assert_eq!(sheet.level(r, 2.), 1);
        assert_eq!(sheet.level(r, 4.), 0);
    }
}
