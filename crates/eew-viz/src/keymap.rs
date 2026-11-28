//! The keyboard map, `planning/14` section 9.
//!
//! Section 10 requires full keyboard operability, and a shortcut overlay that
//! is written separately from the handler is a list of promises rather than a
//! description. The bindings are declared once, here. The console dispatches
//! from this table and the on-screen overlay renders the same table, so a key
//! that works is shown and a key that is shown works.
//!
//! Bindings that the console cannot yet honour are absent rather than listed
//! as inert. A shortcut overlay advertising an export that does not exist is
//! the same failure as a map painting a value it does not have.

/// Something the console can be asked to do from the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    /// Start or stop the replay clock.
    PlayPause,
    /// Step the clock back one tenth of a second.
    StepBackSmall,
    /// Step the clock forward one tenth of a second.
    StepForwardSmall,
    /// Step the clock back one second.
    StepBackLarge,
    /// Step the clock forward one second.
    StepForwardLarge,
    /// Jump to the start of the replay.
    JumpStart,
    /// Jump to the end of the replay.
    JumpEnd,
    /// Pan the presentation camera north.
    MapPanNorth,
    /// Pan the presentation camera south.
    MapPanSouth,
    /// Pan the presentation camera west.
    MapPanWest,
    /// Pan the presentation camera east.
    MapPanEast,
    /// Zoom the presentation camera in around its centre.
    MapZoomIn,
    /// Zoom the presentation camera out around its centre.
    MapZoomOut,
    /// Fit all current products and resume that follow mode.
    MapFitAll,
    /// Toggle the P-phase front.
    ToggleP,
    /// Toggle the S-phase front.
    ToggleS,
    /// Toggle the rupture layer.
    ToggleRupture,
    /// Toggle the arrival uncertainty bands.
    ToggleBands,
    /// Toggle station markers.
    ToggleStations,
    /// Switch the dominant measure.
    CycleMeasure,
    /// Show or hide the legend.
    ToggleLegend,
    /// Show or hide the inspector.
    ToggleInspector,
    /// Release a pinned inspection.
    ClearPin,
    /// Show or hide this list.
    ToggleShortcuts,
    /// Enter or leave native fullscreen.
    ToggleFullscreen,
}

impl Action {
    /// Every action, in the order the overlay lists them.
    #[must_use]
    pub const fn all() -> [Self; 25] {
        [
            Self::PlayPause,
            Self::StepBackSmall,
            Self::StepForwardSmall,
            Self::StepBackLarge,
            Self::StepForwardLarge,
            Self::JumpStart,
            Self::JumpEnd,
            Self::MapPanNorth,
            Self::MapPanSouth,
            Self::MapPanWest,
            Self::MapPanEast,
            Self::MapZoomIn,
            Self::MapZoomOut,
            Self::MapFitAll,
            Self::ToggleP,
            Self::ToggleS,
            Self::ToggleRupture,
            Self::ToggleBands,
            Self::ToggleStations,
            Self::CycleMeasure,
            Self::ToggleLegend,
            Self::ToggleInspector,
            Self::ClearPin,
            Self::ToggleShortcuts,
            Self::ToggleFullscreen,
        ]
    }

    /// Which group the overlay files this action under.
    #[must_use]
    pub const fn group(self) -> Group {
        match self {
            Self::PlayPause
            | Self::StepBackSmall
            | Self::StepForwardSmall
            | Self::StepBackLarge
            | Self::StepForwardLarge
            | Self::JumpStart
            | Self::JumpEnd => Group::Transport,
            Self::MapPanNorth
            | Self::MapPanSouth
            | Self::MapPanWest
            | Self::MapPanEast
            | Self::MapZoomIn
            | Self::MapZoomOut
            | Self::MapFitAll => Group::Map,
            Self::ToggleP
            | Self::ToggleS
            | Self::ToggleRupture
            | Self::ToggleBands
            | Self::ToggleStations
            | Self::CycleMeasure => Group::Layers,
            Self::ToggleLegend
            | Self::ToggleInspector
            | Self::ClearPin
            | Self::ToggleShortcuts
            | Self::ToggleFullscreen => Group::View,
        }
    }
}

/// A heading in the shortcut overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    /// The replay clock.
    Transport,
    /// What the map draws.
    Layers,
    /// Presentation-only map camera controls.
    Map,
    /// What the window shows.
    View,
}

impl Group {
    /// The heading text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Transport => "Transport",
            Self::Layers => "Layers",
            Self::Map => "Map camera",
            Self::View => "View",
        }
    }

    /// Every group, in overlay order.
    #[must_use]
    pub const fn all() -> [Self; 4] {
        [Self::Transport, Self::Map, Self::Layers, Self::View]
    }
}

/// One binding: the keys, what they do, and how it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Binding {
    /// The key combination as the overlay prints it.
    pub keys: &'static str,
    /// What pressing it does.
    pub action: Action,
    /// A sentence naming the effect.
    pub description: &'static str,
}

/// Every binding the console honours.
pub const BINDINGS: &[Binding] = &[
    Binding {
        keys: "Space",
        action: Action::PlayPause,
        description: "Play or pause the replay",
    },
    Binding {
        keys: "\u{2190}",
        action: Action::StepBackSmall,
        description: "Step back 0.1 s",
    },
    Binding {
        keys: "\u{2192}",
        action: Action::StepForwardSmall,
        description: "Step forward 0.1 s",
    },
    Binding {
        keys: "Shift+\u{2190}",
        action: Action::StepBackLarge,
        description: "Step back 1 s",
    },
    Binding {
        keys: "Shift+\u{2192}",
        action: Action::StepForwardLarge,
        description: "Step forward 1 s",
    },
    Binding {
        keys: "Home",
        action: Action::JumpStart,
        description: "Jump to the origin time",
    },
    Binding {
        keys: "End",
        action: Action::JumpEnd,
        description: "Jump to the end of the replay",
    },
    Binding {
        keys: "Ctrl+↑",
        action: Action::MapPanNorth,
        description: "Pan the map view north",
    },
    Binding {
        keys: "Ctrl+↓",
        action: Action::MapPanSouth,
        description: "Pan the map view south",
    },
    Binding {
        keys: "Ctrl+←",
        action: Action::MapPanWest,
        description: "Pan the map view west",
    },
    Binding {
        keys: "Ctrl+→",
        action: Action::MapPanEast,
        description: "Pan the map view east",
    },
    Binding {
        keys: "+",
        action: Action::MapZoomIn,
        description: "Zoom the map view in",
    },
    Binding {
        keys: "−",
        action: Action::MapZoomOut,
        description: "Zoom the map view out",
    },
    Binding {
        keys: "F",
        action: Action::MapFitAll,
        description: "Fit and follow all map products",
    },
    Binding {
        keys: "P",
        action: Action::ToggleP,
        description: "Toggle the P-wave front",
    },
    Binding {
        keys: "S",
        action: Action::ToggleS,
        description: "Toggle the S-wave front",
    },
    Binding {
        keys: "R",
        action: Action::ToggleRupture,
        description: "Toggle rupture progress",
    },
    Binding {
        keys: "U",
        action: Action::ToggleBands,
        description: "Toggle arrival uncertainty bands",
    },
    Binding {
        keys: "O",
        action: Action::ToggleStations,
        description: "Toggle direct observations",
    },
    Binding {
        keys: "M",
        action: Action::CycleMeasure,
        description: "Switch between PGA and PGV",
    },
    Binding {
        keys: "L",
        action: Action::ToggleLegend,
        description: "Show or hide the legend",
    },
    Binding {
        keys: "I",
        action: Action::ToggleInspector,
        description: "Show or hide the inspector",
    },
    Binding {
        keys: "Esc",
        action: Action::ClearPin,
        description: "Release the pinned target",
    },
    Binding {
        keys: "F1",
        action: Action::ToggleShortcuts,
        description: "Show or hide this list",
    },
    Binding {
        keys: "F11",
        action: Action::ToggleFullscreen,
        description: "Enter or leave fullscreen",
    },
];

/// The bindings in one group, in declaration order.
#[must_use]
pub fn bindings_in(group: Group) -> Vec<&'static Binding> {
    BINDINGS
        .iter()
        .filter(|binding| binding.action.group() == group)
        .collect()
}

/// The keys bound to an action, if it has any.
#[must_use]
pub fn keys_for(action: Action) -> Option<&'static str> {
    BINDINGS
        .iter()
        .find(|binding| binding.action == action)
        .map(|binding| binding.keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::Layer;
    use std::collections::HashSet;

    /// The property that makes the overlay a description rather than a promise:
    /// every action the console can perform has a key that performs it.
    #[test]
    fn every_action_has_a_binding() {
        for action in Action::all() {
            assert!(
                keys_for(action).is_some(),
                "{action:?} appears in Action::all with no key bound to it"
            );
        }
    }

    /// And the converse: no binding names an action outside the enum, which
    /// the type system already guarantees, so what is left to check is that
    /// none is declared twice.
    #[test]
    fn no_action_is_bound_twice() {
        let mut seen = HashSet::new();
        for binding in BINDINGS {
            assert!(
                seen.insert(binding.action),
                "{:?} is bound to more than one key",
                binding.action
            );
        }
        assert_eq!(seen.len(), Action::all().len());
    }

    #[test]
    fn no_key_combination_is_used_twice() {
        let mut seen = HashSet::new();
        for binding in BINDINGS {
            assert!(
                seen.insert(binding.keys),
                "{} is bound to more than one action",
                binding.keys
            );
        }
    }

    /// The layer shortcuts are declared in two places by necessity — the layer
    /// owns its key, the keymap owns the dispatch — so they are checked
    /// against each other rather than trusted to stay aligned.
    #[test]
    fn layer_shortcuts_agree_with_the_keymap() {
        for (layer, action) in [
            (Layer::PFront, Action::ToggleP),
            (Layer::SFront, Action::ToggleS),
            (Layer::Rupture, Action::ToggleRupture),
            (Layer::Bands, Action::ToggleBands),
            (Layer::Stations, Action::ToggleStations),
        ] {
            let key = layer.shortcut().expect("this layer declares a shortcut");
            let expected = key.to_string();
            assert_eq!(
                keys_for(action),
                Some(expected.as_str()),
                "{layer:?} and {action:?} disagree about the key"
            );
        }
    }

    #[test]
    fn every_group_has_at_least_one_binding() {
        for group in Group::all() {
            assert!(
                !bindings_in(group).is_empty(),
                "{group:?} is an empty heading"
            );
        }
        let grouped: usize = Group::all().iter().map(|g| bindings_in(*g).len()).sum();
        assert_eq!(
            grouped,
            BINDINGS.len(),
            "a binding fell outside every group"
        );
    }

    #[test]
    fn every_binding_reads_as_a_sentence() {
        for binding in BINDINGS {
            assert!(!binding.keys.is_empty());
            assert!(
                binding.description.len() > 8,
                "{} has no useful description",
                binding.keys
            );
        }
    }
}
