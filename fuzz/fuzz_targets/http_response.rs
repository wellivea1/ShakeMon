#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/provider_audit/http1.rs"]
mod http1;
#[path = "../../xtask/src/parser_caller_limits.rs"]
mod parser_caller_limits;

// Keep the complete shared caller-limit inventory type-checked in this
// standalone target even though the sibling inventory parser owns these fields.
const _: [usize; 3] = [
    parser_caller_limits::SELECTED_INVENTORY_MAXIMUM_LINE_BYTES,
    parser_caller_limits::SELECTED_STANDARD_MAXIMUM_INVENTORY_ROWS,
    parser_caller_limits::SELECTED_LARGE_MAXIMUM_INVENTORY_ROWS,
];

fuzz_target!(|data: &[u8]| {
    http1::exercise_fuzz_input(data);
});
