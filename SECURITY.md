# Security Policy

This repository is an experimental R0 research workspace. It has no public alert
service, production provider connection, credential, signing key, or automated
protective action. A successful local doctor report is not a security
certification.

## Reporting a vulnerability

When the repository is hosted on a platform with private security advisories, use
that private channel. Otherwise contact the current maintainers through a private
channel listed by the repository host before opening a public issue. Do not attach
credentials, restricted waveform data, raw capture objects, or exploitable
payloads to a public report.

Include affected commit, platform, minimal reproduction, impact, and whether the
issue can corrupt or suppress capture evidence. Maintainers should preserve the
report and affected immutable evidence, classify exposure, issue a corrective
release or rollback, and publish an incident record when disclosure is safe.

## Groundwork security controls

- unsafe Rust is forbidden;
- inputs and metadata headers have fixed size limits;
- queues and payloads are bounded;
- capture identities and objects use SHA-256;
- immutable writes refuse replacement;
- temporary and orphaned objects fail verification;
- strict TOML rejects unknown fields and real-provider enablement;
- paths inside the Git worktree are rejected for capture data;
- raw payloads are excluded from normal tracing;
- dependencies are locked and checked by `cargo deny`;
- CI requires no repository secret for pull-request validation.

These controls do not authenticate a provider, prove crash durability on every
filesystem, or validate seismological evidence. The provider, distribution,
signing, and operational threat models remain future gated work.

The opt-in Iteration 0 provider-audit probe is a separately bounded evidence
tool. Its plaintext public-data connection is unauthenticated, its header and
INFO inputs are size bounded, and opaque payloads are hashed in memory and
discarded. It is not approved for production ingestion or raw retention. The
production network boundary remains blocked on the threat model, trusted
transport, provider terms, and SEC-001 fuzz evidence.

The separately registered inventory-only probe uses the same unauthenticated
transport limitation but is constrained to one INFO request. It rejects
oversized or malformed framing before retaining structured inventory, discards
the original INFO JSON, sends no data-phase command, and is covered by a local
loopback mock. Those controls do not authenticate the provider or authorize
production ingestion.

## Supported versions

Only the current main branch and the latest released groundwork revision, if any,
receive security fixes. No stable public API or warning-service support promise
exists yet. Format-1 readers must nevertheless be retained for compatibility.
