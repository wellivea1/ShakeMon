# Project Status

## Current iteration

- Iteration: 0 — charter, legal boundaries, data reality, and architecture decisions
- Bounded milestone: select and execute the first measured data/provider audit task
- Owner: unassigned
- Started: not started
- Last updated: 2026-08-12

## Current claim and release stage

- Release stage: R0 — offline planning/research
- Active region package: none selected
- Active candidate lineage: none
- Unsupported tracks: all real-time scientific and alerting tracks; no implementation exists in this workspace

## Gates

No implementation or scientific gates have been evaluated. The reviewed documents and templates are planning artifacts, not performance evidence.

## Evidence produced in the latest session

- Technical documentation review: `REVIEW_NOTES.md`
- Canonical planning documents: `docs/01` through `docs/07`
- Document validation: `python tools/check_docs.py`

## Open blockers

| Blocker | Type | Owner | Next evidence/decision |
|---|---|---|---|
| First region not selected | data/operations | unassigned | Measure public provider, station, channel, latency, continuity, metadata, truth-data, and terms for at least two candidates |
| Project licensing strategy not selected | license/governance | unassigned | Build component/model/data/FTO inventory and decide through ADR |
| Intended initial user and operator not selected | governance/operations | unassigned | Charter ADR defining research, closed pilot, and public scope |
| Hardware/storage budget not selected | operations | unassigned | Capture-rate and workload estimate after provider sampling |

## Standing lanes

- Capture health: not started; provider permission and endpoint audit required
- Replay/CI health: documentation tools only; implementation not started
- Security/dependency state: no production dependencies selected
- Provider changes: no provider inventory yet

## Risks changed

The latest review expanded and corrected the risk register in `docs/06-risks-and-open-questions.md`.

## Next bounded action

Create the Iteration 0 data-audit protocol and collect a small, legally permitted real-time sample from the first candidate provider, recording packet arrival, stream identity, data age, channel class, continuity, and terms without implementing an earthquake detector.
