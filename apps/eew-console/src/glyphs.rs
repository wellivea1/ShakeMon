//! Characters the console prints, and proof the bundled faces carry them.
//!
//! `planning/14` section 4 bundles Inter and JetBrains Mono. Both are text
//! faces; neither is an icon font. A caption that reaches for a pictographic
//! codepoint therefore renders as a replacement box, and that is not a
//! hypothetical: the transport bar first shipped with `U+23EE` and `U+23ED`
//! for its jump controls and displayed `? Reset` and `? End` on screen.
//!
//! The transport captions live here so the row reads as one set. The test
//! module does the actual guarding, and it does not rely on this list: it
//! scans the crate's own source for every non-ASCII character and every
//! `\u{…}` escape in it, then resolves each against the font files the binary
//! embeds. A glyph the faces lack now fails the build instead of the screen,
//! whether or not anyone remembered to register it.

/// Jump to the start of the replay.
pub const RESET: &str = "\u{25c0}\u{25c0} Reset";
/// Start the clock.
pub const PLAY: &str = "\u{25b6} Play";
/// Stop the clock.
pub const PAUSE: &str = "\u{2016} Pause";
/// Jump to the end of the replay.
pub const END: &str = "End \u{25b6}\u{25b6}";
/// Step back one second.
pub const BACK_LARGE: &str = "\u{2212}1 s";
/// Step back one tenth of a second.
pub const BACK_SMALL: &str = "\u{2212}0.1 s";
/// Step forward one tenth of a second.
pub const FORWARD_SMALL: &str = "+0.1 s";
/// Step forward one second.
pub const FORWARD_LARGE: &str = "+1 s";
/// Opens the shortcut overlay.
pub const KEYS: &str = "Keys \u{b7} F1";

/// Each command is painted from the same vector master shipped with the brand.
pub(super) fn tool(
    ui: &mut egui::Ui,
    icon: &str,
    name: &str,
    active: bool,
    enabled: bool,
) -> egui::Response {
    use egui::{Color32, Stroke, StrokeKind, WidgetInfo, WidgetType, vec2};
    type Paths = std::collections::BTreeMap<&'static str, Vec<Vec<egui::Vec2>>>;
    static PATHS: std::sync::LazyLock<Paths> = std::sync::LazyLock::new(|| {
        let svg = include_str!("../../../assets/brand/controls.svg");
        svg.split("<symbol id=\"")
            .skip(1)
            .filter_map(|entry| {
                let (id, path) = entry.split_once('"')?;
                let geometry = path
                    .split("</symbol>")
                    .next()?
                    .split("points=\"")
                    .skip(1)
                    .map(|line| {
                        line.split('"')
                            .next()
                            .unwrap_or_default()
                            .split_whitespace()
                            .filter_map(|pair| {
                                let (x, y) = pair.split_once(',')?;
                                Some(vec2(x.parse().ok()?, y.parse().ok()?))
                            })
                            .collect()
                    })
                    .collect();
                Some((id, geometry))
            })
            .collect()
    });
    ui.add_enabled_ui(enabled, |ui| {
        let (rect, response) = ui.allocate_exact_size(vec2(26., 24.), egui::Sense::click());
        response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, name));
        let p = ui.painter_at(rect);
        let v = ui.visuals();
        if active || response.hovered() {
            p.rect_filled(
                rect,
                2.,
                if active {
                    v.selection.bg_fill
                } else {
                    v.widgets.hovered.bg_fill
                },
            );
        }
        if response.has_focus() {
            p.rect_stroke(rect.shrink(1.), 2., v.selection.stroke, StrokeKind::Inside);
        }
        let ink = if enabled {
            v.text_color()
        } else {
            Color32::from_gray(116)
        };
        if let Some(paths) = PATHS.get(icon) {
            let start = rect.center() - vec2(8., 8.);
            for path in paths {
                p.add(egui::Shape::line(
                    path.iter().map(|pt| start + *pt * (16. / 24.)).collect(),
                    Stroke::new(1.45_f32, ink),
                ));
            }
        }
        response.on_hover_text(name)
    })
    .inner
}

#[cfg(test)]
mod tests {
    use eew_products::ground_motion::ProductKind;
    use eew_viz::{
        format,
        keymap::BINDINGS,
        layers::{Layer, LayerSet},
        legend::{self, Surface},
        ramp::Measure,
    };

    /// The same bytes `install_fonts` embeds.
    const INTER: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
    /// The same bytes `install_fonts` embeds.
    const MONO: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");

    /// Every source file of this crate, scanned for printable characters.
    ///
    /// Compiled in rather than read from disk, so the test checks the sources
    /// this binary was actually built from.
    const SOURCES: [(&str, &str); 8] = [
        ("main.rs", include_str!("main.rs")),
        ("panels.rs", include_str!("panels.rs")),
        ("views.rs", include_str!("views.rs")),
        ("theme.rs", include_str!("theme.rs")),
        ("client.rs", include_str!("client.rs")),
        ("projection.rs", include_str!("projection.rs")),
        ("scene.rs", include_str!("scene.rs")),
        ("glyphs.rs", include_str!("glyphs.rs")),
    ];

    /// Characters this crate's source spells out, from either form.
    ///
    /// Comments are included along with string literals. That is deliberate:
    /// separating them would need a Rust parser, and holding prose to the same
    /// font as the interface costs nothing — both are read by people, and this
    /// crate has no reason to use a character its own faces cannot draw.
    fn characters_in_source() -> Vec<(char, &'static str)> {
        let mut found = Vec::new();
        for (name, text) in SOURCES {
            for character in text.chars().filter(|c| !c.is_ascii()) {
                found.push((character, name));
            }
            found.extend(escaped_characters(text).into_iter().map(|c| (c, name)));
        }
        found
    }

    /// Decodes every `\u{…}` escape in a source file.
    fn escaped_characters(text: &str) -> Vec<char> {
        let mut characters = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find("\\u{") {
            rest = &rest[start + 3..];
            let Some(end) = rest.find('}') else { break };
            if let Some(character) = u32::from_str_radix(&rest[..end], 16)
                .ok()
                .and_then(char::from_u32)
            {
                characters.push(character);
            }
            rest = &rest[end + 1..];
        }
        characters
    }

    /// Static strings the console prints that are built elsewhere.
    ///
    /// The generated legend is included by generating one: its labels are
    /// composed in `eew-viz`, so a character introduced there would otherwise
    /// reach the screen without appearing in this crate's source.
    fn strings_from_other_crates() -> Vec<String> {
        let mut strings = vec![
            eew_viz::DISCLAIMER.to_owned(),
            format::UNAVAILABLE.to_owned(),
        ];
        for binding in BINDINGS {
            strings.push(binding.keys.to_owned());
            strings.push(binding.description.to_owned());
        }
        for layer in Layer::all() {
            strings.push(layer.label().to_owned());
            strings.push(layer.basis().label().to_owned());
        }
        for measure in [Measure::Pga, Measure::Pgv] {
            strings.push(measure.units().to_owned());
        }
        for surface in [
            Surface::Field(Measure::Pga),
            Surface::Field(Measure::Pgv),
            Surface::Intensity,
        ] {
            let legend =
                legend::legend(surface, ProductKind::SourcePrediction, &LayerSet::default());
            for section in legend.sections {
                strings.push(section.title);
                for entry in section.entries {
                    strings.push(entry.label);
                    if let Some(note) = entry.note {
                        strings.push(note);
                    }
                }
            }
        }
        strings.extend(
            crate::context::bundled_place_names_for_tests()
                .expect("the exact bundled context must remain decodable"),
        );
        strings
    }

    #[test]
    fn every_printed_character_exists_in_a_bundled_face() {
        let inter = ttf_parser::Face::parse(INTER, 0).expect("Inter is a parseable face");
        let mono = ttf_parser::Face::parse(MONO, 0).expect("JetBrains Mono is a parseable face");
        let covered = |character: char| {
            character.is_whitespace()
                || inter.glyph_index(character).is_some()
                || mono.glyph_index(character).is_some()
        };

        let mut missing: Vec<String> = Vec::new();
        for (character, source) in characters_in_source() {
            if !covered(character) {
                missing.push(format!("U+{:04X} in {source}", u32::from(character)));
            }
        }
        for text in strings_from_other_crates() {
            for character in text.chars() {
                if !covered(character) {
                    missing.push(format!(
                        "U+{:04X} in a generated string: {text:?}",
                        u32::from(character)
                    ));
                }
            }
        }
        missing.sort_unstable();
        missing.dedup();
        assert!(
            missing.is_empty(),
            "these characters are in neither bundled face, so they render as \
             replacement boxes: {missing:?}"
        );
    }

    /// A guard on the guard. If the faces failed to parse, or the scan found
    /// nothing, the test above would pass by checking nothing at all.
    #[test]
    fn the_coverage_check_can_actually_fail() {
        let inter = ttf_parser::Face::parse(INTER, 0).expect("Inter is a parseable face");
        let mono = ttf_parser::Face::parse(MONO, 0).expect("JetBrains Mono is a parseable face");
        assert!(inter.glyph_index('A').is_some(), "Inter must carry 'A'");
        assert!(
            mono.glyph_index('0').is_some(),
            "the mono face must carry '0'"
        );

        // The codepoints that produced the reported defect: BLACK LEFT- and
        // RIGHT-POINTING DOUBLE TRIANGLE WITH VERTICAL BAR. Named by number
        // rather than written as escapes, because the scan above reads this
        // file too and would otherwise flag its own assertion.
        for code in [0x23EEu32, 0x23ED] {
            let absent = char::from_u32(code).expect("a valid scalar value");
            assert!(
                inter.glyph_index(absent).is_none() && mono.glyph_index(absent).is_none(),
                "U+{code:04X} is present after all, so the transport captions \
                 could have used it"
            );
        }

        // The scan must actually be reading sources, checked by looking for
        // characters known to be in them: the play triangle and minus sign from
        // the captions above, and the separator the panels use.
        let scanned: Vec<char> = characters_in_source()
            .into_iter()
            .map(|(character, _)| character)
            .collect();
        for code in [0x25B6u32, 0x2212, 0xB7] {
            let expected = char::from_u32(code).expect("a valid scalar value");
            assert!(
                scanned.contains(&expected),
                "the scan missed U+{code:04X}, which this crate's source contains"
            );
        }

        // And the cross-crate collection must actually be generating strings.
        // The legend's arrival note carries a less-than-or-equal that appears
        // nowhere in this crate, so finding it proves the generated side is
        // being read too.
        let generated = strings_from_other_crates().join(" ");
        let le = char::from_u32(0x2264).expect("a valid scalar value");
        assert!(
            generated.contains(le),
            "no generated string carried U+2264, so the legend was not built"
        );
        // Built from codepoints rather than written as an escape, for the same
        // reason as above: an escape here would be scanned as real source.
        let backslash = char::from_u32(0x5C).expect("a valid scalar value");
        let probe = format!("a {backslash}u{{2264}} b");
        assert_eq!(
            escaped_characters(&probe),
            vec![char::from_u32(0x2264).expect("a valid scalar value")],
            "the escape decoder must find exactly the one escape in {probe:?}"
        );
    }
}
