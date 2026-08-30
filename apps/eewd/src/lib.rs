//! Product-owned daemon seams for the experimental EEW background process.
//!
//! Provider-backed live StationXML execution remains locked. The exported
//! ownership seam exists so deterministic integration tests exercise the same
//! bounded pin-before-normalization path compiled into `eewd`.

pub mod live_stationxml;
pub mod rt0_logging;
