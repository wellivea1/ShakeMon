#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/capture_fuzz.rs"]
mod capture_fuzz;

fuzz_target!(|data: &[u8]| {
    capture_fuzz::exercise_fuzz_input(data, false);
});
