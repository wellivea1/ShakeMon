# Repository layout and boundaries

The groundwork is a Rust modular monolith expressed as a small workspace. Crate
boundaries prevent inappropriate dependencies; they are not service boundaries.

```text
.
├── apps/
│   ├── eewctl/             local diagnostic CLI
│   └── eewd/               experimental background daemon
├── crates/
│   ├── eew-domain/         validated dependency-light invariants
│   ├── eew-capture/        envelope, immutable storage, manifest, verification
│   └── eew-core/           config, clocks, bounded orchestration, health
├── xtask/                  cross-platform quality-command runner
├── config/example.toml     conservative provider-disabled configuration
├── tests/fixtures/         committed synthetic opaque bytes only
├── research/README.md      future Python boundary, no package
├── adrs/                   durable architecture decisions
├── docs/                   canonical plans, status, reports, implementation docs
├── tools/                  typed non-authoritative documentation tools
└── .github/workflows/      cross-platform CI
```

## Dependency direction

```text
eew-domain
    ↑
eew-capture
    ↑
eew-core
    ↑
eewctl / eewd
```

`eew-domain` has no filesystem, network, Tokio, tracing setup, provider client,
global state, or scientific algorithm. `eew-capture` parses only its own envelope
metadata and never waveform samples. `eew-core` owns the one bounded Tokio channel
and moves blocking persistence/hash work to `spawn_blocking`.

The daemon and CLI are application boundaries. They may add operational context,
initialize tracing, choose exit status, and render versioned JSON. They do not
silently convert a library failure into success.

## Intentionally absent

No production provider ingestion, miniSEED decoding, decision ledger, database, broker,
microservice, generic plugin system, scientific processing, public API, alert
protocol, desktop/mobile/browser client, container, or deployment platform is
scaffolded. These require their own current-iteration authorization and evidence.

`xtask provider-audit` is a narrow, opt-in audit instrument rather than an
ingestion component. It has fixed provider, stream, packet, payload, timeout, and
retention limits and never passes provider bytes into `eew-capture` or `eew-core`.
