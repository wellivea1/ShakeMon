#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/context_source_fuzz.rs"]
mod context_source_fuzz;

fuzz_target!(|data: &[u8]| {
    context_source_fuzz::exercise_fuzz_input(data);
});
