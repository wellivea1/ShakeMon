# Experimental EEW Groundwork

This repository now contains a maintainable implementation foundation and a
minimal, auditable **synthetic raw-transport capture path** for an experimental
open-source earthquake early warning research program.

There is no earthquake detector, phase picker, associator, source or magnitude
estimator, ground-motion model, alert policy, public feed, or user interface.
Nothing here provides earthquake warnings or is qualified for safety decisions.
Official native alerts remain the appropriate primary source where available.

The implemented vertical slice is deliberately non-scientific:

```text
committed synthetic bytes
→ validated RawTransportRecord
→ bounded in-process channel
→ immutable versioned chunk
→ versioned manifest and SHA-256 integrity
→ read-back byte verification
→ versioned JSON result
```

Results from this path are synthetic/fault-injection or component-only evidence.
They establish software groundwork, not accuracy, warning time, provider latency,
availability, or operational qualification.

## Workspace

- `crates/eew-domain`: validated identity, time, evidence, version, and record
  invariants without I/O or Tokio;
- `crates/eew-capture`: version-1 envelope, immutable writes, manifests, hashes,
  and verification;
- `crates/eew-core`: strict configuration, injected clocks, bounded orchestration,
  fixture execution, doctor checks, and health;
- `apps/eewd`: background groundwork daemon with a safe dry-run mode;
- `apps/eewctl`: local configuration, doctor, fixture capture, and verification;
- `xtask`: authoritative cross-platform quality commands.

See [repository layout](docs/implementation/repository-layout.md) and
[ADR-0001](adrs/0001-groundwork-repository-architecture.md) for exact boundaries.

## Quick start

The workspace pins Rust 1.97.0 and uses the Rust 2024 edition.

```text
cargo build --workspace
cargo run -p eewctl -- config validate
cargo run -p eewctl -- doctor --json
cargo run -p eewctl -- fixture capture --json
cargo run -p eewctl -- fixture verify --json
cargo run -p eewd -- --dry-run
```

The example configuration resolves capture storage through the platform data
directory and keeps real-provider connections disabled. A repeated fixture capture
in the same directory fails explicitly as a duplicate; it never overwrites the
first immutable record.

Run the complete local gate after installing the pinned quality tools documented
in [DEVELOPMENT.md](DEVELOPMENT.md):

```text
cargo xtask ci
```

## Project contracts

- [Agent and evidence rules](AGENTS.md)
- [Current status](docs/STATUS.md)
- [Canonical planning documents](docs/README.md)
- [Development and quality gates](DEVELOPMENT.md)
- [Contribution requirements](CONTRIBUTING.md)
- [Security policy](SECURITY.md)
- [Capture format 1](docs/implementation/capture-format-v1.md)
- [Configuration contract](docs/implementation/configuration.md)
- [CI and required checks](docs/implementation/ci-and-branch-protection.md)

`FULL_PLAN.md` is generated and non-canonical. Do not edit it directly.

## Licensing state

The project has not selected the permissive-clean-core or integrated-copyleft
strategy. No repository license is invented by this groundwork milestone, and
workspace packages are not publishable. Distribution remains blocked pending the
Iteration 0 licensing/provenance decision and appropriate legal review.
