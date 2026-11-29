# AGENTS.md

## Mission and scope

Build an experimental open-source earthquake early warning platform with a Rust
scientific core, defensible detection and timing, reliable revisioned alerts,
and a cross-platform reference client. The long-term comparison target is the
archived GlobalQuake 0.11.0 implementation. Improvement claims require evidence.

Build the station processing needed for alerting and intensity estimation first.
The first user-facing milestone is reliable **Map + alert**. Station explorer
and Network monitor expose the evidence behind it. Use the [parity assessment](guide/operator-parity.md)
for the desktop workflow reference, scientific comparison and acceptance checks.

Complete the user's requested deliverable. A task ends when that deliverable is
implemented, appropriately checked, and reported, or when a specific dependency
blocks it. Repository-wide software completion is a release objective, not the
default stopping rule for every task. Continue across milestones only when the
user requests a campaign, goal, or broader deliverable.

## Start with a small reading set

1. Read this file and internal/STATUS.md. Read README.md once when unfamiliar
   with the application or when changing its documented behavior.
2. Use internal/planning/00-planning-map.md to locate the relevant owner.
3. Read only the affected completion rows, contract sections, source, tests,
   and accepted decisions. Read documents 08/10 for detector or DSP changes;
   add 09/11 only for corpus, split, protected-evaluation, or power changes.
4. Read internal/GOAL_PROMPT.md only when resuming the standing backlog.

Do not load the full completion matrix, ADR library, report index, or history
before routine work. Current process rules are in planning/03 and ADR-0081;
historical run registrations are not default instructions for new development.

## Match evidence to the change

| Work | Required evidence and records |
| --- | --- |
| Routine ingestion, metadata retrieval, plumbing, UI, tooling, refactoring | Relevant tests or a focused check and a short change description. No experiment, separate report, or ADR by default. |
| Sample decoding, identity, epochs, units, clocks, causal DSP, streaming state | Relevant conformance/reference and failure tests; representative natural-record checks for the consumed path. Keep a compact result for a changed numerical boundary. |
| Detector/model selection, calibration, scientific or performance claims | Reproducible baseline comparison, appropriate continuous exposure and slices, frozen criteria for protected evaluation, uncertainty, and one consolidated report. |
| External alerting, operational qualification, protective action | Applicable reliability, security, independent-review, prospective, governance, and device gates. |

Development data may be inspected, debugged, and reused under its recorded
rights and split role. Private storage does not make data a statistical holdout.
Keep old frozen results unchanged. Never reuse exposed data as untouched
protected evidence, tune against a holdout, or relax a protected threshold after
seeing results. A development tooling failure permits a logged engineering fix
and repeat; it does not require a different scientific strategy.

Public documentation retrieval and permitted development acquisition use normal
bounded tools and a concise provider/configuration record. Preserve access
controls, credentials, rate limits, source identity, time, raw integrity, and
loss accounting. Independent deployment commissioning is not a prerequisite for
ordinary development. Existing runtime restrictions still apply until a focused,
tested implementation supports the intended development mode; never label a
network run synthetic or bypass a production activation check.

## Implementation and validation

- Choose the smallest usable change that advances the requested capability.
  Reuse existing adapters, schemas, fixtures, and reference tools.
- Promotion follows scientific dependency order. Development integration may
  consume explicitly labelled authored, external-reference, or unselected inputs;
  no performance claim may rely on an unvalidated upstream result.
- Run focused tests and relevant Clippy checks for touched packages and consumers
  while editing. Run the full aggregate at an integrated feature/milestone exit,
  before PR readiness, merge or release, and after relevant cross-cutting changes.
  A draft increment does not require another aggregate. Repeat only for relevant
  changes or failures. Documentation needs link, consistency, and diff checks.
- cargo xtask completion-status assesses the whole roadmap. Its incomplete
  exit status is expected during development and does not fail a completed task.
- Add a regression for a consequential defect. Do not create a verifier,
  schema, sanitizer campaign, or generic framework without a concrete gap.
- Add an intermediate schema, identity wrapper or CLI only for a real consumer.
  Prefer existing product provenance and original config/model byte identities;
  every released format carries a continuing reader obligation.
- Extend lifecycle, ledger, audit, host or registration machinery only for a
  demonstrated defect or a consuming feature. Keep existing readers and controls.
- Use an ADR only for a durable decision with material alternatives. Routine
  fixes, retries, output encoding, and debug storage choices need no ADR.
- Record ordinary increments in commits. Batch publication around coherent
  feature milestones. Update STATUS at delivery/milestone or when a blocker
  changes; update completion rows when state, evidence or remaining work changes
  materially. Keep GOAL_PROMPT stable, with no cursor or chronology. Create one
  report for a material scientific evaluation; routine work needs no report.
- Preserve pre-existing work. Commit only coherent changes belonging to this
  task; do not force unrelated pending code into a documentation commit.
- Maintain already authorized capture and integrity monitoring without expanding
  their scope. Urgent security fixes and evidence maintenance remain valid work.

## Architecture and correctness

- Rust production scientific core; modular monolith first. Add a critical-path
  broker or service only when measurement justifies it. Narrow capture,
  distribution, hardware, and trust/licensing sidecars are permitted.
- Python is for research, calibration, offline evaluation, non-authoritative
  tooling, and bounded shadow challengers. Production inference has a stable
  versioned interface selected by benchmark and ADR.
- Raw transport capture is separate from the semantic decision ledger.
  Stamp input once, retain original payload and arrival/session/clock metadata
  where permitted, and preserve immutable captures and content identities.
- Preserve full source identity, provider/transport lineage, metadata epochs,
  units, calibration, sample times, clock quality, and processing provenance.
  Never infer missing units or conceal stale feeds, gaps, duplicates, or loss.
- Use bounded queues, deadlines, explicit overload/degradation, and tested
  recovery. Persistence pressure must not silently stall scientific processing.
- Direct observed ground motion is independent of source association.
  Source fusion and ground-motion fusion are separate. Event lifecycle and
  alert action are separate state machines.
- Models are region/instrument aware; uncertainty and track disagreement remain
  visible. Support point-source, direct-motion, finite/line-source, GNSS, and
  optional learned tracks according to the declared release profile. Future
  tracks do not block the first conventional-seismic vertical slice.
- No LLM in picking, association, source/magnitude estimation, ground-motion
  forecasting, alert policy, or automated protective action.
- The background service survives UI failure or closure. External messages are
  language-neutral, versioned, signed, idempotent, ordered, expiring, cancellable,
  and recoverable after reconnect.
- Preserve readers for released raw-capture, ledger, message, model,
  coefficient, and configuration formats. Never rewrite immutable evidence.

## Scientific and public-use limits

Evidence strength is: prospective operation; captured-latency replay;
capture-fitted modeled-latency replay; historical scientific replay;
synthetic/fault tests; component tests; inspection/demo. State the class and
clock boundary for results. Weaker evidence cannot satisfy a stronger gate.

E gates are engineering invariants; R gates are research targets; C gates are
public-candidate qualification; S metrics are sentinels. Use pass, fail, or
insufficient evidence honestly. Preserve registered negative slices and
confidence intervals. Catalogs are versioned uncertain references. Do not invent
benchmarks, latency, rights, labels, provenance, external reviews, or clearance.

Until applicable C gates pass, keep the system experimental and automated
protective action disabled by default. Show data age, clock quality, uncertainty,
degradation, revisions, cancellations, expiry, and finalization. Use official
native alerts as primary where available. Never claim future-earthquake
prediction, exact countdowns, official-system equivalence, or zero false-alert
rate from finite exposure. Publish known failures with any eventual claims.

## Task completion and continuity

A task is complete when its agreed behavior or document change exists, relevant
checks pass, limitations are explicit, and its changes are reviewable. Statistical
reports and confidence intervals apply to scientific results, not every task.

Keep internal/STATUS.md under roughly 150 lines: current milestone, last valid
gate and evidence link, exact blockers, standing-lane health, and one next
bounded action. Use its template if absent. Detailed evidence stays in canonical
reports and Git history. Use existing ADR, experiment, benchmark, and incident
templates only when that record type is warranted.

The internal tree is canonical project material excluded from public archives.
Do not generate aggregate copies. Preserve the publishing boundary and provider,
license, privacy, security, and patent/FTO requirements for the affected use.
