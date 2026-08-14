#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/stationxml_fuzz.rs"]
mod stationxml_fuzz;

fuzz_target!(|data: &[u8]| {
    stationxml_fuzz::exercise_fuzz_input(data);
});
