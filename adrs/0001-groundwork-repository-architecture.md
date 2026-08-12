# ADR-0001 — Groundwork repository and capture-path architecture

- Status: accepted
- Date: 2026-08-12
- Decision owners: initial maintainers
- Related iteration/gates/risks: Iteration 0 standing capture, evidence, security, and documentation lanes; DP-1, DP-5, DP-14 groundwork; R5, R6, R7, R8, R12, R15
- Supersedes: none
- Partially superseded by:
  [`ADR-0002`](0002-iteration-0-provider-audit-boundary.md), which permits only a
  bounded, opt-in Iteration 0 audit instrument while retaining the production
  provider-ingestion deferral

## Context

The repository contains an Iteration 0 planning baseline but no implementation. The
current Iteration 0 exit work—charter, license strategy, provider/region audit,
threat model, and workload profile—remains incomplete. A bounded implementation
foundation is nevertheless useful in the plan's standing capture, evidence,
security, and documentation lanes, provided it does not connect to a provider or
start future scientific work.

This decision covers a synthetic, non-scientific path only:

```text
synthetic fixture bytes
→ validated transport record
→ bounded in-process channel
→ immutable capture chunk and manifest
→ read-back integrity verification
```

Its results have synthetic/fault-injection or component-only evidence class. They
do not close the live-capture Iteration 0.5 deliverables, establish an EEW latency
claim, or qualify any earthquake-warning capability.

The project license strategy remains unresolved. The implementation must not
silently choose between the permissive clean-room and integrated-copyleft options.

## Decision drivers

- Scientific effect: preserve byte-exact future inputs without introducing any
  waveform or earthquake interpretation.
- Critical-path latency: establish a non-blocking, bounded handoff; persistence
  backpressure must be explicit rather than silently delaying or dropping input.
- Reliability/failure containment: make corruption, duplication, incomplete
  writes, storage errors, channel closure, and shutdown observable and testable.
- Determinism/replay: separate UTC boundary time from monotonic process time and
  inject clocks in deterministic tests.
- Licensing/data/patent/FTO: use only narrowly scoped, permissively licensed
  dependencies while the repository license and provider rights remain blockers.
- Security/privacy: forbid unsafe Rust, reject unbounded inputs and queues, avoid
  payload logging, and keep credentials and live data out of the repository.
- Operational cost and staffing: use a small modular monolith and native files;
  do not add a broker, database, container platform, or service fleet.
- Migration/compatibility: version the initial envelope and manifest and retain
  readers for every released format.

## Options considered

### Option A — One application crate

Put domain types, persistence, orchestration, and both binaries in one crate.

This has the smallest initial file count, but it makes filesystem and Tokio
coupling easy to introduce into domain invariants. It also makes format readers
harder to retain independently of application behavior. Rejected because the
three concrete boundaries in this milestone are already distinct and testable.

### Option B — Small Rust workspace and modular monolith

Use three libraries, two applications, and one cross-platform task runner:

- `eew-domain`: dependency-light validated identities, time types, record
  metadata, evidence class, hashes, and versions; no I/O or Tokio;
- `eew-capture`: capture-envelope encoding, immutable filesystem persistence,
  manifests, read-back, integrity verification, and narrow failure-injection
  seams;
- `eew-core`: typed configuration, injected clocks, bounded pipeline
  orchestration, and health reporting;
- `eewd`: experimental background daemon with dry-run support;
- `eewctl`: local configuration, doctor, and synthetic-fixture diagnostics;
- `xtask`: the authoritative cross-platform quality-command interface.

This adds a small amount of workspace wiring while keeping boundaries enforceable
through dependencies. Selected.

### Option C — Brokered services or a generic plugin framework

Separate capture, validation, health, and future science behind a broker or
plugin interfaces. This creates deployment, ordering, compatibility, and failure
states with no measured scaling or trust need. Rejected for this milestone.

### Option D — Python-first capture prototype

Implement the fixture and persistence path in Python. This is fast to prototype,
but it would put the first authoritative format implementation outside the
selected production language and would not establish the intended compile-time
time/identity boundaries. Rejected. Python remains for future research, training,
calibration, and offline evaluation only, with a locked environment when code is
introduced.

## Decision

### Language, workspace, and deployment

The production path uses Rust 2024, pinned to Rust 1.97.0 with a minimum supported
Rust version of 1.97. The choice follows the canonical architecture: memory-safe
native parsing and buffers, strong domain types, bounded concurrency, practical
cross-platform binaries, and a supply-chain/fuzzing ecosystem. It is not a claim
that language choice improves EEW warning time.

The initial deployment is one modular-monolith process. Crates express build-time
boundaries, not network services. No broker, database, plugin system, FFI crate,
provider client, or scientific-stage placeholder is created.

### Async and CPU/blocking boundary

Tokio is used only in `eew-core` and applications for orchestration, bounded
channels, shutdown, and process signals. Filesystem writes and SHA-256 work are
blocking and therefore run through a bounded Tokio handoff followed by
`spawn_blocking`. Future CPU-intensive deterministic scientific work must use a
separately measured bounded worker pool or equivalent execution boundary; it must
not run on an async executor thread. That future pool is intentionally not
implemented now.

### Time and ordering

UTC timestamps, server-receipt timestamps, monotonic process timestamps,
durations, and data age are distinct Rust types. UTC values describe external
boundaries. Monotonic values establish within-process ordering and duration.
There is no API that subtracts a monotonic timestamp from a UTC timestamp.

A `Clock` trait is owned by orchestration. Production uses system UTC plus an
`Instant`-based monotonic origin. Tests and the synthetic fixture use a manual
clock; no wall-clock sleep establishes ordering.

Record identity is the exact tuple of provider, endpoint, transport session,
original source identifier, and sequence. Canonical source identity is retained
separately and never overwrites the original. A repeated identity is rejected as
an explicit duplicate even when bytes match; different bytes for the same
identity are an identity conflict.

The one in-process work queue is bounded by strict configuration. Submission uses
`try_send`: full means an explicit backpressure error, closed means an explicit
channel-closed error, and no record is silently dropped. Graceful shutdown queues
a control message after accepted work and drains that work before returning.

### Errors and diagnostics

Libraries return typed, categorized errors. Applications may add context only at
process/command boundaries and must return failure exit codes. Errors are never
logged and converted to apparent success. Production paths do not use `unwrap`,
`expect`, `panic`, `todo`, or `unimplemented`.

Structured tracing carries component, provider, endpoint, session, source,
sequence, format version, chunk identifier, and error category where applicable.
Raw payload bytes are not logged. Health output is versioned and states that local
software health is not scientific or operational qualification.

### Unsafe code

Unsafe Rust is forbidden across the workspace. A future FFI integration requires
a dedicated ADR, crate boundary, reviewed safety invariants, and independent
conformance/fuzz evidence. No empty FFI crate is created.

### Configuration and secrets

TOML configuration is typed, rejects unknown fields, reports field-specific
validation errors, and uses a platform data-directory strategy or an explicit
absolute path. Capture paths inside the Git worktree are rejected. Queue and
payload limits are conservative and bounded. Real-provider access is represented
only by a disabled flag; enabling it is rejected because no provider adapter is
authorized.

Examples contain no credentials. Future secrets must come from environment or a
dedicated secret provider, never committed TOML. The repository ignores local
environment files, capture objects, logs, and temporary chunks without broadly
ignoring source or report directories.

### Initial capture schema and immutability

Capture format 1 consists of a small length-delimited binary envelope containing:

- a fixed magic value and explicit format version;
- bounded canonical JSON metadata;
- the exact original payload bytes;
- validated record identity and separate UTC/monotonic arrival values;
- evidence class, payload length, and SHA-256 payload hash.

A versioned canonical JSON manifest names a content-addressed chunk, repeats the
record and payload integrity values, and records sizes. The chunk identifier is
the SHA-256 hash of the complete envelope. The manifest hash is calculated and
reported during verification.

Writes use a temporary file in the destination directory, flush and synchronize
it, then persist without replacing an existing destination where the platform and
filesystem support that guarantee. The manifest is finalized only after its chunk.
Temporary files, orphan chunks, missing objects, hash mismatches, malformed
lengths, unsupported versions, and corrupt JSON are explicit verification errors.

This is not miniSEED, a decision ledger, or a public protocol. Readers for format
1 must remain available after any later writer version ships. A format change
requires a new ADR or compatibility note, old-reader/new-writer and
new-reader/old-writer tests as applicable, and migration that never rewrites
immutable objects in place.

### Licensing status

No repository license is selected by this ADR. Workspace packages are private and
not publishable, and no license field is invented. Dependency policy permits only
reviewed permissive dependencies needed by this slice. `cargo deny` is supporting
evidence, not legal review. R7 remains open and distribution remains blocked until
the Iteration 0 license strategy and provenance inventory are accepted.

### Intentionally deferred

The following are intentionally absent: live provider access, SeedLink, miniSEED,
waveform/sample parsing, scientific algorithms, a decision ledger/replay engine,
external messages, public APIs, alerts, user interfaces, Python packages,
containers, brokers, microservices, databases, and generic extension systems.

## Consequences

### Positive

- Domain, storage, and orchestration failures can be tested independently.
- The synthetic path exercises useful immutable capture behavior without using
  restricted or provider-derived data.
- Strong types prevent accidental UTC/monotonic arithmetic.
- Explicit backpressure and shutdown semantics establish safe defaults.
- Version 1 has enough information for future compatibility tests without
  prebuilding future scientific schemas.

### Negative

- Multiple small crates increase build metadata and documentation work.
- Native filesystem durability cannot be identical across every filesystem.
- A single-record-per-chunk fixture format is intentionally inefficient for live
  capture and will require a compatible multi-record successor after measurements.
- SHA-256 and JSON add modest overhead that has not been benchmarked at live load.

### Unknown/residual risk

- The project license and contributor terms remain unresolved.
- Provider capture, retention, and redistribution rights remain unknown.
- Atomic rename/no-replace and directory durability vary on FAT, network,
  virtualized, and some removable filesystems; successful local tests do not prove
  crash consistency on another storage stack.
- No measured capture rate, transport latency, workload, or 24-hour stability
  evidence exists.
- Format 1 has property and integration tests, but parser fuzzing remains a
  standing security follow-up before untrusted live input.

## Validation and rollback

- Registered benchmark/gate: groundwork engineering checks only, with evidence
  class synthetic/fault-injection or component-only.
- Success criterion: formatting, compilation, Clippy, deterministic unit/property/
  integration tests, doctests, documentation, dependency policy, and repository
  document checks pass on the pinned toolchain; Linux, Windows, and macOS CI are
  configured; the fixture round trip preserves bytes exactly and every documented
  failure is explicit.
- Failure/rollback trigger: silent overwrite/drop, unbounded queue, async executor
  blocking, time-domain mixing, unreadable format-1 output, unresolved dependency
  rights, or inability to produce deterministic canonical fixture results.
- Compatibility plan: stop the writer on a trigger, retain the format-1 reader and
  all immutable test objects, correct behavior under a new implementation or
  format version, and never rewrite existing capture in place.

## Provenance

- `AGENTS.md`
- `docs/01-direction-and-architecture.md`
- `docs/02-evaluation-goals.md`
- `docs/03-iterative-build-plan.md`
- `docs/05-licensing-and-governance.md`
- Rust language and Cargo documentation for the pinned toolchain
- SHA-256 as standardized by NIST FIPS 180-4

No provider data, external implementation code, model, scientific coefficient, or
patent-relevant scientific method is used by this decision.
