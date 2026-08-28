use std::path::PathBuf;

use eew_core::{ConfigValidationContext, ValidatedConfig};

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let platform_data_root = if cfg!(windows) {
        PathBuf::from(r"C:\experimental-eew-config-fuzz")
    } else {
        PathBuf::from("/tmp/experimental-eew-config-fuzz")
    };
    let context = ConfigValidationContext::new(None, platform_data_root);
    let _result = ValidatedConfig::from_toml_bytes(data, &context);
}
