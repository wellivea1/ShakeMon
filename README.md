# Experimental EEW Groundwork

This repository contains a Rust implementation foundation and a minimal,
auditable synthetic raw-transport capture path for an experimental open-source
earthquake early warning research program.

There is no earthquake detector, phase picker, associator, source or magnitude
estimator, ground-motion model, alert policy, public feed, or user interface.
Nothing here provides earthquake warnings or is qualified for safety decisions.
The authorized release stage is **R0 - offline research** for project researchers
and research operators.
Use official native alerts as the primary source where available.

The implemented path is deliberately non-scientific:

```text
committed synthetic bytes
-> validated RawTransportRecord
-> bounded in-process channel
-> immutable versioned chunk
-> versioned manifest and SHA-256 integrity
-> read-back byte verification
-> versioned JSON result
```

Its results are synthetic/fault-injection or component-only evidence. They
establish software groundwork, not accuracy, warning time, provider latency,
availability, or operational qualification.

## Workspace

- `crates/eew-domain` contains validated identity, time, evidence, version, and
  record invariants without filesystem, network, or Tokio coupling.
- `crates/eew-capture` implements the version-1 opaque envelope, immutable
  writes, manifests, hashes, and read-back verification.
- `crates/eew-core` owns strict configuration, injected clocks, bounded
  orchestration, fixture execution, local doctor checks, and health state.
- `apps/eewd` is a provider-disabled groundwork daemon with a safe dry-run mode.
- `apps/eewctl` validates configuration and exercises local fixture capture and
  verification.
- `xtask` provides cross-platform formatting, lint, test, documentation,
  dependency-policy, and CI commands.
- `fuzz` contains a separate locked cargo-fuzz package and synthetic parser
  corpus; ordinary CI also runs its deterministic stable smoke harness.

The initial deployment shape is a single-host modular monolith. Its current
capture queue has explicit backpressure, a 256 MiB payload-slot admission
ceiling, two async executor threads, and one serial persistence consumer. These
are software safety bounds, not throughput, latency, or operational capacity
claims. There is no broker, database cluster, microservice topology, plugin
framework, or production provider adapter.

## Quick start

The workspace uses Rust 2024 and pins Rust 1.97.0.

```text
cargo build --workspace
cargo run -p eewctl -- config validate
cargo run -p eewctl -- doctor --json
cargo run -p eewctl -- fixture capture --json
cargo run -p eewctl -- fixture verify --json
cargo run -p eewd -- --dry-run
```

The example configuration keeps real-provider connections disabled and resolves
capture storage through the platform data directory. Repeating the same fixture
capture in one directory fails explicitly as a duplicate and does not overwrite
the immutable first record.

After installing `cargo-nextest`, `cargo-deny`, `typos-cli`, `taplo-cli`, and
`actionlint`, run the complete stable local gate with:

```text
cargo xtask ci
```

The underlying Rust checks are:

```text
cargo fmt --all -- --check
cargo check --workspace --all-targets --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo check --manifest-path fuzz/Cargo.toml --all-targets --locked
cargo clippy --manifest-path fuzz/Cargo.toml --all-targets --locked -- -D warnings
cargo nextest run --workspace --all-features --profile ci
cargo test --workspace --doc
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
cargo deny check
cargo deny --manifest-path fuzz/Cargo.toml check
cargo xtask fuzz smoke
```

Default tests are deterministic, use no external network service, and do not
contain provider-derived waveform data or credentials.

The optional sanitizer targets require cargo-fuzz 0.13.2, the pinned
`nightly-2026-08-11` toolchain, and an AddressSanitizer-capable host:

```text
cargo +nightly-2026-08-11 fuzz run provider_audit -- -runs=100000 -max_len=524292 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run inventory_text -- -runs=100000 -max_len=262144 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run http_response -- -runs=100000 -max_len=262144 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run capture_envelope -- -runs=100000 -max_len=262144 -timeout=5 -rss_limit_mb=1024
cargo +nightly-2026-08-11 fuzz run capture_manifest -- -runs=100000 -max_len=262144 -timeout=5 -rss_limit_mb=1024
```

These exercise only the bounded audit framing/INFO parser, FDSN channel-text
metadata parser, narrow HTTP/1.1 response framing parser, and format-1 capture
envelope/manifest readers. They do not connect to a provider, parse waveform
samples, accept external capture, or authorize production ingestion.

## Licensing and publication state

The project has not selected its final clean-room permissive or integrated
copyleft strategy. No repository license has been invented, packages are marked
non-publishable, and distribution remains blocked pending the licensing,
provenance, provider-rights, and legal decisions required for a public release.
