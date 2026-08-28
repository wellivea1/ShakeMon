#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/capture_v2_fuzz.rs"]
mod capture_v2_fuzz;

fuzz_target!(|data: &[u8]| {
    capture_v2_fuzz::exercise_fuzz_input(data);
});
