use eew_map_context::{
    ContextAdmissionLimits, ContextAdmissionPolicy, HARD_MAX_CONTEXT_MANIFEST_BYTES,
    admit_context_manifest,
};

use crate::exact_repeat_fuzz;

const REGISTERED_CONTEXT_MANIFEST_MAX_LEN: usize = HARD_MAX_CONTEXT_MANIFEST_BYTES + 1;

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    exercise_case(data);
    if let Some(decoded) = decode_repeat_seed(data) {
        exercise_case(&decoded);
    }
}

fn exercise_case(data: &[u8]) {
    let Ok(limits) = ContextAdmissionLimits::new(
        HARD_MAX_CONTEXT_MANIFEST_BYTES,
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

fn decode_repeat_seed(data: &[u8]) -> Option<Vec<u8>> {
    exact_repeat_fuzz::decode_exact_repeat_seed(
        data,
        b"context-manifest-repeat:",
        REGISTERED_CONTEXT_MANIFEST_MAX_LEN,
    )
}

#[cfg(test)]
mod tests {
    use eew_map_context::{ContextAdmissionError, ContextAdmissionLimits};

    use super::{
        HARD_MAX_CONTEXT_MANIFEST_BYTES, REGISTERED_CONTEXT_MANIFEST_MAX_LEN, decode_repeat_seed,
        exercise_fuzz_input,
    };

    #[test]
    fn arbitrary_inputs_require_no_harness_preconditions() {
        for input in [&[][..], b"{", b"\0\xff", b"context-manifest-repeat:"] {
            exercise_fuzz_input(input);
        }
    }

    #[test]
    fn compact_seed_reaches_the_exact_manifest_maximum_plus_one_refusal() {
        let decoded = decode_repeat_seed(include_bytes!(
            "../../fuzz/corpus/context_manifest/manifest-over-limit"
        ))
        .expect("reviewed maximum-plus-one directive must decode");
        assert_eq!(decoded.len(), REGISTERED_CONTEXT_MANIFEST_MAX_LEN);

        let limits = ContextAdmissionLimits::new(
            HARD_MAX_CONTEXT_MANIFEST_BYTES,
            16 * 1024 * 1024,
            64 * 1024 * 1024,
            100_000,
            1_000_000,
            25_000,
            32 * 1024 * 1024,
        )
        .expect("registered limits");
        let policy = eew_map_context::ContextAdmissionPolicy::new(
            "fixture.context",
            1,
            "fixture.muted",
            1,
            limits,
        )
        .expect("registered policy");
        assert!(matches!(
            eew_map_context::admit_context_manifest(&decoded, &policy),
            Err(ContextAdmissionError::ManifestTooLarge { actual, maximum })
                if actual == REGISTERED_CONTEXT_MANIFEST_MAX_LEN
                    && maximum == HARD_MAX_CONTEXT_MANIFEST_BYTES
        ));
    }

    #[test]
    fn compact_directive_decodes_only_the_registered_overbound_case() {
        for input in [
            b"context-manifest-repeat:20:65536".as_slice(),
            b"context-manifest-repeat:20:65538".as_slice(),
            b"context-manifest-repeat:2g:65537".as_slice(),
            b"context-manifest-repeat:20:65537:extra".as_slice(),
        ] {
            assert!(decode_repeat_seed(input).is_none());
        }
    }
}
