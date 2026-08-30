#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/context_package_fuzz.rs"]
mod context_package_fuzz;
#[path = "../../xtask/src/exact_repeat_fuzz.rs"]
mod exact_repeat_fuzz;

fuzz_target!(|data: &[u8]| {
    context_package_fuzz::exercise_fuzz_input(data);
});
