# Development

This guide covers only the non-scientific groundwork workspace. Read
[`AGENTS.md`](AGENTS.md), [`docs/STATUS.md`](docs/STATUS.md), and the accepted ADRs
before changing code.

## Toolchain

- Rust 1.97.0, installed through `rust-toolchain.toml`;
- Python 3.11 or newer for typed documentation tools only;
- uv 0.11.7 or a compatible newer version capable of honoring `uv.lock`;
- Node.js for the pinned `markdownlint-cli2` invocation;
- Go for the pinned `actionlint` installation.

Install the non-Rust-compiler quality tools at the reviewed versions:

```text
cargo install cargo-nextest --version 0.9.143 --locked
cargo install cargo-deny --version 0.20.2 --locked
cargo install cargo-llvm-cov --version 0.8.7 --locked
cargo install typos-cli --version 1.49.0 --locked
cargo install taplo-cli --version 0.10.0 --locked
go install github.com/rhysd/actionlint/cmd/actionlint@v1.7.12
```

`markdownlint-cli2` is invoked through npm at version 0.23.2. No hook is installed
automatically.

## Authoritative commands

The cross-platform task runner prints each concrete child command and propagates
its exit status:

```text
cargo xtask fmt
cargo xtask lint
cargo xtask test
cargo xtask docs
cargo xtask deny
cargo xtask check
cargo xtask ci
```

The complete Rust gate is:

```text
cargo fmt --all -- --check
cargo check --workspace --all-targets --all-features
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo nextest run --workspace --all-features --profile ci
cargo test --workspace --doc
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
cargo deny check
python tools/check_docs.py
```

Because the repository contains maintained Python documentation tools, the CI
repository-lint gate also runs:

```text
uv sync --locked
uv run ruff format --check .
uv run ruff check .
uv run mypy --strict tools
uv run pytest
typos --format brief
npm exec --yes --package=markdownlint-cli2@0.23.2 -- markdownlint-cli2 "**/*.md" "#target/**" "#FULL_PLAN.md"
actionlint
taplo format --check --diff
```

## Coverage

Coverage is diagnostic engineering evidence, not scientific evidence:

```text
rustup component add llvm-tools-preview
cargo llvm-cov nextest --workspace --all-features --profile ci --lcov --output-path target/coverage/lcov.info
```

CI uploads `lcov.info`; no line-coverage percentage is an EEW correctness gate.

## Runtime checks

Use the strict example configuration:

```text
cargo run -p eewctl -- config validate
cargo run -p eewctl -- doctor --json
cargo run -p eewd -- --dry-run
```

The fixture command embeds bytes from `tests/fixtures/synthetic-transport.bin`.
It uses a manual UTC/monotonic clock and contains no provider-derived waveform.
Capture paths inside the Git worktree are rejected, including command-line
overrides.

## Opt-in provider audit

The registered Iteration 0 EarthScope preflight is documented in
[`docs/audits/provider-data-audit-v1.md`](docs/audits/provider-data-audit-v1.md).
It is deliberately excluded from tests and CI:

```text
cargo xtask provider-audit earthscope-preflight --output <new-json-path>
```

This command makes one bounded public-data connection, hashes and discards four
opaque payloads at most, and writes a no-replace observation. It is not a daemon
provider adapter and must not be used as evidence of EEW latency or capability.

The separately registered inventory-only command is documented in
[`docs/audits/provider-inventory-query-v1.md`](docs/audits/provider-inventory-query-v1.md):

```text
cargo xtask provider-audit earthscope-inventory --output <new-json-path>
```

It negotiates SeedLink 4, sends one bounded `INFO STREAMS IU_ANMO *` request,
then closes without entering the data phase. Do not execute it until its frozen
registration commit has been recorded. Default tests exercise the same framing
and matched/empty behavior against loopback only.

## Code policy

- All crates inherit workspace lints and forbid unsafe Rust.
- Libraries return typed errors; applications add context and non-zero exits.
- No production `unwrap`, `expect`, panic, placeholder, debug-print, or ignored
  result is accepted.
- Queues are bounded. Full means explicit backpressure; closed means explicit
  channel closure; no record is silently dropped.
- Blocking filesystem/hash work runs behind `spawn_blocking`, not on a Tokio
  executor thread.
- Tests use injected clocks and synchronization, not sleeps for ordering.
- Raw payloads are never logged by default.

## Planning documents

Do not edit `FULL_PLAN.md`. If and only if a canonical planning input changes:

```text
python tools/build_full_plan.py
python tools/check_docs.py
```
