//! Shared vector identity for native chrome and the platform icon.
use egui::{Color32, IconData, Painter, Pos2, Rect, Stroke, Vec2, pos2};
use std::sync::LazyLock;

const MARK: &str = include_str!("../../../assets/brand/mark.svg");
static TRACES: LazyLock<Vec<Vec<Pos2>>> = LazyLock::new(|| {
    MARK.split("points=\"")
        .skip(1)
        .map(|line| {
            line.split('"')
                .next()
                .unwrap_or_default()
                .split_whitespace()
                .filter_map(|pair| {
                    let (x, y) = pair.split_once(',')?;
                    Some(pos2(x.parse().ok()?, y.parse().ok()?))
                })
                .collect()
        })
        .collect()
});

pub(super) fn paint(painter: &Painter, rect: Rect, ink: Color32) {
    let scale = rect.width().min(rect.height()) / 64.0;
    for trace in TRACES.iter() {
        painter.add(egui::Shape::line(
            trace
                .iter()
                .map(|p| rect.min + p.to_vec2() * scale)
                .collect(),
            Stroke::new((4.0 * scale).max(1.1), ink),
        ));
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "Antialiasing coverage is a bounded fraction of each 8-bit icon channel."
)]
pub(super) fn icon() -> IconData {
    const SIZE: u16 = 64;
    let mut rgba = Vec::with_capacity(usize::from(SIZE).pow(2) * 4);
    // Center the traces on their ink bounds, as assets/brand/app-icon.svg does.
    let ink = Rect::from_points(&TRACES.concat()).center();
    for y in 0..SIZE {
        for x in 0..SIZE {
            let at = pos2(f32::from(x) + 0.5, f32::from(y) + 0.5);
            let p = (at - pos2(32., 32.)) / 0.85 + ink.to_vec2();
            let distance = TRACES
                .iter()
                .flat_map(|line| line.windows(2))
                .map(|s| {
                    let d = s[1] - s[0];
                    let t = ((p - s[0].to_vec2()).dot(d) / d.length_sq()).clamp(0., 1.);
                    (p - s[0].to_vec2() - d * t).length()
                })
                .fold(f32::INFINITY, f32::min);
            let coverage = (2.55 - distance).clamp(0., 1.);
            let corner = ((at - pos2(32., 32.)).abs() - Vec2::splat(24.))
                .max(Vec2::ZERO)
                .length();
            let alpha = (8.5 - corner).clamp(0., 1.);
            let channel = |from: f32, to: f32| (from + (to - from) * coverage).round() as u8;
            rgba.extend_from_slice(&[
                channel(24., 218.),
                channel(54., 233.),
                channel(56., 216.),
                (255. * alpha).round() as u8,
            ]);
        }
    }
    IconData {
        rgba,
        width: u32::from(SIZE),
        height: u32::from(SIZE),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_window_icon_centers_the_traces_in_the_tile() {
        let icon = super::icon();
        let lit = |row: usize| {
            icon.rgba[row * 64 * 4..(row + 1) * 64 * 4]
                .chunks(4)
                .any(|pixel| pixel[1] > 150)
        };
        let top = (0..64).find(|&row| lit(row)).unwrap_or(0);
        let bottom = (0..64).rev().find(|&row| lit(row)).unwrap_or(0);
        assert!(top.abs_diff(63 - bottom) <= 1, "{top} {bottom}");
    }
}
