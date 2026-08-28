#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/rt0_control_fuzz.rs"]
mod rt0_control_fuzz;

fuzz_target!(|data: &[u8]| {
    rt0_control_fuzz::exercise_fuzz_input(data);
});
