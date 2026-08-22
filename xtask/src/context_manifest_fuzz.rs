use eew_map_context::{ContextAdmissionLimits, ContextAdmissionPolicy, admit_context_manifest};

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let Ok(limits) = ContextAdmissionLimits::new(
        64 * 1024,
        16 * 1024 * 1024,
        64 * 1024 * 1024,
        100_000,
        1_000_000,
        25_000,
        32 * 1024 * 1024,
    ) else {
        return;
    };
    let Ok(policy) = ContextAdmissionPolicy::new("fixture.context", 1, "fixture.muted", 1, limits)
    else {
        return;
    };
    let _result = admit_context_manifest(data, &policy);
}
