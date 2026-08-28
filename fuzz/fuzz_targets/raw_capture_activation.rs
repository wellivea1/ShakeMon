#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/raw_capture_activation_fuzz.rs"]
mod raw_capture_activation_fuzz;

fuzz_target!(|data: &[u8]| {
    raw_capture_activation_fuzz::exercise_fuzz_input(data);
});
