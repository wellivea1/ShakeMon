use eew_map_context::{
    ContextSourceAdmissionPolicy, ContextSourceBuildIdentity, ContextSourceIdentity,
    ContextSourceLimits, admit_context_source_inventory,
};
use serde_json::{Value, json};

const INVENTORY_SHA256: &str = "199d40d3069bf053709f859ed21fb54ab400284e18cad5c7117d3e46b203e1f2";

pub(crate) fn exercise_fuzz_input(data: &[u8]) {
    let Some(policy) = policy() else {
        return;
    };
    let expanded = expand_directive(data);
    let candidate = expanded.as_deref().unwrap_or(data);
    let _result = admit_context_source_inventory(candidate, &policy);
}

fn policy() -> Option<ContextSourceAdmissionPolicy> {
    let Ok(source) = ContextSourceIdentity::new(
        "fixture.source-v1",
        INVENTORY_SHA256,
        "fixture.source",
        "v1.0.0",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "LicenseRef-Project-Synthetic",
        "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
    ) else {
        return None;
    };
    let Ok(build) = ContextSourceBuildIdentity::new("fixture.context", 1, "fixture.muted", 1)
    else {
        return None;
    };
    let Ok(limits) = ContextSourceLimits::new(16 * 1024, 4, 16 * 1024, 32 * 1024) else {
        return None;
    };
    Some(ContextSourceAdmissionPolicy::new(source, build, limits))
}

fn expand_directive(data: &[u8]) -> Option<Vec<u8>> {
    const VALID: &[u8] =
        include_bytes!("../../fuzz/corpus/context_source_inventory/valid-inventory");
    let directive = data
        .strip_suffix(b"\r\n")
        .or_else(|| data.strip_suffix(b"\n"))
        .unwrap_or(data);
    let mut value: Value = serde_json::from_slice(VALID).ok()?;
    match directive {
        b"duplicate-artifact" => {
            let first = value.pointer("/artifacts/0/id")?.clone();
            *value.pointer_mut("/artifacts/1/id")? = first;
        }
        b"path-traversal" => {
            *value.pointer_mut("/artifacts/1/relative_path")? = json!("../data.geojson");
        }
        b"resource-over-limit" => {
            *value.pointer_mut("/artifacts/1/bytes")? = json!(16 * 1024 + 1);
        }
        b"rights-unknown" => {
            *value.pointer_mut("/source/rights/redistribution")? = json!("unknown");
        }
        b"unknown-field" => {
            value
                .as_object_mut()?
                .insert("unexpected".to_owned(), json!(true));
        }
        b"unsupported-schema" => {
            *value.pointer_mut("/schema_version")? = json!("eew.map-context.source-inventory/2");
        }
        b"wrong-commit-url" => {
            *value.pointer_mut("/artifacts/1/canonical_url")? =
                json!("https://example.invalid/data.geojson");
        }
        b"wrong-snapshot" => {
            *value.pointer_mut("/source_snapshot_sha256")? = json!("e".repeat(64));
        }
        _ => return None,
    }
    serde_json::to_vec(&value).ok()
}

#[cfg(test)]
mod tests {
    use eew_map_context::ContextAdmissionError;

    use super::*;

    const VALID: &[u8] =
        include_bytes!("../../fuzz/corpus/context_source_inventory/valid-inventory");

    #[test]
    fn valid_seed_reaches_success_and_every_directive_reaches_its_reviewed_refusal() {
        type ExpectedError = fn(&ContextAdmissionError) -> bool;

        let policy = policy().expect("compiled synthetic source policy");
        assert!(admit_context_source_inventory(VALID, &policy).is_ok());

        let cases: [(&[u8], ExpectedError); 8] = [
            (b"duplicate-artifact", |error| {
                matches!(error, ContextAdmissionError::DuplicateValue { .. })
            }),
            (b"path-traversal", |error| {
                matches!(error, ContextAdmissionError::InvalidField { .. })
            }),
            (b"resource-over-limit", |error| {
                matches!(error, ContextAdmissionError::ResourceLimit { .. })
            }),
            (b"rights-unknown", |error| {
                matches!(error, ContextAdmissionError::RightsNotAllowed { .. })
            }),
            (b"unknown-field", |error| {
                matches!(error, ContextAdmissionError::Json { .. })
            }),
            (b"unsupported-schema", |error| {
                matches!(error, ContextAdmissionError::UnsupportedSchema { .. })
            }),
            (b"wrong-commit-url", |error| {
                matches!(error, ContextAdmissionError::InvalidField { .. })
            }),
            (b"wrong-snapshot", |error| {
                matches!(error, ContextAdmissionError::UnsupportedValue { .. })
            }),
        ];
        for (directive, expected) in cases {
            let expanded = expand_directive(directive).expect("registered directive");
            let error = admit_context_source_inventory(&expanded, &policy)
                .expect_err("registered invalid seed must fail");
            assert!(expected(&error), "wrong error for registered directive");
        }
    }
}
