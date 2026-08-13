#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/provider_audit/inventory_compare/http1.rs"]
mod http1;

fuzz_target!(|data: &[u8]| {
    http1::exercise_fuzz_input(data);
});
