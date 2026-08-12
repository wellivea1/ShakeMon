# ADR-0002 — Iteration 0 provider-audit boundary

- Status: accepted
- Date: 2026-08-12
- Decision owners: initial maintainers
- Related iteration/gates/risks: Iteration 0 data/provider audit; R1, R2, R6,
  R7, R12, R15, R16; SEC-001
- Supersedes: the blanket deferral of all live provider access and SeedLink code
  in ADR-0001; production provider ingestion remains deferred

## Context

ADR-0001 intentionally excluded live provider access and SeedLink from the
synthetic groundwork milestone. The newer bounded action in `docs/STATUS.md`,
consistent with the Iteration 0 plan, requires a legally permitted provider
sample before production ingestion is designed. Treating an audit instrument as
a provider adapter would either prevent the current data-reality work or
prematurely promote untrusted provider bytes into the capture path.

Commit `a09d042fa708e09956b768f903fd01be49531d70` pre-registered an EarthScope
audit protocol and bounded probe before contact. The single registered attempt
then negotiated SeedLink 4 but stopped when the exact registered stream was not
returned by `INFO STREAMS`. No data request, raw retention, or retry occurred.
This negative result also shows why the audit and production boundaries must be
explicit.

## Decision drivers

- Scientific effect: measure data reality without implementing scientific EEW
  processing or treating one stream as region evidence.
- Critical-path latency: keep audit measurements outside the future production
  critical path and make no latency claim from an unqualified host clock.
- Reliability/failure containment: fixed endpoint, source, packet, byte,
  timeout, connection, and no-retry limits; explicit failure on mismatch.
- Determinism/replay: default tests remain network-free; bounded parsers and
  evidence validators use deterministic fixtures and assertions.
- Licensing/data/patent/FTO: contact only after a terms disposition; retain no
  raw payload; commit no provider-derived waveform; do not resolve the project
  license strategy here.
- Security/privacy: do not pass network bytes to `eew-capture` or `eew-core`;
  use no credentials; document plaintext transport and SEC-001 as blockers.
- Operational cost and staffing: one opt-in `xtask` command, not a daemon,
  service, generic client framework, or provider fleet.
- Migration/compatibility: audit JSON has its own version and no compatibility
  promise with the capture envelope.

## Options considered

### Keep all live contact absent

This preserves ADR-0001 literally but cannot execute the current Iteration 0
data-audit action. Documentation alone cannot observe current endpoint,
inventory, packetization, or failure behavior.

### Add a production provider adapter

This would make a live connection part of configuration, daemon orchestration,
or immutable capture. It is rejected because provider retention rights,
authenticated transport, threat modeling, fuzzing, and Iteration 0.5 approval
remain incomplete.

### Use an external client without repository code

An official SeedLink client would reduce local parser scope, but no trusted
installed client or current Windows release binary was available. An ad hoc
unversioned script would weaken reproducibility and evidence validation.

### Permit one bounded audit-only instrument

The instrument is versioned and testable but unreachable from the daemon and
ordinary CI. It hashes then discards opaque data and emits only audit evidence.
This is selected.

## Decision

Iteration 0 may contain an opt-in provider-audit instrument under `xtask` when:

1. an immutable protocol records terms, identity, limits, clocks, retention,
   stop rules, and claim boundaries before contact;
2. ordinary unit, pull-request, and CI tests make no provider connection;
3. the instrument has fixed bounded inputs and does not decode waveform samples;
4. provider bytes never enter `eew-domain`, `eew-capture`, `eew-core`, `eewd`,
   or the synthetic fixture path;
5. no credentials or raw provider bytes are committed or retained;
6. failures remain negative evidence and do not trigger an automatic retry or
   selector expansion;
7. output is labeled component-only preflight evidence with no latency,
   availability, scientific, operational, or warning qualification.

This decision does not authorize a live provider flag, background ingestion,
SeedLink production client, waveform parser, or Iteration 0.5 capture spike.

## Consequences

### Positive

- Provider assumptions can fail cheaply before production abstractions exist.
- Protocol, terms, limits, failures, and non-results remain auditable.
- The synthetic capture path and production dependency direction stay intact.

### Negative

- The audit tool contains a narrow transport-header and INFO JSON parser that
  requires its own bounds, tests, and security scrutiny.
- The first probe uses unauthenticated plaintext public-data transport and
  therefore cannot establish server authenticity or payload integrity.
- A custom probe can disagree with a provider-supported client; negative stream
  results remain ambiguous until compatibility is tested locally.

### Unknown/residual risk

- Provider-specific raw retention and redistribution rights remain unresolved.
- Host UTC quality and provider timestamp accuracy remain unmeasured.
- SEC-001 still blocks provider bytes from the production capture format.
- Stream absence versus query/client incompatibility is not yet distinguished.

## Validation and rollback

- Registered evidence: `eew.provider-audit-protocol/1` and the pre-registration
  commit above.
- Engineering criterion: focused parser tests, warning-deny Clippy, strict
  evidence validation, and the full repository gate pass without network access.
- Audit criterion: one connection obeys all pre-registered limits and either
  emits a valid observation or fails explicitly before apparent success.
- Rollback trigger: any raw payload persistence, credential use, connection or
  byte-limit violation, production-crate coupling, silent retry, or ambiguous
  success removes the probe and records an incident.
- Compatibility plan: retain readers/validators for committed audit schemas;
  production capture schemas do not consume audit records.

## Provenance

- [`../docs/audits/provider-data-audit-v1.md`](../docs/audits/provider-data-audit-v1.md)
- [EarthScope SeedLink service](https://docs.earthscope.org/service/seedlink)
- [EarthScope Terms of Service](https://www.earthscope.org/terms-of-service/)
- [EarthScope GSN](https://www.earthscope.org/gsn/)
- [FDSN IU registration](https://fdsn.org/networks/detail/IU/)
- [FDSN SeedLink 4 protocol](https://docs.fdsn.org/projects/seedlink/en/v4.0-d0/protocol.html)
- [`0001-groundwork-repository-architecture.md`](0001-groundwork-repository-architecture.md)
