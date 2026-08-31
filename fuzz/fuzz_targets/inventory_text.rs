#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/provider_audit/inventory_compare/parser.rs"]
mod parser;
#[path = "../../xtask/src/parser_caller_limits.rs"]
mod parser_caller_limits;

// Keep the complete shared caller-limit inventory type-checked in this
// standalone target even though the sibling HTTP parser owns these fields.
const _: [usize; 2] = [
    parser_caller_limits::SELECTED_HTTP_MAXIMUM_HEADER_BYTES,
    parser_caller_limits::SELECTED_HTTP_MAXIMUM_HEADER_FIELDS,
];

fuzz_target!(|data: &[u8]| {
    parser::exercise_fuzz_input(data);
});
