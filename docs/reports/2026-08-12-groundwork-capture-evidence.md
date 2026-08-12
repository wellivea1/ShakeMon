# Groundwork implementation and synthetic capture evidence

## Identity and claim boundary

- Date: 2026-08-12
- Implementation commit: `cb3f7201ff06`
- Candidate lineage: none
- Region/provider/station inventory: none
- Evidence class: synthetic/fault-injection and component-only
- Machine-readable evidence: [`2026-08-12-groundwork-capture-evidence.json`](2026-08-12-groundwork-capture-evidence.json)

This report closes only the bounded repository-groundwork milestone. It does not
close Iteration 0, Iteration 0.5, or any scientific, latency, availability, or
public-candidate gate. No earthquake detector or warning capability exists.

## Delivered boundary

The Rust 2024 modular monolith now contains dependency-light domain invariants,
version-1 opaque capture and manifest handling, typed configuration, injected
UTC/monotonic clocks, one explicitly bounded queue, blocking-work isolation,
health diagnostics, a provider-disabled daemon, a diagnostic CLI, and a
cross-platform task runner. The committed synthetic fixture travels through:

```text
fixture bytes -> validated record -> bounded channel -> immutable chunk
              -> versioned manifest -> read-back integrity -> versioned JSON
```

The crate and process decisions are accepted in
[`ADR-0001`](../../adrs/0001-groundwork-repository-architecture.md). The capture
wire/storage contract is documented in
[`capture-format-v1.md`](../implementation/capture-format-v1.md).

## Canonical gate verdicts

| Gate | Class | Verdict | Reason |
|---|---|---|---|
| DP-1 complete stream identity | E | insufficient evidence | Synthetic identifiers are validated and byte-exact, but no live inventory or metadata-epoch processing exists. |
| DP-5 duplicate handling | E | insufficient evidence | Sequential record duplicates and identity conflicts fail explicitly, but no packet/sample-processing path exists. |
| DP-14 canonical replay | E | insufficient evidence | Repeated fixture runs produce equivalent canonical results, but there is no canonical decision ledger. |
| Scientific R/S and public-candidate C gates | R/S/C | not run | Scientific processing, provider exposure, and public operation are explicitly out of scope. |

The component checks below pass their registered milestone expectations, but a
weaker evidence class does not satisfy the canonical gates above.

## Quality-gate results

The following were run on Windows x86-64 with Rust 1.97.0. `cargo xtask ci` was
also run from a fresh clone of `cb3f7201ff06`; the clone had no tracked changes
afterward.

| Command | Result | Observed detail |
|---|---|---|
| `cargo fmt --all -- --check` | pass | All workspace Rust formatting was current. |
| `cargo check --workspace --all-targets --all-features` | pass | All targets and features compiled without warnings. |
| `cargo clippy --workspace --all-targets --all-features -- -D warnings` | pass | Workspace lint policy passed. |
| `cargo nextest run --workspace --all-features --profile ci` | pass | 32 passed, 0 failed, 0 skipped. |
| `cargo test --workspace --doc` | pass | The UTC/monotonic compile-fail boundary passed. |
| `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps` | pass | Workspace documentation built without warnings. |
| `cargo deny check` | pass with warnings | Advisories, bans, licenses, and sources passed; duplicate `syn` and `winnow` versions remain visible warnings. |
| `python tools/check_docs.py` | pass | Local links and generated-plan freshness passed. |
| `uv sync --locked` | pass | Locked repository-tool environment resolved. |
| `uv run ruff format --check .` | pass | Four Python files were formatted. |
| `uv run ruff check .` | pass | No Ruff findings. |
| `uv run mypy --strict tools` | pass | Four maintained source files passed strict typing. |
| `uv run pytest` | pass | Four repository-tool tests passed. |
| `typos --format brief` | pass | No spelling findings. |
| pinned `markdownlint-cli2` command | pass | No Markdown findings. |
| `actionlint` | pass | The GitHub Actions workflow passed static validation. |
| `taplo format --check --diff` | pass | TOML was valid and formatted. |
| `cargo xtask ci` | pass | Passed from the implementation tree and a fresh clone. |
| `cargo llvm-cov nextest --workspace --all-features --profile ci --lcov --output-path target/coverage/lcov.info` | pass | 32 tests passed and a 100,894-byte LCOV artifact was produced; no percentage is treated as scientific evidence. |

The GitHub-hosted Linux, Windows, and macOS matrix was configured and statically
validated, but it was **not run** remotely in this session. Cross-platform runtime
success therefore remains unobserved until the first GitHub Actions run.

## User-facing acceptance results

- `eewctl config validate --json`: pass, schema
  `eewctl.config.validate/1`, provider connections disabled.
- `eewctl doctor --json`: pass, schema `eewctl.doctor/1`; all six local checks
  passed while `scientifically_qualified` and `warning_capability` stayed false.
- `eewctl fixture capture --json`: pass, schema
  `eewctl.fixture.capture/1`, 191 synthetic bytes persisted.
- `eewctl fixture verify --json`: pass, one manifest verified and one exact fixture
  payload matched.
- Repeated capture: expected failure, process exit 1 with an explicit duplicate
  record-identity error; verification afterward still passed.
- `eewd --dry-run`: pass, process exit 0 with structured startup and shutdown
  records, no provider connection, and zero accepted/captured records.

Stable fixture outputs:

| Field | Value |
|---|---|
| Record ID | `a70cad52ec544bb1f1b3a3a9eec264f9b852bd965c37046c6e313dfcaa84227f` |
| Chunk ID | `1a1841b07e3ef411bcc646302c32f283b7a5cc9c61315fa8c39af3d305d9549f` |
| Payload SHA-256 | `4bee63f36e7b579dc86f7f2d411bc07ee5b312323df820c720c848bfe28a10c5` |
| Manifest SHA-256 | `7be924cd04f261553c1d3ada54f8694b111b6c31ed151c0dc7f1c35b09e203f6` |
| Payload byte equality | true |

## Tests and failure behavior

Unit, property, integration, and compile-fail tests cover:

- exact identifier retention, invalid identity/sequence/UTC boundaries, strict
  version parsing, and incompatible clock-domain arithmetic;
- arbitrary non-empty payload round trips, exact binary preservation, malformed
  lengths, unsupported format versions, and payload/chunk hash mismatch;
- strict configuration, unknown fields, disabled providers, bounded limits, and
  rejection of repository-local capture paths;
- no-replace writes, path traversal, corrupt chunks, corrupt manifests, missing or
  orphan objects, temporary incomplete writes, sequential duplicate identity,
  conflicting bytes, and simulated storage failure;
- explicit full-channel backpressure, channel closure, zero-capacity rejection,
  response errors, and graceful draining of work in flight without wall-clock
  sleeps;
- equivalent canonical fixture results in independent temporary directories.

Property tests are the current parser evidence for trusted synthetic writer output.
[`SEC-001`](../implementation/fuzzing.md) requires fuzzing before any untrusted
transport or externally supplied capture is accepted.

## Dependencies and provenance

All versions are locked in `Cargo.lock`; `cargo deny` passed the reviewed license,
advisory, ban, and source policies.

| Dependency family | Purpose |
|---|---|
| `serde`, `serde_json`, `toml` | Strict typed configuration and versioned canonical metadata/JSON output. |
| `sha2`, `hex` | SHA-256 integrity and content-addressed identifiers. |
| `tempfile` | Same-directory temporary writes, no-clobber finalization, and isolated tests. |
| `thiserror`, `anyhow` | Typed library errors and application-boundary context. |
| `tokio` | Bounded in-process queue, application runtime, shutdown, and blocking-work handoff. |
| `tracing`, `tracing-subscriber` | Structured non-payload daemon and capture diagnostics. |
| `clap` | Typed cross-platform command-line parsing. |
| `proptest` | Test-only arbitrary payload preservation checks. |
| Ruff, mypy, pytest | Locked development-only gates for repository documentation tools. |

No provider SDK, waveform decoder, scientific model, database, broker, FFI, or
runtime Python dependency was introduced. No credentials or provider-derived data
were committed.

## Observed failures and corrections

- An early backpressure integration test had a synchronization race. It was
  replaced with explicit polling and synchronization; the final no-sleep suite
  passed repeatedly.
- The first sandboxed `cargo xtask ci` attempt could not lock the external
  `cargo-deny` advisory cache. The same command passed with the required cache
  access and then passed from the fresh clone.
- The first coverage attempt ran all 32 tests successfully but could not create a
  missing output parent directory. CI now creates `target/coverage` explicitly;
  the exact coverage command then passed.
- A sandboxed doctor attempt could not write the platform data directory. The
  host-access run passed its synchronized writability probe. This was an execution
  permission boundary, not a converted success.

## Platform limits and unresolved risks

- Unix synchronizes finalized files and the containing directory. Portable Rust
  does not expose the equivalent Windows directory handle, so sudden-power-loss
  durability remains filesystem dependent even though final files are flushed.
- FAT, removable, network, virtualized, and unusual filesystems may have weaker
  no-replace or crash guarantees. No filesystem-specific fault campaign ran.
- Format 1 stores one record per chunk and is deliberately unsuitable as an
  unmeasured live-capture layout.
- Remote Linux/macOS/Windows CI has not yet produced observed results.
- Parser fuzzing, a threat model, provider rights, retention/redistribution terms,
  region selection, workload measurement, and 24-hour stability remain open.
- The repository license and contributor/distribution strategy remain unresolved;
  no project license was invented and distribution remains blocked.

## Verdict and next bounded action

The synthetic/component groundwork milestone passes its local engineering
acceptance checks. Canonical DP-1, DP-5, and DP-14 remain **insufficient evidence**;
scientific and public-candidate gates were not run.

The next bounded action remains the Iteration 0 data-audit protocol and one small,
legally permitted candidate-provider sample with terms and provenance recorded.
It must not introduce earthquake detection or warning logic.
