#![no_main]
#![forbid(unsafe_code)]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    xtask::exercise_rt0_windows_host_verifier_fuzz_input(data);
});
