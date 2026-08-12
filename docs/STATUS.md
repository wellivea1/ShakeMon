# Project Status

## Current iteration

- Iteration: 0 — charter, legal boundaries, data reality, and architecture decisions
- Bounded milestone: versioned provider-audit protocol and first bounded
  EarthScope preflight — complete with a negative inventory result
- Owner: unassigned
- Started: 2026-08-12
- Last updated: 2026-08-12

## Current claim and release stage

- Release stage: R0 — offline planning/research
- Active region package: none selected
- Active candidate lineage: none
- Implemented capability: local synthetic opaque-byte capture/verification and
  an opt-in, no-retention Iteration 0 provider-audit probe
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

- Frozen protocol/probe commit: `a09d042fa708e09956b768f903fd01be49531d70`
- Audit-boundary decision:
  [`../adrs/0002-iteration-0-provider-audit-boundary.md`](../adrs/0002-iteration-0-provider-audit-boundary.md)
- Registered protocol:
  [`audits/provider-data-audit-v1.md`](audits/provider-data-audit-v1.md)
- Human attempt report:
  [`reports/2026-08-12-earthscope-provider-audit-attempt.md`](reports/2026-08-12-earthscope-provider-audit-attempt.md)
- Machine-readable attempt record:
  [`reports/2026-08-12-earthscope-provider-audit-attempt.json`](reports/2026-08-12-earthscope-provider-audit-attempt.json)
- One connection negotiated SeedLink 4 and received the bounded `INFO STREAMS`
  response, then failed because the exact registered station/stream/format was
  not returned; no data request, retry, raw persistence, or credentials followed
- Focused evidence before contact: five Rust parser tests, six Python repository
  tool tests, warning-deny Clippy, documentation validation, `cargo deny`,
  spelling, Markdown, and TOML checks passed
- Full repository gate: `cargo xtask ci` passed in the implementation tree and a
  clean clone of milestone commit `7ac6646705cd` on Windows x86-64 with Rust
  1.97.0; 37 Rust tests, one compile-fail doctest, and six Python repository-tool
  tests passed
- Remote GitHub Actions matrix: still not observed

## Open blockers

| Blocker | Type | Owner | Next evidence/decision |
|---|---|---|---|
| First region not selected | data/operations | unassigned | The global IU preflight is not a regional audit; measure at least two region candidates only after inventory compatibility is proven. |
| Exact EarthScope live inventory not reproduced | data/engineering | unassigned | Test matched and empty SeedLink 4 INFO responses locally, then register an inventory-only query before another contact. |
| Provider retention/redistribution rights unknown | legal/data | unassigned | Access terms support the bounded preflight, but obtain provider/network-specific retention and redistribution evidence before raw capture. |
| Project licensing strategy not selected | license/governance | unassigned | Build component/model/data/FTO inventory and decide through ADR; distribution remains blocked. |
| Intended initial user and operator not selected | governance/operations | unassigned | Charter ADR defining research, closed pilot, and public scope. |
| Hardware/storage budget not selected | operations | unassigned | Capture-rate and workload estimate after provider sampling. |
| Untrusted-parser fuzzing not complete | security | unassigned | Close SEC-001 before accepting external capture or transport bytes. |
| Cross-platform CI results not observed | engineering | unassigned | Run the committed GitHub Actions matrix and preserve JUnit/coverage artifacts. |

## Standing lanes

- Capture health: synthetic format-1 capture and integrity checks pass locally;
  no provider payload entered or was retained by the capture path
- Replay/CI health: deterministic fixture and clean-clone local gate pass; no
  decision ledger/replay engine exists and remote matrix results are pending
- Security/dependency state: unsafe Rust forbidden; `cargo deny` passes with
  visible duplicate-version warnings for `syn` and `winnow`; threat model,
  licensing strategy, and parser fuzzing remain open
- Provider changes: the current EarthScope DNS endpoint negotiated SeedLink 4;
  the registered exact stream query failed before data transfer, so a usable
  inventory and provider monitor still do not exist

## Risks changed

R7 access ambiguity narrowed enough to permit one respectful, no-retention
EarthScope/GSN preflight; retention and redistribution remain unresolved. R16 now
has a concrete negative compatibility/inventory observation: the endpoint and
SeedLink 4 negotiation worked, but the exact registered INFO query did not.
R1 remains insufficient evidence, and R2, R6, and R15 were not run because zero
data packets were requested. No scientific or latency risk was reduced.

## Next bounded action

Add a deterministic local SeedLink 4 mock-server integration test for matched and
empty `INFO STREAMS` responses, then pre-register a separate inventory-only query
before any second provider contact. Do not add production ingestion, retain
provider bytes, or begin scientific EEW work.
