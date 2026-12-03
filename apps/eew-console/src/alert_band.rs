//! The full-width alert band (alert visual system sketch v3.1, 2026-12-02).
//!
//! One band carries an active or sample alert: a state tile, the time range,
//! expected strength when a producer supplied it, a conditional protective
//! action, the revision and Details. Symbols stand in for words where a
//! symbol reads faster. The band only presents `Facts`; it never derives a
//! time, an intensity or a revision of its own.

use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Ui, pos2, vec2,
};

use crate::alert_card::{Facts, Timing};

/// Below this width the band drops its words and keeps time, strength and action.
const FULL_WIDTH: f32 = 1260.;
const FULL_HEIGHT: f32 = 76.;
const COMPACT_HEIGHT: f32 = 92.;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tone {
    /// Strong shaking possible within the window.
    Amber,
    /// Too close for warning: shaking may already be under way.
    Rose,
}

impl Tone {
    const fn colours(self) -> (Color32, Color32) {
        match self {
            Self::Amber => (
                Color32::from_rgb(0xF2, 0xB4, 0x5A),
                Color32::from_rgb(0x1A, 0x14, 0x08),
            ),
            Self::Rose => (
                Color32::from_rgb(0xEC, 0x7F, 0x90),
                Color32::from_rgb(0x1E, 0x0A, 0x0F),
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Band {
    pub(crate) tone: Tone,
    pub(crate) title: &'static str,
    pub(crate) status: &'static str,
    /// The large figure, or none when Arrival time unavailable exists.
    pub(crate) time: Option<String>,
    pub(crate) time_caption: &'static str,
    pub(crate) intensity: Option<(u8, u8)>,
    pub(crate) shaking: Option<String>,
    pub(crate) action_lead: &'static str,
    pub(crate) action: &'static str,
    pub(crate) revision: Option<String>,
    pub(crate) fuse: Option<(f32, f32)>,
}

const ROMAN: [&str; 12] = [
    "I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "XI", "XII",
];

fn roman(level: u8) -> Option<&'static str> {
    ROMAN.get(usize::from(level).checked_sub(1)?).copied()
}

/// The intensity range as written on the band, for example `V–VI`.
pub(crate) fn intensity_text((low, high): (u8, u8)) -> Option<String> {
    let (low, high) = (low.min(high), low.max(high));
    Some(if low == high {
        roman(low)?.to_owned()
    } else {
        format!("{}–{}", roman(low)?, roman(high)?)
    })
}

/// The band for these facts, or none when they describe no active alert.
pub(crate) fn band(facts: &Facts, sample: bool) -> Option<Band> {
    if !facts.action {
        return None;
    }
    let tone = if facts.timing == Some(Timing::NoWarning) {
        Tone::Rose
    } else {
        Tone::Amber
    };
    Some(Band {
        tone,
        title: if sample {
            "Sample alert"
        } else {
            "Shaking alert"
        },
        status: if sample {
            "Sample · not a real earthquake"
        } else {
            "Experimental · not official"
        },
        time: facts.timing.map(Timing::short),
        time_caption: facts
            .timing
            .map_or("Arrival time unavailable", Timing::caption),
        intensity: facts
            .intensity
            .filter(|range| intensity_text(*range).is_some()),
        shaking: facts.shaking_short.clone(),
        action_lead: "If you feel shaking",
        action: "Drop · Cover · Hold On",
        revision: facts.revision.map(|revision| format!("Rev {revision}")),
        fuse: facts.timing.and_then(Timing::fuse),
    })
}

/// Height the band occupies at this window width.
pub(crate) fn height(width: f32) -> f32 {
    if width >= FULL_WIDTH {
        FULL_HEIGHT
    } else {
        COMPACT_HEIGHT
    }
}

/// Draws the band across `width` and returns whether its button was pressed.
pub(crate) fn paint(ui: &mut Ui, band: &Band, width: f32, button: Option<&str>) -> bool {
    let full = width >= FULL_WIDTH;
    let (rect, response) = ui.allocate_exact_size(
        vec2(width, height(width)),
        Sense::focusable_noninteractive(),
    );
    response.widget_info(|| {
        let mut words = vec![band.title, band.status];
        if let Some(time) = &band.time {
            words.push(time);
        }
        words.push(band.time_caption);
        let range = band.intensity.and_then(intensity_text);
        if let Some(range) = &range {
            words.push("Intensity");
            words.push(range);
        }
        if let Some(strength) = &band.shaking {
            words.push(strength);
        }
        words.extend([band.action_lead, band.action]);
        if let Some(revision) = &band.revision {
            words.push(revision);
        }
        egui::WidgetInfo::labeled(egui::WidgetType::Label, true, words.join(". "))
    });
    let (fill, ink) = band.tone.colours();
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0, fill);
    p.rect_filled(
        Rect::from_min_size(rect.left_bottom() - vec2(0., 3.), vec2(rect.width(), 3.)),
        0,
        Color32::from_black_alpha(90),
    );
    let colours = Colours { fill, ink };
    // Controls first, so the content stops short of them.
    let row = if full {
        rect.center().y - 2.
    } else {
        rect.top() + 26.
    };
    let (pressed, limit) = controls(ui, &p, band, rect, row, colours, button);
    if full {
        paint_full(&p, band, rect, row, limit, colours);
    } else {
        paint_compact(&p, band, rect, row, limit, colours);
    }
    fuse(&p, band, rect, ink);
    pressed
}

#[derive(Clone, Copy)]
struct Colours {
    fill: Color32,
    ink: Color32,
}

/// The button and revision chip at the right edge; returns the left limit.
fn controls(
    ui: &mut Ui,
    p: &egui::Painter,
    band: &Band,
    rect: Rect,
    row: f32,
    Colours { fill, ink }: Colours,
    button: Option<&str>,
) -> (bool, f32) {
    let mut right = rect.right() - 12.;
    let mut pressed = false;
    if let Some(label) = button {
        let area = Rect::from_min_max(pos2(right - 66., row - 12.), pos2(right, row + 12.));
        let response = ui.put(
            area,
            egui::Button::new(egui::RichText::new(label).color(ink))
                .fill(fill)
                .stroke(Stroke::new(1_f32, ink)),
        );
        pressed = response.clicked();
        right = area.left() - 12.;
    }
    if let Some(revision) = &band.revision {
        let shown = p.text(
            pos2(right, row),
            Align2::RIGHT_CENTER,
            revision,
            FontId::monospace(12.),
            ink,
        );
        right = shown.left() - 12.;
    }
    (pressed, right)
}

fn state_tile(p: &egui::Painter, band: &Band, center: Pos2, size: f32, colours: Colours) {
    let mark = Rect::from_center_size(center, vec2(size, size));
    let stroke = Stroke::new(1.8_f32, colours.ink);
    if band.tone == Tone::Rose {
        seismogram(p, mark, stroke);
    } else {
        warning(p, mark, stroke);
    }
}

/// Time figure and caption from `x`; returns the right edge used.
fn time(p: &egui::Painter, band: &Band, x: f32, row: f32, full: bool, ink: Color32) -> f32 {
    let figure = band.time.as_deref().unwrap_or("–");
    let range = figure.starts_with('≈');
    let size = match (range, full) {
        (true, true) => 30.,
        (true, false) | (false, true) => 25.,
        (false, false) => 21.,
    };
    let shown = p.text(
        pos2(x, row - 7.),
        Align2::LEFT_CENTER,
        figure,
        FontId::monospace(size),
        ink,
    );
    let caption = p.text(
        pos2(x, row + if full { 16. } else { 14. }),
        Align2::LEFT_CENTER,
        band.time_caption,
        FontId::proportional(11.5),
        ink,
    );
    shown.right().max(caption.right())
}

/// Strength bars and range from `x`, within `limit`; returns the right edge.
fn strength(
    p: &egui::Painter,
    band: &Band,
    x: f32,
    row: f32,
    limit: f32,
    full: bool,
    ink: Color32,
) -> f32 {
    if let Some(range) = band.intensity
        && x + 160. <= limit
    {
        let (low, high) = (range.0.min(range.1), range.0.max(range.1));
        for level in 1..=12_u8 {
            let h = 5. + f32::from(level) * 2.3;
            let x = x + f32::from(level - 1) * 8.;
            let bar = Rect::from_min_size(pos2(x, row + 16. - h), vec2(6., h));
            let colour = if level <= low {
                ink
            } else if level <= high {
                ink.gamma_multiply(0.62)
            } else {
                ink.gamma_multiply(0.20)
            };
            p.rect_filled(bar, 1, colour);
        }
        let mut right = x + 96.;
        if let Some(text) = intensity_text(range) {
            right = p
                .text(
                    pos2(x + 104., row - 6.),
                    Align2::LEFT_CENTER,
                    text,
                    FontId::monospace(if full { 21. } else { 17. }),
                    ink,
                )
                .right();
        }
        let caption = if full {
            band.shaking.as_deref().unwrap_or("Intensity")
        } else {
            "Intensity"
        };
        right = right.max(
            p.text(
                pos2(x + 104., row + 14.),
                Align2::LEFT_CENTER,
                caption,
                FontId::proportional(11.),
                ink,
            )
            .right(),
        );
        right
    } else if let Some(shaking) = &band.shaking
        && x + 120. <= limit
    {
        p.text(
            pos2(x, row),
            Align2::LEFT_CENTER,
            shaking,
            FontId::proportional(if full { 15. } else { 12.5 }),
            ink,
        )
        .right()
    } else {
        x
    }
}

fn paint_full(p: &egui::Painter, band: &Band, rect: Rect, row: f32, limit: f32, colours: Colours) {
    let Colours { ink, .. } = colours;
    let thin = Stroke::new(2_f32, ink);
    let width = limit - rect.left();
    let column = |fraction: f32| rect.left() + width * fraction;
    let icon = |x: f32, size: f32| Rect::from_center_size(pos2(x, row), vec2(size, size));
    state_tile(p, band, pos2(rect.left() + 27., row), 32., colours);
    let title = rect.left() + 52.;
    p.text(
        pos2(title, row - 9.),
        Align2::LEFT_CENTER,
        band.title,
        FontId::proportional(18.),
        ink,
    );
    flask(
        p,
        Rect::from_min_size(pos2(title, row + 7.), vec2(12., 12.)),
        thin,
    );
    p.text(
        pos2(title + 16., row + 13.),
        Align2::LEFT_CENTER,
        band.status,
        FontId::proportional(11.5),
        ink,
    );
    let timing = column(0.24);
    stopwatch(p, icon(timing, 24.), thin);
    time(p, band, timing + 20., row, true, ink);
    let shaking = column(0.48);
    house(p, icon(shaking, 25.), thin);
    strength(p, band, shaking + 23., row, column(0.73), true, ink);
    let action = column(0.75);
    drop_cover_hold(p, icon(action, 31.), thin);
    p.text(
        pos2(action + 23., row - 9.),
        Align2::LEFT_CENTER,
        band.action_lead,
        FontId::proportional(12.),
        ink,
    );
    p.text(
        pos2(action + 23., row + 10.),
        Align2::LEFT_CENTER,
        band.action,
        FontId::proportional(16.),
        ink,
    );
}

/// Two rows: time, strength and controls; then the label and the action.
fn paint_compact(
    p: &egui::Painter,
    band: &Band,
    rect: Rect,
    row: f32,
    limit: f32,
    colours: Colours,
) {
    let Colours { ink, .. } = colours;
    state_tile(p, band, pos2(rect.left() + 26., row), 30., colours);
    let after_time = time(p, band, rect.left() + 54., row, false, ink);
    strength(p, band, after_time + 22., row, limit, false, ink);
    let second = rect.bottom() - 20.;
    flask(
        p,
        Rect::from_min_size(pos2(rect.left() + 16., second - 7.), vec2(14., 14.)),
        Stroke::new(1.6_f32, ink),
    );
    let status = p.text(
        pos2(rect.left() + 35., second),
        Align2::LEFT_CENTER,
        band.status,
        FontId::proportional(11.5),
        ink,
    );
    let x = status.right() + 22.;
    drop_cover_hold(
        p,
        Rect::from_center_size(pos2(x + 14., second), vec2(28., 28.)),
        Stroke::new(1.7_f32, ink),
    );
    p.text(
        pos2(x + 34., second),
        Align2::LEFT_CENTER,
        format!("{}: {}", band.action_lead, band.action),
        FontId::proportional(14.),
        ink,
    );
}

/// The expected window on a 0–30 s scale along the bottom edge.
fn fuse(p: &egui::Painter, band: &Band, rect: Rect, ink: Color32) {
    if let Some((start, end)) = band.fuse {
        let track = Rect::from_min_size(rect.left_bottom() - vec2(0., 5.), vec2(rect.width(), 5.));
        let left = track.left() + track.width() * start;
        let window = Rect::from_min_max(
            pos2(left, track.top()),
            pos2(
                (track.left() + track.width() * end).max(left + 12.),
                track.bottom(),
            ),
        );
        p.rect_filled(window, 0, ink);
    }
}

/// Maps a point on a 24-unit icon grid into `r`.
fn at(r: Rect, x: f32, y: f32) -> Pos2 {
    pos2(
        r.left() + x / 24. * r.width(),
        r.top() + y / 24. * r.height(),
    )
}

fn path(p: &egui::Painter, r: Rect, points: &[(f32, f32)], stroke: Stroke) {
    p.add(Shape::line(
        points.iter().map(|&(x, y)| at(r, x, y)).collect(),
        stroke,
    ));
}

fn warning(p: &egui::Painter, r: Rect, stroke: Stroke) {
    path(p, r, &[(12., 3.), (22., 21.), (2., 21.), (12., 3.)], stroke);
    path(p, r, &[(12., 9.), (12., 14.)], stroke);
    p.circle_filled(at(r, 12., 17.5), stroke.width * 0.7, stroke.color);
}

fn seismogram(p: &egui::Painter, r: Rect, stroke: Stroke) {
    path(
        p,
        r,
        &[
            (2., 12.),
            (6., 12.),
            (8., 6.),
            (11., 19.),
            (14., 8.),
            (16., 14.),
            (22., 12.),
        ],
        stroke,
    );
}

fn flask(p: &egui::Painter, r: Rect, stroke: Stroke) {
    path(p, r, &[(9., 3.), (15., 3.)], stroke);
    path(
        p,
        r,
        &[
            (10., 3.),
            (10., 9.),
            (5., 18.),
            (6., 21.),
            (18., 21.),
            (19., 18.),
            (14., 9.),
            (14., 3.),
        ],
        stroke,
    );
    path(p, r, &[(7.5, 15.), (16.5, 15.)], stroke);
}

fn stopwatch(p: &egui::Painter, r: Rect, stroke: Stroke) {
    p.circle_stroke(at(r, 12., 14.), r.width() * 8. / 24., stroke);
    path(p, r, &[(10., 2.), (14., 2.)], stroke);
    path(p, r, &[(12., 2.), (12., 5.)], stroke);
    path(p, r, &[(12., 10.), (12., 14.), (14.5, 15.5)], stroke);
}

fn house(p: &egui::Painter, r: Rect, stroke: Stroke) {
    path(
        p,
        r,
        &[
            (6., 12.),
            (12., 7.),
            (18., 12.),
            (18., 20.),
            (6., 20.),
            (6., 12.),
        ],
        stroke,
    );
    path(
        p,
        r,
        &[(10., 20.), (10., 16.), (14., 16.), (14., 20.)],
        stroke,
    );
    path(
        p,
        r,
        &[(2.5, 9.5), (3.5, 11.5), (2.5, 13.5), (3.5, 15.5)],
        stroke,
    );
    path(
        p,
        r,
        &[(21.5, 9.5), (20.5, 11.5), (21.5, 13.5), (20.5, 15.5)],
        stroke,
    );
}

fn drop_cover_hold(p: &egui::Painter, r: Rect, stroke: Stroke) {
    path(p, r, &[(2., 9.), (22., 9.)], stroke);
    path(p, r, &[(4., 9.), (4., 21.)], stroke);
    path(p, r, &[(20., 9.), (20., 21.)], stroke);
    p.circle_stroke(at(r, 9., 13.2), r.width() * 1.7 / 24., stroke);
    path(p, r, &[(10.6, 14.6), (15.5, 17.2), (18., 17.2)], stroke);
    path(p, r, &[(12.8, 15.8), (11.6, 21.)], stroke);
    path(p, r, &[(15.5, 17.2), (16.4, 21.)], stroke);
}

#[cfg(test)]
mod tests {
    use super::{Tone, band, height, intensity_text};
    use crate::alert_card::{Facts, Timing};

    #[test]
    fn a_sample_band_shows_every_part_and_says_it_is_a_sample() {
        let sample = band(&Facts::sample(), true).expect("sample band");
        assert_eq!(sample.tone, Tone::Amber);
        assert_eq!(sample.title, "Sample alert");
        assert_eq!(sample.status, "Sample · not a real earthquake");
        assert_eq!(sample.time.as_deref(), Some("≈9–14 s"));
        assert_eq!(sample.time_caption, "uncalibrated estimate");
        assert_eq!(
            sample.intensity.and_then(intensity_text).as_deref(),
            Some("V–VI")
        );
        assert_eq!(sample.shaking.as_deref(), Some("Moderate to strong"));
        assert_eq!(sample.revision.as_deref(), Some("Rev 3"));
        let (start, end) = sample.fuse.expect("fuse");
        assert!((0.0..end).contains(&start) && end <= 1.0);
    }

    #[test]
    fn the_band_never_counts_to_zero_or_invents_values() {
        assert!(band(&Facts::default(), false).is_none());
        let mut facts = Facts {
            action: true,
            shaking_short: Some("Measured near you".to_owned()),
            ..Facts::default()
        };
        let quiet = band(&facts, false).expect("band");
        assert_eq!(quiet.title, "Shaking alert");
        assert_eq!(quiet.status, "Experimental · not official");
        assert!(quiet.time.is_none() && quiet.intensity.is_none() && quiet.revision.is_none());
        assert_eq!(quiet.time_caption, "Arrival time unavailable");
        for (timing, figure, caption) in [
            (
                Timing::Ahead {
                    earliest_s: 0.3,
                    latest_s: 0.6,
                },
                "≈1–2 s",
                "uncalibrated estimate",
            ),
            (Timing::Arriving, "NOW", "shaking may be arriving"),
            (
                Timing::Passed { ago_s: 4.0 },
                "PASSED",
                "window passed; shaking may continue",
            ),
            (Timing::NoWarning, "NOW", "too close for warning"),
        ] {
            facts.timing = Some(timing);
            let shown = band(&facts, false).expect("band");
            assert_eq!(shown.time.as_deref(), Some(figure));
            assert_eq!(shown.time_caption, caption);
            assert!(!figure.contains('0') || figure.starts_with('≈'));
            assert_eq!(shown.tone == Tone::Rose, timing == Timing::NoWarning);
            assert_eq!(shown.fuse.is_some(), matches!(timing, Timing::Ahead { .. }));
        }
        facts.intensity = Some((0, 13));
        assert!(band(&facts, false).expect("band").intensity.is_none());
        assert_eq!(intensity_text((7, 7)).as_deref(), Some("VII"));
        assert_eq!(intensity_text((6, 5)).as_deref(), Some("V–VI"));
    }

    #[test]
    fn narrow_windows_get_the_two_row_compact_band() {
        // Below the full width the band takes a second row instead of clipping.
        assert!(height(640.) > height(1440.));
        assert_eq!(height(1259.), height(640.));
        assert_eq!(height(1260.), height(1440.));
    }
}
