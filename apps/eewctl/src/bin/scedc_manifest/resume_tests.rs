//! What may be reused from disk, and what must not be.
//!
//! Each test here is an attack the previous rule allowed. Reuse used to require
//! only that a file existed at the planned path with the manifest's measured
//! size; its hash was then computed and recorded without ever being compared to
//! anything. Every case below passed that rule.

use std::{error::Error, fs, path::Path};

use super::{
    model::{ObjectKind, PlannedObject},
    resume::{TrustedReceipt, verify_existing},
};

type Fallible<T> = Result<T, Box<dyn Error>>;

const MANIFEST_SHA: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const TOOL: &str = "eew-scedc-manifest/0.1.0";
const KEY: &str = "continuous_waveforms/2017/2017_010/CIGSC__HNZ___2017010.ms";
const RELATIVE: &str = "continuous_waveforms/CIGSC__HNZ___2017010.ms";
const BODY: &[u8] = b"authorized payload bytes";
/// SHA-256 of `BODY`, computed by the same helper the acquisition path uses.
fn body_sha() -> String {
    eew_ingest::sha256_lower_hex(BODY)
}

/// The payload length as the manifest would measure it.
fn payload_len() -> u64 {
    u64::try_from(BODY.len()).expect("a test payload fits u64")
}

fn planned() -> PlannedObject {
    PlannedObject {
        key: KEY.to_owned(),
        kind: ObjectKind::ContinuousWaveform,
        network: "CI".to_owned(),
        station: Some("GSC".to_owned()),
        location: Some(String::new()),
        channel: Some("HNZ".to_owned()),
        utc_day: Some("2017-010".to_owned()),
        size_bytes: Some(payload_len()),
        etag: Some("\"abc\"".to_owned()),
        content_sha256: None,
        bucket: super::SCEDC_BUCKET.to_owned(),
        region: super::SCEDC_REGION.to_owned(),
        source_terms_id: super::SCEDC_TERMS_ID.to_owned(),
        evidence_population: super::EVIDENCE_POPULATION.to_owned(),
        storage_namespace: super::STORAGE_NAMESPACE.to_owned(),
    }
}

/// A receipt naming one completed acquisition, with fields overridable so a
/// test can break exactly one binding and leave the rest intact.
struct ReceiptSpec {
    schema_version: String,
    tool: String,
    manifest_sha256: String,
    status: String,
    key: String,
    size: u64,
    relative: String,
    content_sha256: Option<String>,
    terms: String,
}

impl Default for ReceiptSpec {
    fn default() -> Self {
        Self {
            schema_version: super::ACQUISITION_RECEIPT_SCHEMA.to_owned(),
            tool: TOOL.to_owned(),
            manifest_sha256: MANIFEST_SHA.to_owned(),
            status: "retrieved".to_owned(),
            key: KEY.to_owned(),
            size: payload_len(),
            relative: RELATIVE.to_owned(),
            content_sha256: Some(body_sha()),
            terms: super::SCEDC_TERMS_ID.to_owned(),
        }
    }
}

impl ReceiptSpec {
    fn write(&self, directory: &Path) -> Fallible<std::path::PathBuf> {
        let hash = match &self.content_sha256 {
            Some(hash) => format!("\"{hash}\""),
            None => "null".to_owned(),
        };
        let document = format!(
            r#"{{
  "schema_version": "{schema}",
  "manifest_sha256": "{manifest}",
  "acquisition_tool": "{tool}",
  "objects": [
    {{
      "key": "{key}",
      "status": "{status}",
      "expected_size_bytes": {size},
      "content_sha256": {hash},
      "storage_relative_path": "{relative}",
      "source_terms_id": "{terms}",
      "evidence_population": "{population}",
      "storage_namespace": "{namespace}"
    }}
  ]
}}
"#,
            schema = self.schema_version,
            manifest = self.manifest_sha256,
            tool = self.tool,
            key = self.key,
            status = self.status,
            size = self.size,
            relative = self.relative,
            terms = self.terms,
            population = super::EVIDENCE_POPULATION,
            namespace = super::STORAGE_NAMESPACE,
        );
        let path = directory.join(format!("receipt-{}.json", fastrand_name()));
        fs::write(&path, document)?;
        Ok(path)
    }
}

/// A distinct file name per receipt within one test directory.
fn fastrand_name() -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed).to_string()
}

struct Scratch {
    root: std::path::PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Fallible<Self> {
        let root = std::env::temp_dir().join(format!("eew-resume-{name}-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root)?;
        }
        fs::create_dir_all(root.join("continuous_waveforms"))?;
        Ok(Self { root })
    }

    fn place(&self, bytes: &[u8]) -> Fallible<()> {
        fs::write(self.root.join(RELATIVE), bytes)?;
        Ok(())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Best effort: a scratch directory that outlives one test run is
        // untidy, not a failure, and panicking in a drop would mask the real
        // assertion.
        drop(fs::remove_dir_all(&self.root));
    }
}

fn attempt(
    scratch: &Scratch,
    receipt: Option<&Path>,
) -> anyhow::Result<Option<super::resume::VerifiedPayload>> {
    let trusted = receipt
        .map(|path| TrustedReceipt::load(path, MANIFEST_SHA, TOOL))
        .transpose()?;
    verify_existing(
        &scratch.root,
        Path::new(RELATIVE),
        payload_len(),
        &planned(),
        trusted.as_ref(),
    )
}

#[test]
fn a_missing_payload_asks_for_a_fetch() -> Fallible<()> {
    let scratch = Scratch::new("missing")?;
    assert!(attempt(&scratch, None)?.is_none());
    Ok(())
}

/// The acceptance case from issue #19: arbitrary content of the right length
/// used to be accepted, hashed, and recorded as though the hash were evidence.
#[test]
fn same_size_arbitrary_content_is_rejected_without_a_receipt() -> Fallible<()> {
    let scratch = Scratch::new("no-receipt")?;
    scratch.place(b"forged payload of size!!")?;
    assert_eq!(b"forged payload of size!!".len(), BODY.len());

    let error = attempt(&scratch, None).expect_err("reuse must fail without a receipt");
    let message = format!("{error:#}");
    assert!(
        message.contains("no prior acquisition receipt"),
        "unexpected refusal: {message}"
    );
    // And nothing was overwritten.
    assert_eq!(
        fs::read(scratch.root.join(RELATIVE))?,
        b"forged payload of size!!"
    );
    Ok(())
}

/// Even with a receipt, content that is not the authorized content fails.
#[test]
fn same_size_arbitrary_content_is_rejected_against_a_receipt() -> Fallible<()> {
    let scratch = Scratch::new("wrong-bytes")?;
    scratch.place(b"forged payload of size!!")?;
    let receipt = ReceiptSpec::default().write(&scratch.root)?;

    let error = attempt(&scratch, Some(&receipt)).expect_err("a hash mismatch must fail");
    let message = format!("{error:#}");
    assert!(
        message.contains("refusing to reuse or replace"),
        "unexpected refusal: {message}"
    );
    Ok(())
}

#[test]
fn a_verified_receipt_resumes_without_a_request() -> Fallible<()> {
    let scratch = Scratch::new("verified")?;
    scratch.place(BODY)?;
    let receipt = ReceiptSpec::default().write(&scratch.root)?;

    let verified = attempt(&scratch, Some(&receipt))?.expect("a bound payload resumes");
    assert_eq!(verified.size_bytes, payload_len());
    assert_eq!(verified.content_sha256, body_sha());
    // The evidence names the receipt document, what it claimed, and what this
    // run measured — the three facts the decision rests on.
    assert_eq!(verified.evidence.prior_content_sha256, body_sha());
    assert_eq!(verified.evidence.rehashed_content_sha256, body_sha());
    assert_eq!(verified.evidence.prior_receipt_sha256.len(), 64);
    Ok(())
}

/// Each binding is load-bearing on its own. Breaking any one of them alone
/// must fail closed, or the binding it represents is decoration.
#[test]
fn breaking_any_single_binding_fails_closed() -> Fallible<()> {
    let cases: Vec<(&str, ReceiptSpec)> = vec![
        (
            "schema",
            ReceiptSpec {
                schema_version: "eew.scedc-corpus-plan.acquisition-receipt/0".to_owned(),
                ..ReceiptSpec::default()
            },
        ),
        (
            "tool",
            ReceiptSpec {
                tool: "eew-scedc-manifest/0.0.1".to_owned(),
                ..ReceiptSpec::default()
            },
        ),
        (
            "manifest hash",
            ReceiptSpec {
                manifest_sha256: "2".repeat(64),
                ..ReceiptSpec::default()
            },
        ),
        (
            "object key",
            ReceiptSpec {
                key: "continuous_waveforms/2017/2017_010/CIGSC__HNE___2017010.ms".to_owned(),
                ..ReceiptSpec::default()
            },
        ),
        (
            "expected size",
            ReceiptSpec {
                size: payload_len() + 1,
                ..ReceiptSpec::default()
            },
        ),
        (
            "stored path",
            ReceiptSpec {
                relative: "continuous_waveforms/elsewhere.ms".to_owned(),
                ..ReceiptSpec::default()
            },
        ),
        (
            "payload hash",
            ReceiptSpec {
                content_sha256: Some("3".repeat(64)),
                ..ReceiptSpec::default()
            },
        ),
        (
            "source terms",
            ReceiptSpec {
                terms: "some-other-grant/2020-01-01".to_owned(),
                ..ReceiptSpec::default()
            },
        ),
        (
            "completed status",
            ReceiptSpec {
                status: "failed".to_owned(),
                ..ReceiptSpec::default()
            },
        ),
        (
            "recorded hash present",
            ReceiptSpec {
                content_sha256: None,
                ..ReceiptSpec::default()
            },
        ),
    ];

    for (binding, spec) in cases {
        let scratch = Scratch::new(&format!("binding-{}", binding.replace(' ', "-")))?;
        // The correct bytes are present. Only the receipt's binding is wrong,
        // so a rule that checked bytes alone would happily accept every case.
        scratch.place(BODY)?;
        let receipt = spec.write(&scratch.root)?;
        let outcome = attempt(&scratch, Some(&receipt));
        assert!(
            outcome.is_err(),
            "a receipt with a broken {binding} binding must fail closed"
        );
    }
    Ok(())
}

/// A receipt that names an object twice leaves the choice of which record to
/// trust to map ordering, which is not a decision this program should make.
#[test]
fn a_receipt_that_repeats_an_object_is_refused() -> Fallible<()> {
    let scratch = Scratch::new("duplicate")?;
    scratch.place(BODY)?;
    let document = format!(
        r#"{{
  "schema_version": "{schema}",
  "manifest_sha256": "{MANIFEST_SHA}",
  "acquisition_tool": "{TOOL}",
  "objects": [
    {{
      "key": "{KEY}", "status": "retrieved", "expected_size_bytes": {size},
      "content_sha256": "{hash}", "storage_relative_path": "{RELATIVE}",
      "source_terms_id": "{terms}", "evidence_population": "{population}",
      "storage_namespace": "{namespace}"
    }},
    {{
      "key": "{KEY}", "status": "retrieved", "expected_size_bytes": {size},
      "content_sha256": "{other}", "storage_relative_path": "{RELATIVE}",
      "source_terms_id": "{terms}", "evidence_population": "{population}",
      "storage_namespace": "{namespace}"
    }}
  ]
}}
"#,
        schema = super::ACQUISITION_RECEIPT_SCHEMA,
        size = BODY.len(),
        hash = body_sha(),
        other = "4".repeat(64),
        terms = super::SCEDC_TERMS_ID,
        population = super::EVIDENCE_POPULATION,
        namespace = super::STORAGE_NAMESPACE,
    );
    let path = scratch.root.join("duplicate-receipt.json");
    fs::write(&path, document)?;

    let error = attempt(&scratch, Some(&path)).expect_err("a repeated key must be refused");
    assert!(format!("{error:#}").contains("more than once"));
    Ok(())
}

/// A receipt that says nothing about this object is not permission to reuse it.
#[test]
fn a_receipt_without_this_object_fails_closed() -> Fallible<()> {
    let scratch = Scratch::new("absent-record")?;
    scratch.place(BODY)?;
    let receipt = ReceiptSpec {
        key: "continuous_waveforms/2017/2017_010/CIPASC_HHZ01_2017010.ms".to_owned(),
        relative: "continuous_waveforms/CIPASC_HHZ01_2017010.ms".to_owned(),
        ..ReceiptSpec::default()
    }
    .write(&scratch.root)?;

    let error = attempt(&scratch, Some(&receipt)).expect_err("an unrelated record proves nothing");
    assert!(format!("{error:#}").contains("does not record a completed acquisition"));
    Ok(())
}
