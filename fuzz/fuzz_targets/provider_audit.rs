#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/provider_audit/parser.rs"]
mod parser;
#[path = "../../xtask/src/provider_audit/streams_xml.rs"]
mod streams_xml;

fuzz_target!(|data: &[u8]| {
    parser::exercise_fuzz_input(data);
});
