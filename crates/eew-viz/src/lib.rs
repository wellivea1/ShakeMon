//! Rendering primitives for the native console.
//!
//! This crate holds the parts of the visual design that can be stated as
//! properties and checked without a window: the palette, the colour laws, the
//! fixed display domains, and the numeric formats. `planning/14` is the owning
//! specification; the tests here are that document's laws expressed as code.
//!
//! It deliberately depends on no windowing or graphics toolkit, so every rule
//! it encodes is verifiable headlessly and cannot drift with the backend.

#![forbid(unsafe_code)]

pub mod camera;
pub mod chrome;
pub mod color;
pub mod context;
pub mod contours;
pub mod fields;
pub mod format;
pub mod inspect;
pub mod keymap;
pub mod layers;
pub mod layout;
pub mod legend;
pub mod map;
pub mod marks;
pub mod ramp;
pub mod raster;
pub mod tokens;

/// The claim boundary shown on every user-facing surface.
pub const DISCLAIMER: &str = concat!(
    "EXPERIMENTAL REPLAY / RESEARCH SOFTWARE \u{2014} ",
    "NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE \u{2014} ",
    "DO NOT USE FOR PROTECTIVE ACTION"
);

#[cfg(test)]
mod tests {
    use super::DISCLAIMER;

    #[test]
    fn the_disclaimer_states_all_three_limits() {
        assert!(DISCLAIMER.contains("EXPERIMENTAL"));
        assert!(DISCLAIMER.contains("NOT AN OFFICIAL EARTHQUAKE WARNING SOURCE"));
        assert!(DISCLAIMER.contains("DO NOT USE FOR PROTECTIVE ACTION"));
    }
}
