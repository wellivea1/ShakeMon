# Project Status

## Current iteration

- Iteration: 0 — charter, legal boundaries, data reality, and architecture decisions
- Bounded milestone: cross-platform implementation foundation and synthetic,
  auditable capture vertical slice — complete
- Owner: unassigned
- Started: 2026-08-12
- Last updated: 2026-08-12

## Current claim and release stage

- Release stage: R0 — offline planning/research
- Active region package: none selected
- Active candidate lineage: none
- Implemented capability: local synthetic opaque-byte capture and verification only
- Unsupported tracks: all provider ingestion, waveform processing, scientific,
  alerting, distribution, and user-interface tracks
- Qualification: no earthquake detector exists and no warning capability is claimed

## Canonical gate verdicts

| Gate | Class | Verdict | Evidence/reason |
|---|---|---|---|
| DP-1 complete stream identity | E | insufficient evidence | Synthetic identity validation passes, but no live inventory or metadata-epoch processing exists. |
| DP-5 duplicate handling | E | insufficient evidence | Component duplicate/conflict behavior passes; no packet/sample processing path exists. |
| DP-14 canonical replay | E | insufficient evidence | Repeated fixtures are deterministic; no canonical decision ledger exists. |
| Scientific R/S gates | R/S | not run | No scientific processing exists. |
| Public-candidate C gates | C | not run | No prospective operation, independent review, or warning candidate exists. |

Local milestone engineering checks pass with synthetic/fault-injection and
component-only evidence. They do not upgrade the canonical verdicts above.

## Evidence produced in the latest session

- Accepted architecture: [`../adrs/0001-groundwork-repository-architecture.md`](../adrs/0001-groundwork-repository-architecture.md)
- Implementation commit: `cb3f7201ff06`
- Human evidence report:
  [`reports/2026-08-12-groundwork-capture-evidence.md`](reports/2026-08-12-groundwork-capture-evidence.md)
- Machine-readable evidence:
  [`reports/2026-08-12-groundwork-capture-evidence.json`](reports/2026-08-12-groundwork-capture-evidence.json)
- Local clean-clone gate: `cargo xtask ci` passed on Windows x86-64 with Rust
  1.97.0; 32 Rust tests passed, the clock-domain compile-fail doctest passed, and
  four repository-tool tests passed
- Synthetic fixture: 191 bytes survived capture/read-back exactly; duplicate,
  corrupt, incomplete, unsupported-version, storage-failure, backpressure,
  channel-closure, and graceful-shutdown cases are covered
- Coverage: LCOV artifact generated locally; no coverage percentage is a
  scientific correctness claim
- Remote GitHub Actions matrix: configured and statically validated, but not run
  during this session

## Open blockers

| Blocker | Type | Owner | Next evidence/decision |
|---|---|---|---|
| First region not selected | data/operations | unassigned | Measure public provider, station, channel, latency, continuity, metadata, truth-data, and terms for at least two candidates. |
| Provider capture/retention/redistribution rights unknown | legal/data | unassigned | Complete provider terms and permission audit before live capture. |
| Project licensing strategy not selected | license/governance | unassigned | Build component/model/data/FTO inventory and decide through ADR; distribution remains blocked. |
| Intended initial user and operator not selected | governance/operations | unassigned | Charter ADR defining research, closed pilot, and public scope. |
| Hardware/storage budget not selected | operations | unassigned | Capture-rate and workload estimate after provider sampling. |
| Untrusted-parser fuzzing not complete | security | unassigned | Close SEC-001 before accepting external capture or transport bytes. |
| Cross-platform CI results not observed | engineering | unassigned | Run the committed GitHub Actions matrix and preserve JUnit/coverage artifacts. |

## Standing lanes

- Capture health: synthetic format-1 capture and integrity checks pass locally;
  legally permitted live capture has not started
- Replay/CI health: deterministic fixture and clean-clone local gate pass; no
  decision ledger/replay engine exists and remote matrix results are pending
- Security/dependency state: unsafe Rust forbidden; `cargo deny` passes with
  visible duplicate-version warnings for `syn` and `winnow`; threat model,
  licensing strategy, and parser fuzzing remain open
- Provider changes: no provider inventory or monitoring exists yet

## Risks changed

The milestone reduces repository-bootstrap, time-domain-mixing, silent overwrite,
and unbounded-queue risks for the synthetic path. Residual risks now explicitly
include platform/filesystem crash durability, single-record chunk inefficiency,
untrusted-parser fuzzing, unobserved remote CI, and unresolved licensing/provider
rights. No scientific or latency risk has been reduced by this evidence.

## Next bounded action

Create the Iteration 0 data-audit protocol and collect a small, legally permitted
real-time sample from the first candidate provider, recording packet arrival,
stream identity, data age, channel class, continuity, and terms without
implementing an earthquake detector.
