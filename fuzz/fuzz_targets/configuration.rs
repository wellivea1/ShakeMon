#![no_main]

use std::path::PathBuf;

use eew_core::{ConfigValidationContext, ValidatedConfig};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let platform_data_root = if cfg!(windows) {
        PathBuf::from(r"C:\experimental-eew-config-fuzz")
    } else {
        PathBuf::from("/tmp/experimental-eew-config-fuzz")
    };
    let context = ConfigValidationContext::new(None, platform_data_root);
    let _result = ValidatedConfig::from_toml_bytes(data, &context);
});
