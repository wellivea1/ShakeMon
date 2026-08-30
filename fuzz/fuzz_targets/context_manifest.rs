#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/context_manifest_fuzz.rs"]
mod context_manifest_fuzz;
#[path = "../../xtask/src/exact_repeat_fuzz.rs"]
mod exact_repeat_fuzz;

fuzz_target!(|data: &[u8]| {
    context_manifest_fuzz::exercise_fuzz_input(data);
});
