use eew_map_context::{
    ContextAdmissionLimits, ContextAdmissionPolicy, admit_context_manifest,
    decode_quantized_context_package, verify_context_package_bytes,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MANIFEST: &[u8] =
    include_bytes!("../../assets/map-context/natural-earth-v5.1.2/manifest-v1.json");
const PACKAGE: &[u8] =
    include_bytes!("../../assets/map-context/natural-earth-v5.1.2/context-v1.json");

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
    manifest["resources"]["max_package_bytes"] = json!(2 * 1024 * 1024);
    manifest["resources"]["max_decompressed_bytes"] = json!(2 * 1024 * 1024);
    manifest["resources"]["max_features"] = json!(2_000);
    manifest["resources"]["max_points"] = json!(50_000);
    manifest["resources"]["max_label_candidates"] = json!(1_000);
    manifest["resources"]["max_storage_bytes"] = json!(2 * 1024 * 1024);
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
        2 * 1024 * 1024,
        2 * 1024 * 1024,
        2_000,
        50_000,
        1_000,
        2 * 1024 * 1024,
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
    let directive = data
        .strip_suffix(b"\r\n")
        .or_else(|| data.strip_suffix(b"\n"))
        .unwrap_or(data);
    if directive == b"valid-package" {
        return Some(PACKAGE.to_vec());
    }
    let mut value: Value = serde_json::from_slice(PACKAGE).ok()?;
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
        manifest["resources"]["max_package_bytes"] = json!(2 * 1024 * 1024);
        manifest["resources"]["max_decompressed_bytes"] = json!(2 * 1024 * 1024);
        manifest["resources"]["max_features"] = json!(2_000);
        manifest["resources"]["max_points"] = json!(50_000);
        manifest["resources"]["max_label_candidates"] = json!(1_000);
        manifest["resources"]["max_storage_bytes"] = json!(2 * 1024 * 1024);
        let manifest_bytes = serde_json::to_vec(&manifest)?;
        let admitted = admit_context_manifest(&manifest_bytes, policy)?;
        let verified = verify_context_package_bytes(&admitted, candidate)?;
        decode_quantized_context_package(&verified)
            .map(|_| ())
            .map_err(Into::into)
    }
}
