#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/provider_audit/inventory_compare/parser.rs"]
mod parser;

fuzz_target!(|data: &[u8]| {
    parser::exercise_fuzz_input(data);
});
