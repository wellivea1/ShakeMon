#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../xtask/src/capture_run_ledger_fuzz.rs"]
mod capture_run_ledger_fuzz;

fuzz_target!(|data: &[u8]| {
    capture_run_ledger_fuzz::exercise_fuzz_input(data);
});
