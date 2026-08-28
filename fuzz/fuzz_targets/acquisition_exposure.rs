#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/acquisition_exposure_fuzz.rs"]
mod acquisition_exposure_fuzz;

fuzz_target!(|data: &[u8]| {
    acquisition_exposure_fuzz::exercise_fuzz_input(data);
});
