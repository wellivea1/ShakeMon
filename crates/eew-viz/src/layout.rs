//! Region geometry and the elevation system, `planning/14` sections 3.1 to 3.2.
//!
//! Layout is computed as data rather than expressed only in widget calls, so
//! the structural rules can be checked without a window: regions never
//! overlap, minimum sizes are respected, controls do not move when data
//! changes, and adjacent regions differ by exactly one elevation level.

/// Elevation levels, section 3.2.
///
/// Adjacent regions always differ by exactly one level. The rule is stated
/// here as an ordered enum so a violation is a comparison, not an opinion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Elevation {
    /// App background and map base.
    Canvas,
    /// Panels.
    Surface1,
    /// Group boxes, inputs, table headers.
    Surface2,
    /// Popovers, menus, tooltips.
    Surface3,
}

impl Elevation {
    /// Level index, `0` for canvas through `3` for the topmost surface.
    #[must_use]
    pub const fn level(self) -> u8 {
        match self {
            Self::Canvas => 0,
            Self::Surface1 => 1,
            Self::Surface2 => 2,
            Self::Surface3 => 3,
        }
    }

    /// Whether two regions may sit directly against one another.
    #[must_use]
    pub const fn is_adjacent_to(self, other: Self) -> bool {
        self.level().abs_diff(other.level()) == 1
    }
}

/// The spacing rhythm, section 3.2. All values are multiples of the base unit.
pub mod rhythm {
    /// Base spacing unit in logical pixels.
    pub const BASE: f32 = 4.0;
    /// Padding inside a panel.
    pub const PANEL_PADDING: f32 = 12.0;
    /// Gap between sections within a panel.
    pub const SECTION_GAP: f32 = 16.0;
    /// Gap between sibling controls.
    pub const CONTROL_GAP: f32 = 8.0;
    /// Gap between a label and the value it names.
    pub const LABEL_GAP: f32 = 4.0;
    /// Corner radius. Small on purpose: this is an instrument, not a
    /// consumer application.
    pub const RADIUS: f32 = 3.0;
    /// Separator thickness.
    pub const HAIRLINE: f32 = 1.0;

    /// Panel padding as an integer inset.
    ///
    /// Some toolkits express margins in whole pixels. Providing the integer
    /// form here keeps the value in one place instead of letting each call
    /// site convert, which is how a rhythm quietly drifts.
    pub const PANEL_PADDING_INSET: i8 = 12;

    /// The integer inset must equal the float value it mirrors.
    const _: () = assert!(PANEL_PADDING_INSET as f32 == PANEL_PADDING);
}

/// A rectangle in logical pixels, with the origin at the top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

impl Rect {
    /// Builds a rectangle.
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Right edge.
    #[must_use]
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    /// Bottom edge.
    #[must_use]
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    /// Whether this rectangle shares interior area with another.
    #[must_use]
    pub fn overlaps(&self, other: &Self) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Whether the rectangle has positive area.
    #[must_use]
    pub fn is_positive(&self) -> bool {
        self.width > 0.0 && self.height > 0.0
    }
}

/// Fixed heights and widths from section 3.1.
pub mod chrome {
    /// Disclaimer strip height. Always visible, never dismissable.
    pub const DISCLAIMER_H: f32 = 22.0;
    /// Application bar height.
    ///
    /// A compact two-line identity and standing-metric row. Forty points keeps
    /// both lines intact while returning twelve points to the map; persistent
    /// chrome should not dominate the scientific surface it describes.
    pub const APP_BAR_H: f32 = 40.0;
    /// Timeline and transport bar height.
    pub const TIMELINE_H: f32 = 96.0;
    /// Preferred status rail width.
    pub const RAIL_W: f32 = 264.0;
    /// Minimum status rail width before it collapses.
    pub const RAIL_MIN_W: f32 = 220.0;
    /// Collapsed status rail width, icons only.
    pub const RAIL_COLLAPSED_W: f32 = 44.0;
    /// Preferred inspector width.
    pub const INSPECTOR_W: f32 = 336.0;
    /// Minimum inspector width before it collapses.
    pub const INSPECTOR_MIN_W: f32 = 280.0;
    /// Visible restore rail when the inspector/layer column is collapsed.
    pub const INSPECTOR_COLLAPSED_W: f32 = 36.0;
    /// Minimum map width, section 3.1.
    pub const MAP_MIN_W: f32 = 640.0;
    /// Minimum map height, section 3.1.
    pub const MAP_MIN_H: f32 = 480.0;
    /// Height reserved by an active decision banner.
    pub const BANNER_H: f32 = 34.0;
}

/// The computed regions of one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Regions {
    /// Persistent claim-boundary strip.
    pub disclaimer: Rect,
    /// Identity, clocks, and global status.
    pub app_bar: Rect,
    /// Decision banner row, zero-height when no decision is active.
    pub banner: Option<Rect>,
    /// Pipeline, events, products, scenario.
    pub status_rail: Rect,
    /// The map canvas.
    pub map: Rect,
    /// Target detail and provenance.
    pub inspector: Rect,
    /// Transport and scrubber.
    pub timeline: Rect,
}

impl Regions {
    /// Every region in one slice, for invariant checks.
    #[must_use]
    pub fn all(&self) -> Vec<Rect> {
        let mut regions = vec![
            self.disclaimer,
            self.app_bar,
            self.status_rail,
            self.map,
            self.inspector,
            self.timeline,
        ];
        if let Some(banner) = self.banner {
            regions.push(banner);
        }
        regions
    }
}

/// Which side panels are expanded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelState {
    /// Whether the status rail is expanded rather than an icon rail.
    pub rail_expanded: bool,
    /// Whether the inspector is shown.
    pub inspector_visible: bool,
    /// Whether a decision banner occupies a row.
    pub banner_active: bool,
}

impl Default for PanelState {
    fn default() -> Self {
        Self {
            rail_expanded: true,
            inspector_visible: true,
            banner_active: false,
        }
    }
}

/// Computes the frame layout for a viewport.
///
/// Side panels give up width before the map does, and collapse entirely rather
/// than squeezing the map below its minimum. The map keeps its minimum size
/// even when that means the window cannot show everything, because a map too
/// small to read is worse than a clipped panel.
#[must_use]
pub fn regions(viewport_width: f32, viewport_height: f32, state: PanelState) -> Regions {
    let width = viewport_width.max(chrome::MAP_MIN_W);
    let height = viewport_height
        .max(chrome::DISCLAIMER_H + chrome::APP_BAR_H + chrome::TIMELINE_H + chrome::MAP_MIN_H);

    let disclaimer = Rect::new(0.0, 0.0, width, chrome::DISCLAIMER_H);
    let app_bar = Rect::new(0.0, disclaimer.bottom(), width, chrome::APP_BAR_H);

    let banner = state
        .banner_active
        .then(|| Rect::new(0.0, app_bar.bottom(), width, chrome::BANNER_H));

    let middle_top = banner.map_or_else(|| app_bar.bottom(), |rect| rect.bottom());
    let middle_height = height - middle_top - chrome::TIMELINE_H;

    // Panels yield width in preference order until the map reaches its floor.
    let mut rail_width = if state.rail_expanded {
        chrome::RAIL_W
    } else {
        chrome::RAIL_COLLAPSED_W
    };
    let mut inspector_width = if state.inspector_visible {
        chrome::INSPECTOR_W
    } else {
        0.0
    };

    let mut deficit = (rail_width + inspector_width + chrome::MAP_MIN_W) - width;
    if deficit > 0.0 && inspector_width > 0.0 {
        let give = deficit.min(chrome::INSPECTOR_W - chrome::INSPECTOR_MIN_W);
        inspector_width -= give;
        deficit -= give;
    }
    if deficit > 0.0 && state.rail_expanded {
        let give = deficit.min(chrome::RAIL_W - chrome::RAIL_MIN_W);
        rail_width -= give;
        deficit -= give;
    }
    if deficit > 0.0 && inspector_width > 0.0 {
        let give = deficit.min(inspector_width);
        inspector_width -= give;
        deficit -= give;
    }
    if deficit > 0.0 && rail_width > chrome::RAIL_COLLAPSED_W {
        rail_width = (rail_width - deficit).max(chrome::RAIL_COLLAPSED_W);
    }

    let status_rail = Rect::new(0.0, middle_top, rail_width, middle_height);
    let map_width = (width - rail_width - inspector_width).max(chrome::MAP_MIN_W);
    let map = Rect::new(status_rail.right(), middle_top, map_width, middle_height);
    let inspector = Rect::new(map.right(), middle_top, inspector_width, middle_height);
    let timeline = Rect::new(0.0, middle_top + middle_height, width, chrome::TIMELINE_H);

    Regions {
        disclaimer,
        app_bar,
        banner,
        status_rail,
        map,
        inspector,
        timeline,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESKTOP: (f32, f32) = (1280.0, 800.0);

    #[test]
    fn regions_never_overlap() {
        for state in [
            PanelState::default(),
            PanelState {
                banner_active: true,
                ..PanelState::default()
            },
            PanelState {
                rail_expanded: false,
                ..PanelState::default()
            },
            PanelState {
                inspector_visible: false,
                ..PanelState::default()
            },
        ] {
            let layout = regions(DESKTOP.0, DESKTOP.1, state);
            let all = layout.all();
            for (index, first) in all.iter().enumerate() {
                for second in all.iter().skip(index + 1) {
                    if first.is_positive() && second.is_positive() {
                        assert!(
                            !first.overlaps(second),
                            "{first:?} overlaps {second:?} for {state:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn the_three_columns_tile_the_middle_band_exactly() {
        let layout = regions(DESKTOP.0, DESKTOP.1, PanelState::default());
        assert_eq!(layout.status_rail.right(), layout.map.x);
        assert_eq!(layout.map.right(), layout.inspector.x);
        assert!((layout.inspector.right() - DESKTOP.0).abs() < 1e-3);
    }

    #[test]
    fn the_map_keeps_its_minimum_size() {
        for width in [640.0, 800.0, 1024.0, 1280.0, 2560.0] {
            let layout = regions(width, 800.0, PanelState::default());
            assert!(
                layout.map.width >= chrome::MAP_MIN_W,
                "map width {} at viewport {width}",
                layout.map.width
            );
            assert!(layout.map.height >= chrome::MAP_MIN_H);
        }
    }

    /// Section 3.1: the inspector gives up width before the rail does, and the
    /// rail collapses before the map is squeezed.
    #[test]
    fn panels_yield_width_in_the_declared_order() {
        let roomy = regions(1600.0, 800.0, PanelState::default());
        assert_eq!(roomy.status_rail.width, chrome::RAIL_W);
        assert_eq!(roomy.inspector.width, chrome::INSPECTOR_W);

        // At 1200 px the inspector must shrink first, and the rail hold.
        let tight = regions(1200.0, 800.0, PanelState::default());
        assert!(tight.inspector.width < chrome::INSPECTOR_W);
        assert_eq!(tight.status_rail.width, chrome::RAIL_W);

        // Narrower still, and the rail begins to give.
        let narrow = regions(1000.0, 800.0, PanelState::default());
        assert!(narrow.status_rail.width < chrome::RAIL_W);
    }

    #[test]
    fn a_collapsed_rail_uses_the_icon_width() {
        let layout = regions(
            DESKTOP.0,
            DESKTOP.1,
            PanelState {
                rail_expanded: false,
                ..PanelState::default()
            },
        );
        assert_eq!(layout.status_rail.width, chrome::RAIL_COLLAPSED_W);
    }

    #[test]
    fn a_hidden_inspector_takes_no_width_and_the_map_gains_it() {
        let shown = regions(DESKTOP.0, DESKTOP.1, PanelState::default());
        let hidden = regions(
            DESKTOP.0,
            DESKTOP.1,
            PanelState {
                inspector_visible: false,
                ..PanelState::default()
            },
        );
        assert_eq!(hidden.inspector.width, 0.0);
        assert!(hidden.map.width > shown.map.width);
    }

    /// Section 8.4: the banner reserves a row and pushes content down once. It
    /// must never overlay the map.
    #[test]
    fn a_decision_banner_pushes_content_down_rather_than_overlaying() {
        let quiet = regions(DESKTOP.0, DESKTOP.1, PanelState::default());
        let active = regions(
            DESKTOP.0,
            DESKTOP.1,
            PanelState {
                banner_active: true,
                ..PanelState::default()
            },
        );
        let banner = active.banner.expect("banner is active");
        assert_eq!(banner.y, active.app_bar.bottom());
        assert_eq!(active.map.y, banner.bottom());
        assert!(active.map.y > quiet.map.y);
        assert!(!banner.overlaps(&active.map));
    }

    /// Section 8.5: the disclaimer is always present and always at the top.
    #[test]
    fn the_disclaimer_strip_is_always_present_at_full_width() {
        for state in [
            PanelState::default(),
            PanelState {
                banner_active: true,
                rail_expanded: false,
                inspector_visible: false,
            },
        ] {
            let layout = regions(DESKTOP.0, DESKTOP.1, state);
            assert_eq!(layout.disclaimer.y, 0.0);
            assert_eq!(layout.disclaimer.height, chrome::DISCLAIMER_H);
            assert!((layout.disclaimer.width - DESKTOP.0).abs() < 1e-3);
        }
    }

    /// Section 2.6: data changes must not move controls. The transport bar is
    /// the control surface most at risk, so its geometry is pinned against
    /// every state that does not change the viewport.
    #[test]
    fn the_timeline_stays_put_when_only_panel_state_changes() {
        let base = regions(DESKTOP.0, DESKTOP.1, PanelState::default());
        for state in [
            PanelState {
                rail_expanded: false,
                ..PanelState::default()
            },
            PanelState {
                inspector_visible: false,
                ..PanelState::default()
            },
        ] {
            let other = regions(DESKTOP.0, DESKTOP.1, state);
            assert_eq!(
                base.timeline, other.timeline,
                "timeline moved for {state:?}"
            );
        }
    }

    #[test]
    fn every_region_has_positive_height() {
        let layout = regions(DESKTOP.0, DESKTOP.1, PanelState::default());
        for rect in layout.all() {
            assert!(rect.height > 0.0, "{rect:?} has no height");
        }
    }

    #[test]
    fn a_viewport_smaller_than_the_minimum_still_produces_a_usable_layout() {
        let layout = regions(320.0, 240.0, PanelState::default());
        assert!(layout.map.width >= chrome::MAP_MIN_W);
        assert!(layout.map.height >= chrome::MAP_MIN_H);
        for rect in layout.all() {
            assert!(rect.width >= 0.0 && rect.height >= 0.0);
        }
    }

    #[test]
    fn elevation_levels_are_ordered() {
        assert!(Elevation::Canvas < Elevation::Surface1);
        assert!(Elevation::Surface1 < Elevation::Surface2);
        assert!(Elevation::Surface2 < Elevation::Surface3);
    }

    /// Section 3.2: adjacent regions differ by exactly one level. The map sits
    /// on canvas and panels on surface-1, so that pairing must be adjacent,
    /// while canvas against surface-2 must not be.
    #[test]
    fn adjacency_holds_for_the_declared_pairings() {
        assert!(Elevation::Canvas.is_adjacent_to(Elevation::Surface1));
        assert!(Elevation::Surface1.is_adjacent_to(Elevation::Surface2));
        assert!(Elevation::Surface2.is_adjacent_to(Elevation::Surface3));

        assert!(!Elevation::Canvas.is_adjacent_to(Elevation::Surface2));
        assert!(!Elevation::Canvas.is_adjacent_to(Elevation::Surface3));
        assert!(!Elevation::Surface1.is_adjacent_to(Elevation::Surface3));
        assert!(!Elevation::Canvas.is_adjacent_to(Elevation::Canvas));
    }

    #[test]
    fn adjacency_is_symmetric() {
        for first in [
            Elevation::Canvas,
            Elevation::Surface1,
            Elevation::Surface2,
            Elevation::Surface3,
        ] {
            for second in [
                Elevation::Canvas,
                Elevation::Surface1,
                Elevation::Surface2,
                Elevation::Surface3,
            ] {
                assert_eq!(
                    first.is_adjacent_to(second),
                    second.is_adjacent_to(first),
                    "{first:?} and {second:?}"
                );
            }
        }
    }

    /// Every spacing value is a multiple of the base unit, which is what makes
    /// the rhythm read as deliberate rather than arbitrary.
    #[test]
    fn the_spacing_rhythm_is_a_multiple_of_the_base_unit() {
        for value in [
            rhythm::PANEL_PADDING,
            rhythm::SECTION_GAP,
            rhythm::CONTROL_GAP,
            rhythm::LABEL_GAP,
        ] {
            let steps = value / rhythm::BASE;
            assert!(
                (steps - steps.round()).abs() < 1e-6,
                "{value} is not a multiple of {}",
                rhythm::BASE
            );
        }
    }
}
