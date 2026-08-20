//! Redacted diagnostics: what may leave this machine, and what may not.
//!
//! A diagnostic bundle exists to be sent to someone else. That is the whole
//! point of it, and it is why the redaction is done here rather than left to
//! whoever exports one: by the time a user is deciding whether to attach a file
//! to a bug report, they have no way to audit what is inside it.
//!
//! What is excluded is excluded by construction. This module never sees a
//! waveform sample or a line of StationXML, and the one thing it does see that
//! could carry a name — a filesystem path — is reduced to its extension and its
//! size before it is recorded.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{historical::ReferenceKind, service::BackendService};

/// The bundle's schema version.
pub const DIAGNOSTIC_BUNDLE_SCHEMA: &str = "eew.diagnostic-bundle/1";

/// What a referenced file was, without saying where it was or what it held.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RedactedFile {
    pub kind: ReferenceKind,
    /// The file's extension, or `none` when it had none.
    ///
    /// Enough to tell a miniSEED object from a StationXML document, which is
    /// the question a diagnostic answers. The name is not, because station
    /// codes, campaign names, and people's names all end up in filenames.
    pub extension: String,
    pub size_bytes: u64,
    /// The digest the session named. Already public in the descriptor, and it
    /// is what makes a report reproducible against the same material.
    pub sha256: String,
}

/// A bundle safe to attach to a report.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticBundle {
    pub schema_version: String,
    /// Which backend produced it.
    pub service_instance_id: String,
    pub stream_epoch: String,
    /// Where the journal had reached.
    pub sequence: u64,
    pub earliest_retained_sequence: u64,
    pub mode: String,
    pub replay_position_ns: u64,
    pub clock_state: String,
    /// How many products of each kind the store held.
    pub product_counts: Vec<(String, usize)>,
    /// The open session, without its paths.
    pub session: Option<RedactedSession>,
    /// What this build is.
    pub component: String,
    pub version: String,
    pub commit_sha: String,
    pub target: String,
    /// Stated on the bundle itself, so a reader of the file knows.
    pub redaction: &'static str,
}

/// The open session as a diagnostic may describe it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RedactedSession {
    pub session_id: String,
    pub evidence_class: String,
    pub provider: String,
    pub endpoint: String,
    pub start_unix_nanos: i64,
    pub end_exclusive_unix_nanos: i64,
    pub channel_count: usize,
    pub files: Vec<RedactedFile>,
    pub records_read: usize,
    pub records_refused: usize,
    /// Why records were refused, by reason.
    ///
    /// The reasons are this project's own error text, not provider content.
    pub refusal_reasons: Vec<(String, usize)>,
}

/// What this bundle promises about itself.
pub const REDACTION_STATEMENT: &str = "no waveform samples, no station metadata, no credentials, \
     no user names, no filesystem paths";

/// Builds a redacted bundle from the backend's current state.
#[must_use]
pub fn bundle(service: &BackendService) -> DiagnosticBundle {
    let journal = service.store().journal();
    let clock = service.clock();

    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for product in service.store().products() {
        *counts
            .entry(format!("{:?}", product.product_kind))
            .or_default() += 1;
    }

    let session = service.session().map(|open| {
        let descriptor = open.verified.descriptor();
        RedactedSession {
            session_id: descriptor.session_id.clone(),
            evidence_class: descriptor.evidence_class.clone(),
            provider: descriptor.provider.clone(),
            endpoint: descriptor.endpoint.clone(),
            start_unix_nanos: descriptor.start_unix_nanos,
            end_exclusive_unix_nanos: descriptor.end_exclusive_unix_nanos,
            // The count, not the names. A channel list is a station list, and a
            // station list is a statement about where someone is working.
            channel_count: descriptor.channels.len(),
            files: open
                .verified
                .files()
                .iter()
                .map(|file| RedactedFile {
                    kind: file.reference.kind,
                    extension: extension_of(&file.reference.path),
                    size_bytes: file.size_bytes,
                    sha256: file.reference.sha256.clone(),
                })
                .collect(),
            records_read: open.archive.records_read(),
            records_refused: open.archive.refused_count(),
            refusal_reasons: open
                .archive
                .refused()
                .iter()
                .map(|(reason, count)| (reason.clone(), *count))
                .collect(),
        }
    });

    let build = &service.producer().build;
    DiagnosticBundle {
        schema_version: DIAGNOSTIC_BUNDLE_SCHEMA.to_owned(),
        service_instance_id: service.service_instance_id().as_str().to_owned(),
        stream_epoch: journal.stream_epoch().as_str().to_owned(),
        sequence: service.sequence().get(),
        earliest_retained_sequence: journal.earliest_retained_sequence().get(),
        mode: format!("{:?}", service.mode()),
        replay_position_ns: service.position_ns(),
        clock_state: format!("{:?}", clock.state),
        product_counts: counts.into_iter().collect(),
        session,
        component: service.producer().component.clone(),
        version: build.version.clone(),
        commit_sha: build.commit_sha.clone(),
        target: build.target.clone(),
        redaction: REDACTION_STATEMENT,
    }
}

/// A path's extension, and nothing else about it.
fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map_or_else(|| "none".to_owned(), str::to_ascii_lowercase)
}

#[cfg(test)]
mod tests {
    use super::{DIAGNOSTIC_BUNDLE_SCHEMA, REDACTION_STATEMENT, bundle, extension_of};
    use crate::test_support::{limits, origin, producer};
    use std::path::Path;

    #[test]
    fn a_path_reduces_to_its_extension() {
        // The name is where station codes, campaign names, and people's names
        // end up. The extension answers the only question a diagnostic asks of
        // a path, which is what kind of file it was.
        assert_eq!(
            extension_of(Path::new("/home/anna/field-work/CI.PASC.2017.ms")),
            "ms"
        );
        assert_eq!(extension_of(Path::new("C:/Users/anna/station.XML")), "xml");
        assert_eq!(extension_of(Path::new("receipt")), "none");
    }

    #[test]
    fn a_bundle_from_the_demo_carries_state_and_no_secrets() {
        let mut service = crate::BackendService::new(
            "service.demo",
            "epoch.demo",
            producer(),
            origin(),
            limits(),
        )
        .expect("the service opens");
        service.advance_to(crate::DURATION_NS).expect("advanced");

        let bundle = bundle(&service);
        assert_eq!(bundle.schema_version, DIAGNOSTIC_BUNDLE_SCHEMA);
        assert_eq!(bundle.redaction, REDACTION_STATEMENT);
        assert!(bundle.sequence > 0, "the demo published something");
        assert!(
            !bundle.product_counts.is_empty(),
            "the counts are what makes a bundle useful"
        );
        // No session is open, and the bundle says so rather than omitting the
        // field: absent and empty are different answers.
        assert!(bundle.session.is_none());

        // The whole bundle, rendered, contains nothing that could identify a
        // machine or a person. This is the assertion that matters: everything
        // above is about what is present, and this is about what is not.
        let rendered = serde_json::to_string(&bundle).expect("serializable");
        for forbidden in ["C:\\\\Users", "/home/", "/Users/", "password", "token"] {
            assert!(
                !rendered.contains(forbidden),
                "a diagnostic bundle must not contain {forbidden}"
            );
        }
    }
}
