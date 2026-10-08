use eew_map_context::{
    ContextAdmissionLimits, ContextAdmissionPolicy, admit_context_manifest,
    decode_quantized_context_package, verify_context_package_bytes,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::exact_repeat_fuzz;

const MANIFEST: &[u8] =
    include_bytes!("../../assets/map-context/natural-earth-v5.1.2/manifest-v1.json");
const PACKAGE: &[u8] =
    include_bytes!("../../assets/map-context/natural-earth-v5.1.2/context-v1.json");
pub(crate) const BUNDLED_MAX_PACKAGE_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const REGISTERED_CONTEXT_PACKAGE_MAX_LEN: usize = BUNDLED_MAX_PACKAGE_BYTES + 1;

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let Some(policy) = policy() else {
        return;
    };
    let expanded = expand_directive(data);
    let candidate = expanded.as_deref().unwrap_or(data);
    let Ok(mut manifest): Result<Value, _> = serde_json::from_slice(MANIFEST) else {
        return;
    };
    let Ok(candidate_len) = u64::try_from(candidate.len()) else {
        return;
    };
    manifest["package"]["bytes"] = json!(candidate_len);
    manifest["package"]["sha256"] = json!(hex::encode(Sha256::digest(candidate)));
    manifest["resources"]["max_package_bytes"] = json!(BUNDLED_MAX_PACKAGE_BYTES);
    manifest["resources"]["max_decompressed_bytes"] = json!(BUNDLED_MAX_PACKAGE_BYTES);
    manifest["resources"]["max_features"] = json!(2_000);
    manifest["resources"]["max_points"] = json!(50_000);
    manifest["resources"]["max_label_candidates"] = json!(1_000);
    manifest["resources"]["max_storage_bytes"] = json!(BUNDLED_MAX_PACKAGE_BYTES);
    let Ok(manifest_bytes) = serde_json::to_vec(&manifest) else {
        return;
    };
    let Ok(admitted) = admit_context_manifest(&manifest_bytes, &policy) else {
        return;
    };
    let Ok(verified) = verify_context_package_bytes(&admitted, candidate) else {
        return;
    };
    let _result = decode_quantized_context_package(&verified);
}

fn policy() -> Option<ContextAdmissionPolicy> {
    let Ok(limits) = ContextAdmissionLimits::new(
        64 * 1024,
        BUNDLED_MAX_PACKAGE_BYTES as u64,
        BUNDLED_MAX_PACKAGE_BYTES as u64,
        2_000,
        50_000,
        1_000,
        BUNDLED_MAX_PACKAGE_BYTES as u64,
    ) else {
        return None;
    };
    ContextAdmissionPolicy::new(
        "eew.context.quantized-json",
        1,
        "eew.context.muted",
        1,
        limits,
    )
    .ok()
}

fn expand_directive(data: &[u8]) -> Option<Vec<u8>> {
    expand_directive_with_fixture(data, || serde_json::from_slice(PACKAGE).ok())
}

fn expand_directive_with_fixture(
    data: &[u8],
    decode_fixture: impl FnOnce() -> Option<Value>,
) -> Option<Vec<u8>> {
    if let Some(decoded) = exact_repeat_fuzz::decode_exact_repeat_seed(
        data,
        b"context-package-repeat:",
        REGISTERED_CONTEXT_PACKAGE_MAX_LEN,
    ) {
        return Some(decoded);
    }
    let directive = data
        .strip_suffix(b"\r\n")
        .or_else(|| data.strip_suffix(b"\n"))
        .unwrap_or(data);
    if directive == b"valid-package" {
        return Some(PACKAGE.to_vec());
    }
    // Ordinary fuzz inputs are passed to the production decoder by the caller.
    // Only authored mutation directives need the large bundled fixture tree.
    if !matches!(
        directive,
        b"count-drift"
            | b"skipped-index"
            | b"out-of-bounds"
            | b"open-ring"
            | b"third-coordinate"
            | b"unknown-field"
            | b"unsupported-schema"
    ) {
        return None;
    }
    let mut value = decode_fixture()?;
    match directive {
        b"count-drift" => value["counts"]["points"] = json!(14_086),
        b"skipped-index" => {
            value["layers"][0]["features"][1]["source_feature_index"] = json!(9);
        }
        b"out-of-bounds" => {
            value["layers"][0]["features"][0]["geometry"]["coordinates"][0][0][0] =
                json!(180_000_001);
        }
        b"open-ring" => {
            value["layers"][0]["features"][0]["geometry"]["coordinates"][0]
                .as_array_mut()?
                .pop();
        }
        b"third-coordinate" => {
            value["layers"][4]["features"][0]["geometry"]["coordinates"] = json!([1, 2, 3]);
        }
        b"unknown-field" => {
            value
                .as_object_mut()?
                .insert("future_field".to_owned(), json!(true));
        }
        b"unsupported-schema" => {
            value["schema_version"] = json!("eew.context.quantized-json/2");
        }
        _ => return None,
    }
    serde_json::to_vec(&value).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arbitrary_inputs_require_no_harness_preconditions() {
        for input in [&[][..], b"{", b"\0\xff", b"context-package-repeat:"] {
            exercise_fuzz_input(input);
        }
    }

    #[test]
    fn raw_payloads_and_unknown_directives_do_not_decode_the_bundled_fixture() {
        for input in [
            PACKAGE,
            b"{}".as_slice(),
            b"{",
            b"\0\xff",
            b"valid-package\0",
            b"count-drift-extra\n",
            b"context-package-repeat:20:2097152",
        ] {
            let mut fixture_decoded = false;
            assert!(
                expand_directive_with_fixture(input, || {
                    fixture_decoded = true;
                    None
                })
                .is_none()
            );
            assert!(
                !fixture_decoded,
                "raw payloads must not decode the bundled fixture"
            );
        }
        // A complete valid raw package still exercises the actual admission,
        // integrity and package parser, independently of directive expansion.
        exercise_fuzz_input(PACKAGE);
        decode_with_rehashed_manifest(PACKAGE, &policy().expect("compiled package policy"))
            .expect("valid raw package must remain admitted");
    }

    #[test]
    fn compact_seed_reaches_the_bundled_package_maximum_plus_one_refusal() {
        let candidate = expand_directive(include_bytes!(
            "../../fuzz/corpus/context_package/package-over-limit"
        ))
        .expect("reviewed maximum-plus-one directive must decode");
        assert_eq!(candidate.len(), REGISTERED_CONTEXT_PACKAGE_MAX_LEN);

        let error =
            decode_with_rehashed_manifest(&candidate, &policy().expect("compiled package policy"))
                .expect_err("maximum-plus-one package must fail");
        let admission = error
            .downcast_ref::<eew_map_context::ContextAdmissionError>()
            .expect("failure must retain the typed admission error");
        assert!(matches!(
            admission,
            eew_map_context::ContextAdmissionError::ResourceLimit {
                resource: "package.bytes",
                declared,
                maximum,
            } if *declared == REGISTERED_CONTEXT_PACKAGE_MAX_LEN as u64
                && *maximum == BUNDLED_MAX_PACKAGE_BYTES as u64
        ));
    }

    #[test]
    fn compact_directive_decodes_only_the_registered_overbound_case() {
        for input in [
            b"context-package-repeat:20:2097152".as_slice(),
            b"context-package-repeat:20:2097154".as_slice(),
            b"context-package-repeat:2g:2097153".as_slice(),
            b"context-package-repeat:20:2097153:extra".as_slice(),
        ] {
            assert!(expand_directive(input).is_none());
        }
    }

    #[test]
    fn valid_directive_decodes_and_registered_corruptions_are_refused() {
        let policy = policy().expect("compiled package policy");
        let valid = expand_directive(b"valid-package").expect("valid package directive");
        assert!(decode_with_rehashed_manifest(&valid, &policy).is_ok());
        for directive in [
            b"count-drift".as_slice(),
            b"skipped-index",
            b"out-of-bounds",
            b"open-ring",
            b"third-coordinate",
            b"unknown-field",
            b"unsupported-schema",
        ] {
            let candidate = expand_directive(directive).expect("registered directive");
            assert!(
                decode_with_rehashed_manifest(&candidate, &policy).is_err(),
                "registered semantic corruption must be refused"
            );
        }
    }

    fn decode_with_rehashed_manifest(
        candidate: &[u8],
        policy: &ContextAdmissionPolicy,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let mut manifest: Value = serde_json::from_slice(MANIFEST)?;
        let candidate_len = u64::try_from(candidate.len())?;
        manifest["package"]["bytes"] = json!(candidate_len);
        manifest["package"]["sha256"] = json!(hex::encode(Sha256::digest(candidate)));
        manifest["resources"]["max_package_bytes"] = json!(BUNDLED_MAX_PACKAGE_BYTES);
        manifest["resources"]["max_decompressed_bytes"] = json!(BUNDLED_MAX_PACKAGE_BYTES);
        manifest["resources"]["max_features"] = json!(2_000);
        manifest["resources"]["max_points"] = json!(50_000);
        manifest["resources"]["max_label_candidates"] = json!(1_000);
        manifest["resources"]["max_storage_bytes"] = json!(BUNDLED_MAX_PACKAGE_BYTES);
        let manifest_bytes = serde_json::to_vec(&manifest)?;
        let admitted = admit_context_manifest(&manifest_bytes, policy)?;
        let verified = verify_context_package_bytes(&admitted, candidate)?;
        decode_quantized_context_package(&verified)
            .map(|_| ())
            .map_err(Into::into)
    }
}
